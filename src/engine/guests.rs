//! Remote guests by link: a guest opens a web page, allows their camera and
//! microphone, and joins. Their picture becomes a video source and their
//! voice an audio input; they hear the show without their own voice
//! (mix-minus, with talkback) and can see the program.
//!
//! The page is served on its own port (guest pages only) and reached
//! through a Cloudflare quick tunnel, so no router setup is needed; the
//! media goes directly between the guest's browser and Cutaway (WebRTC:
//! H.264 and Opus), helped by STUN — or a TURN server, if one is set, for
//! guests behind strict firewalls.
//!
//! The hub lives for the whole app, so links and connected guests survive
//! the engine restarting; the engine lends it its mixes and program while
//! it runs.
//!
//! A phone camera is a spot of the same kind ("phone:ID"): the phone opens
//! its link from a QR code and sends its camera only, at up to 1080p.
//!
//! A guest can also share their screen, as a source of its own
//! ("guest-screen:ID", ID being their link): the page opens a second,
//! picture-only connection for it, so their camera stays on too.
//!
//! While they're on, the page keeps asking how things are ("/state", which
//! answers as soon as something changes): whether their picture is in the
//! program (their ON AIR light), the note you last wrote them, and whether
//! the show is recording. The answer also says if this page's own connection
//! has gone (it joins again by itself, and keeps its place), if the link is
//! in use on another device since, or if you hung up on it (it stays off).
//!
//! Backup recordings: while the show records, each guest's browser also
//! records them as captured and uploads it in pieces into the take's
//! Guests folder, so a bad connection doesn't spoil the recording.

use crate::util::LockExt;
use super::audio::{MixKind, MixTaps};
use super::feed::{AudioHub, Feeder};
use super::sources::{Running, SourceSlot};
use super::{LogLevel, RecState, Status, VideoTaps, Waker};
use crate::config::{Config, GuestAccess, GuestsConfig, SourceConfig};
use crate::media::{clock, h264, AudioBlock, Ns, VideoCodec, VideoFrame, NS_PER_SEC};
use crate::net::tunnel::{Provider, Tunnel, TunnelState};
use anyhow::{anyhow, bail, Context, Result};
use crossbeam_channel::{bounded, RecvTimeoutError};
use rtc::media::io::sample_builder::SampleBuilder;
use rtc::media::Sample;
use rtc::media_stream::MediaStreamTrack;
use rtc::peer_connection::configuration::interceptor_registry::register_default_interceptors;
use rtc::peer_connection::configuration::media_engine::{MediaEngine, MIME_TYPE_H264, MIME_TYPE_OPUS};
use rtc::peer_connection::configuration::RTCConfigurationBuilder;
use rtc::peer_connection::sdp::RTCSessionDescription;
use rtc::peer_connection::transport::RTCIceServer;
use rtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use rtc::rtp::codec::h264::H264Packet;
use rtc::rtp_transceiver::rtp_sender::{RTCPFeedback, RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};
use webrtc::media_stream::track_local::static_sample::TrackLocalStaticSample;
use webrtc::media_stream::track_local::TrackLocal;
use webrtc::media_stream::Track;
use webrtc::media_stream::track_remote::{TrackRemote, TrackRemoteEvent};
use webrtc::peer_connection::{PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCIceGatheringState, RTCPeerConnectionState};
use webrtc::rtp_transceiver::RtpSender;

const PAGE: &str = include_str!("guest.html");
const PHONE_PAGE: &str = include_str!("phone.html");
/// Requests the guest page handles at once (each guest uses a few).
const MAX_REQUESTS: usize = 128;
/// The largest backup piece taken in one request.
const MAX_PIECE: usize = 32 * 1024 * 1024;
const STUN: [&str; 2] = ["stun:stun.cloudflare.com:3478", "stun:stun.l.google.com:19302"];
/// The program as guests see it.
const RETURN_SIZE: (u32, u32) = (640, 360);
const RETURN_FPS: u32 = 15;
/// The longest note to a guest, in letters.
pub const NOTE_MAX: usize = 200;
/// How long a page's question waits for news before it's answered anyway
/// (and asked again), and how often it's looked at meanwhile.
const STATE_WAIT: Duration = Duration::from_secs(10);
const STATE_STEP: Duration = Duration::from_millis(100);
/// How long the place of someone whose connection dropped is kept (their
/// name, notes and time on), while their page tries to get back.
const KEEP_PLACE: Duration = Duration::from_secs(120);
/// How many pages a link remembers disconnecting.
const HUNG_UP_KEPT: usize = 8;
/// How long someone's name stays up once their camera's on, for its first
/// picture to come.
const NAME_STAYS: Duration = Duration::from_secs(3);

/// What the window shows about a guest.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GuestInfo {
    /// The link's id.
    pub id: String,
    /// The video source (and audio input) the guest appears as.
    pub source: String,
    pub connected: bool,
    /// Connecting or reconnecting.
    pub connecting: bool,
    /// They were on and their connection dropped: their page is trying to
    /// get back (`connecting` is true too).
    pub dropped: bool,
    /// On without a camera (none, or it's off): they're heard, and their
    /// tile shows their name.
    pub voice: bool,
    /// The name the guest typed.
    pub guest_name: String,
    pub since: Option<Instant>,
    /// A phone camera rather than a guest.
    pub camera: bool,
    /// A guest's shared screen (`id` is then the screen's key).
    pub screen: bool,
    /// Their backup recording (the latest), if one's coming in.
    pub backup: Option<BackupInfo>,
    /// How their connection is holding up (while connected), and why.
    pub link: Option<(LinkQuality, String)>,
}

/// How well a guest's internet is keeping up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LinkQuality {
    Good,
    /// Holding, but struggling: the picture may soften or stutter.
    Weak,
    /// Likely to freeze or break up on air.
    Poor,
}

impl LinkQuality {
    pub fn word(self) -> &'static str {
        match self {
            LinkQuality::Good => "good",
            LinkQuality::Weak => "weak",
            LinkQuality::Poor => "poor",
        }
    }
}

/// What a guest's browser says about its connection, every few seconds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LinkReport {
    /// The round trip to the show.
    pub rtt_ms: Option<f64>,
    /// Of the picture's packets lately.
    pub loss_pct: Option<f64>,
    /// What it's managing to send.
    pub kbps: Option<f64>,
    pub fps: Option<f64>,
    /// The browser itself says the upload is holding the picture back.
    pub bandwidth_limited: bool,
    /// (With the camera off, a low frame rate is expected.)
    pub camera_on: bool,
}

impl LinkReport {
    fn from_json(v: &serde_json::Value) -> LinkReport {
        let num = |k: &str| v[k].as_f64().filter(|x| x.is_finite() && *x >= 0.0);
        LinkReport {
            rtt_ms: num("rtt"),
            loss_pct: num("loss").map(|l| l.min(100.0)),
            kbps: num("kbps"),
            fps: num("fps"),
            bandwidth_limited: v["limited"].as_str() == Some("bandwidth"),
            camera_on: v["camera"].as_bool().unwrap_or(true),
        }
    }
}

/// How a connection is doing, and the main reason, in plain words.
pub fn judge(r: &LinkReport) -> (LinkQuality, String) {
    let mut worst = (LinkQuality::Good, String::new());
    let mut note = |q: LinkQuality, why: String| {
        if q > worst.0 {
            worst = (q, why);
        }
    };
    if let Some(l) = r.loss_pct {
        if l >= 8.0 {
            note(LinkQuality::Poor, format!("losing {l:.0}% of the picture"));
        } else if l >= 2.0 {
            note(LinkQuality::Weak, format!("losing {l:.0}% of the picture"));
        }
    }
    if let Some(t) = r.rtt_ms {
        if t >= 700.0 {
            note(LinkQuality::Poor, format!("slow to answer ({t:.0} ms round trip)"));
        } else if t >= 300.0 {
            note(LinkQuality::Weak, format!("slow to answer ({t:.0} ms round trip)"));
        }
    }
    if let (true, Some(f)) = (r.camera_on, r.fps) {
        if f < 8.0 {
            note(LinkQuality::Poor, format!("only {f:.0} frames a second"));
        } else if f < 18.0 {
            note(LinkQuality::Weak, format!("{f:.0} frames a second"));
        }
    }
    if r.bandwidth_limited {
        let why = match r.kbps {
            Some(k) => format!("slow upload ({:.1} Mbps)", k / 1000.0),
            None => "slow upload".to_string(),
        };
        note(if r.kbps.is_some_and(|k| k < 250.0) { LinkQuality::Poor } else { LinkQuality::Weak }, why);
    }
    worst
}

/// A connection's quality as shown: worse news at once, better news once
/// it has lasted a few seconds (so it doesn't flicker).
#[derive(Clone, Debug)]
struct LinkState {
    shown: LinkQuality,
    note: String,
    better_since: Option<Instant>,
    at: Instant,
    camera_on: bool,
}

/// How long better news has to last before it's shown.
const LINK_SETTLE: Duration = Duration::from_secs(6);
/// A report older than this no longer counts.
const LINK_STALE: Duration = Duration::from_secs(8);

impl LinkState {
    fn update(prev: Option<&LinkState>, (q, note): (LinkQuality, String), camera_on: bool, now: Instant) -> LinkState {
        match prev {
            Some(p) if q < p.shown && now.duration_since(p.at) < LINK_STALE => {
                let since = p.better_since.unwrap_or(now);
                if now.duration_since(since) >= LINK_SETTLE {
                    LinkState { shown: q, note, better_since: None, at: now, camera_on }
                } else {
                    LinkState { better_since: Some(since), at: now, camera_on, ..p.clone() }
                }
            }
            _ => LinkState { shown: q, note, better_since: None, at: now, camera_on },
        }
    }

    fn current(&self, now: Instant) -> Option<(LinkQuality, String)> {
        (now.duration_since(self.at) < LINK_STALE).then(|| (self.shown, self.note.clone()))
    }
}

/// A guest's backup recording as it arrives.
#[derive(Clone, Debug, PartialEq)]
pub struct BackupInfo {
    pub bytes: u64,
    /// All of it is in.
    pub done: bool,
    /// Still recording (the show is), rather than catching up.
    pub recording: bool,
    pub file: std::path::PathBuf,
}

/// One backup recording being written.
struct BackupFile {
    id: String,
    path: std::path::PathBuf,
    next: u64,
    bytes: u64,
    done: bool,
    take: String,
    /// A piece is being written now.
    writing: bool,
    /// Its drive stopped, and the recording went on in another folder: the
    /// rest of this part isn't wanted.
    given_up: bool,
}

/// What a page is told about a part that was given up: it drops the rest of
/// it, and the next part follows.
const GIVEN_UP: (&str, &str) = ("410 Gone", "the recording carries on in another folder");

/// What the engine lends the hub while it runs.
pub struct EngineLink {
    pub mix_taps: MixTaps,
    pub video_taps: Arc<Mutex<VideoTaps>>,
    /// Audio inputs: (device, number).
    pub inputs: Vec<(String, usize)>,
    pub status: Arc<Mutex<Status>>,
    pub waker: Waker,
    /// The hub ids of the spots whose picture is in the program now.
    pub on_air: Arc<dyn Fn() -> HashSet<String> + Send + Sync>,
}

/// A guest source while the engine runs.
struct Slot {
    source: String,
    /// A phone camera (picture only, nothing sent back).
    camera: bool,
    /// A guest's shared screen (picture only too).
    screen: bool,
    feeder: Arc<Mutex<Feeder>>,
    /// Ask the browser for a fresh keyframe (a new decoder needs one).
    want_key: Arc<AtomicBool>,
    last_video: Arc<Mutex<Option<Instant>>>,
}

struct Conn {
    gen: u64,
    pc: Arc<dyn PeerConnection>,
    guest_name: String,
    connected: bool,
    since: Option<Instant>,
    video_out: Option<tokio::sync::mpsc::Sender<bytes::Bytes>>,
    /// Stops the return-audio thread.
    stop: Arc<AtomicBool>,
    link: Option<LinkState>,
    /// The last note written to them, and its number.
    note: Option<(u64, String)>,
    /// The page it was made by, as that page calls itself (empty: a page
    /// from before Cutaway asked).
    page: String,
    /// They have no camera on (none at all, or they've turned it off).
    voice: bool,
    /// Since when they've been trying to get back.
    lost: Option<Instant>,
    /// The connection is closed and only their place is kept.
    dead: bool,
    /// The desk has been told they dropped out.
    told: bool,
}

impl Conn {
    /// Stop sending and hang up.
    fn close(&self, rt: &tokio::runtime::Runtime) {
        self.stop.store(true, Ordering::Relaxed);
        let pc = self.pc.clone();
        rt.spawn(async move {
            let _ = pc.close().await;
        });
    }
}

/// Who's asking to join.
#[derive(Clone, Debug, Default)]
struct Joiner {
    name: String,
    /// What their page calls itself: made up anew each time it's opened.
    page: String,
    /// The page is getting back by itself, rather than someone pressing Join.
    again: bool,
    voice: bool,
}

/// Why a page that tries to get back by itself is turned away. (Someone
/// pressing Join always gets in.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refused {
    /// The link is in use on another device since. (Without this, the two
    /// would push each other off for ever.)
    Taken,
    /// They were disconnected from the desk.
    HungUp,
}

impl Refused {
    fn word(self) -> &'static str {
        match self {
            Refused::Taken => "taken",
            Refused::HungUp => "hungup",
        }
    }
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Refused::Taken => "this link is in use on another device",
            Refused::HungUp => "the show disconnected this page",
        })
    }
}

impl std::error::Error for Refused {}

struct Server {
    port: u16,
    public: bool,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // The listener waits in accept(): a connection of our own wakes it,
        // and once it has gone the port is free again (for a new one on
        // the same port). If that can't connect, it ends at the next visitor.
        let woken = std::net::TcpStream::connect_timeout(&(std::net::Ipv4Addr::LOCALHOST, self.port).into(), Duration::from_secs(1)).is_ok();
        if let Some(t) = self.thread.take().filter(|_| woken) {
            let _ = t.join();
        }
    }
}

#[derive(Default)]
struct Inner {
    cfg: GuestsConfig,
    show: String,
    talkback: bool,
    slots: HashMap<String, Slot>,
    conns: HashMap<String, Conn>,
    /// The pages disconnected from the desk, by link id (the last few): they
    /// don't get back by themselves.
    hung_up: HashMap<String, Vec<String>>,
    engine: Option<EngineLink>,
    server: Option<Server>,
    server_problem: Option<String>,
    tunnel: Option<(u16, Provider, Tunnel)>,
    program_feed: Option<Arc<AtomicBool>>,
    /// Recent takes guests may upload to: (token, folder).
    takes: Vec<(String, std::path::PathBuf)>,
    /// Backup recordings by (link id, take, part).
    backups: HashMap<(String, String, String), BackupFile>,
}

pub struct GuestHub {
    /// Made the first time something needs it (most shows have no guests).
    rt: OnceLock<tokio::runtime::Runtime>,
    inner: Mutex<Inner>,
    waker: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    gens: AtomicU64,
    tap_ids: AtomicU64,
    keyframe: AtomicBool,
    me: Mutex<Weak<GuestHub>>,
}

static HUB: OnceLock<Arc<GuestHub>> = OnceLock::new();

/// The guest hub, if anything has made it yet (quitting needn't start its
/// runtime just to close it).
pub fn started_hub() -> Option<Arc<GuestHub>> {
    HUB.get().cloned()
}

impl GuestHub {
    fn rt(&self) -> &tokio::runtime::Runtime {
        self.rt.get_or_init(|| tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("guests").enable_all().build().expect("tokio runtime"))
    }
}

/// The app's guest hub.
pub fn hub() -> Arc<GuestHub> {
    HUB.get_or_init(|| {
        let h = Arc::new(GuestHub {
            rt: OnceLock::new(),
            inner: Mutex::new(Inner::default()),
            waker: Mutex::new(None),
            gens: AtomicU64::new(1),
            tap_ids: AtomicU64::new(1 << 48),
            keyframe: AtomicBool::new(false),
            me: Mutex::new(Weak::new()),
        });
        *h.me.lock_ok() = Arc::downgrade(&h);
        h
    })
    .clone()
}

/// The key of a guest's shared screen, beside their own (link ids are
/// letters and digits, so this can't be one).
/// How long a guest's TURN login works for (a long show, and then some).
const TURN_LOGIN_LASTS: u64 = 24 * 3600;

/// A time-limited TURN login from the server's shared secret, as the TURN
/// REST API has it (coturn's use-auth-secret): the username is when it
/// stops working and who it's for; the password, that signed with the
/// secret (HMAC-SHA1, base64). The secret itself never leaves Cutaway.
pub fn turn_login(secret: &str, expires: u64, who: &str) -> (String, String) {
    use hmac::{Hmac, Mac};
    let who: String = who.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(40).collect();
    let username = if who.is_empty() { expires.to_string() } else { format!("{expires}:{who}") };
    let mut mac = Hmac::<sha1::Sha1>::new_from_slice(secret.as_bytes()).expect("HMAC takes a key of any length");
    mac.update(username.as_bytes());
    (username, crate::control::ws::base64(&mac.finalize().into_bytes()))
}

/// The addresses typed as the TURN server (more than one with commas), as a
/// browser wants them: "turn:" added when it's left out. Err: one that isn't
/// an address a browser takes, as typed.
fn turn_urls(typed: &str) -> Vec<Result<String, String>> {
    typed.split(',').map(str::trim).filter(|s| !s.is_empty()).map(|s| turn_url(s).ok_or_else(|| s.to_string())).collect()
}

fn turn_url(s: &str) -> Option<String> {
    let (scheme, rest) = match s.split_once(':') {
        Some((a, rest)) if ["turn", "turns", "stun", "stuns"].iter().any(|x| a.eq_ignore_ascii_case(x)) => (a.to_ascii_lowercase(), rest),
        _ => ("turn".to_string(), s),
    };
    // (Capitals mean the same here; small letters are what every browser takes.)
    let (place, query) = rest.split_once('?').map_or((rest, None), |(a, b)| (a, Some(b.to_ascii_lowercase())));
    if query.as_deref().is_some_and(|q| !scheme.starts_with("turn") || !matches!(q, "transport=udp" | "transport=tcp")) {
        return None;
    }
    // host, host:port, [IPv6] or [IPv6]:port
    let (host, port) = match place.strip_prefix('[').and_then(|r| r.split_once(']')) {
        Some((ip, after)) => (ip.parse::<std::net::Ipv6Addr>().is_ok(), if after.is_empty() { None } else { Some(after.strip_prefix(':')?) }),
        None => {
            let (host, port) = place.split_once(':').map_or((place, None), |(h, p)| (h, Some(p)));
            (!host.is_empty() && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')), port)
        }
    };
    let port = port.is_none_or(|p| p.chars().all(|c| c.is_ascii_digit()) && p.parse::<u16>().is_ok_and(|n| n > 0));
    (host && port).then(|| format!("{scheme}:{place}{}", query.map(|q| format!("?{q}")).unwrap_or_default()))
}

/// Whether a TURN server's login is filled in (with a shared secret,
/// Cutaway makes the username).
fn has_turn_login(g: &GuestsConfig) -> bool {
    !g.turn_password.is_empty() && (g.turn_shared_secret || !g.turn_username.is_empty())
}

/// What's wrong with the TURN server as typed, for Settings.
pub fn turn_problem(g: &GuestsConfig) -> Option<String> {
    let urls = turn_urls(&g.turn_url);
    if let Some(Err(bad)) = urls.iter().find(|u| u.is_err()) {
        return Some(format!("\"{bad}\" isn't an address browsers can use, so guests aren't given it. It should look like turn:turn.example.com:3478"));
    }
    if urls.iter().flatten().any(|u| u.starts_with("turn")) && !has_turn_login(g) {
        return Some(if g.turn_shared_secret { "Type the shared secret in the Password box: until then guests aren't given this server.".into() } else { "It needs a username and a password: until both are filled in, guests aren't given this server.".into() });
    }
    None
}

pub fn screen_key(id: &str) -> String {
    format!("{id}.screen")
}

/// The hub id of a guest, phone or guest-screen spot.
fn spot_id(s: &SourceConfig) -> Option<String> {
    match (s.guest_screen_id(), s.link_id()) {
        (Some(of), _) => Some(screen_key(of)),
        (None, Some((id, _))) => Some(id.to_string()),
        (None, None) => None,
    }
}

/// The hub ids of every guest, phone and guest-screen spot in `sources`.
fn spot_ids(sources: &[SourceConfig]) -> HashSet<String> {
    sources.iter().filter_map(spot_id).collect()
}

/// The hub ids of the spots the audience can see, from the identities of
/// the sources on air. A close-up cut from a guest's picture shows them too.
pub fn spots_on_air(on_air: &[u64], sources: &[SourceConfig]) -> HashSet<String> {
    let mut ids = HashSet::new();
    for s in sources.iter().filter(|s| on_air.contains(&s.uid)) {
        // (A close-up can be cut from another close-up, once.)
        let mut shown = Some(s);
        for _ in 0..3 {
            let Some(s) = shown else { break };
            ids.extend(spot_id(s));
            shown = s.cut_from().and_then(|from| sources.iter().find(|p| p.name.trim().eq_ignore_ascii_case(from.trim())));
        }
    }
    ids
}

/// A note as it's sent: one line, no longer than a guest can take in.
pub fn note_text(text: &str) -> String {
    text.split(|c: char| c.is_control() || c.is_whitespace()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ").chars().take(NOTE_MAX).collect()
}

/// A new link id: 12 random letters and digits.
pub fn new_id() -> String {
    let mut b = [0u8; 12];
    let _ = getrandom::fill(&mut b);
    const A: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";
    b.iter().map(|x| A[(*x as usize) % A.len()] as char).collect()
}

fn rand_u32() -> u32 {
    let mut b = [0u8; 4];
    let _ = getrandom::fill(&mut b);
    u32::from_le_bytes(b)
}

impl Inner {
    /// Whether `page` may get back to a spot by itself.
    fn refuses(&self, id: &str, page: &str) -> Option<Refused> {
        match self.conns.get(id) {
            Some(c) => (c.page != page).then_some(Refused::Taken),
            None => self.hung_up.get(id).is_some_and(|p| p.iter().any(|p| p == page)).then_some(Refused::HungUp),
        }
    }

    /// How a page's own connection (its number, and what the page calls
    /// itself) stands, for that page.
    fn place_of(&self, id: &str, gen: u64, page: &str) -> &'static str {
        match self.conns.get(id) {
            Some(c) if c.gen == gen || (!page.is_empty() && c.page == page) => {
                if c.dead {
                    "gone"
                } else {
                    "on"
                }
            }
            _ => self.refuses(id, page).map_or("gone", Refused::word),
        }
    }
}

impl GuestHub {
    fn arc(&self) -> Arc<GuestHub> {
        self.me.lock_ok().upgrade().expect("hub")
    }

    fn wake(&self) {
        if let Some(w) = self.waker.lock_ok().as_ref() {
            w();
        }
        let e = self.inner.lock_ok();
        if let Some(l) = &e.engine {
            (l.waker)();
        }
    }

    fn log(&self, level: LogLevel, text: String) {
        let e = self.inner.lock_ok();
        if let Some(l) = &e.engine {
            l.status.lock_ok().push(level, text);
        } else {
            eprintln!("{text}");
        }
    }

    /// Someone joined or left a spot: in the log, and a passing message on
    /// the desk.
    fn note(&self, text: String, source: &str, left: bool) {
        let e = self.inner.lock_ok();
        if let Some(l) = &e.engine {
            let mut st = l.status.lock_ok();
            st.push(LogLevel::Info, text.clone());
            st.guest_notes.push(super::GuestNote { text, source: source.to_string(), left });
        } else {
            eprintln!("{text}");
        }
    }

    /// New settings: start, move or stop the guest page and the tunnel.
    pub fn apply(&self, cfg: &Config, waker: Arc<dyn Fn() + Send + Sync>) {
        *self.waker.lock_ok() = Some(waker.clone());
        let g = cfg.guests.clone();
        let mut inner = self.inner.lock_ok();
        inner.show = [cfg.podcast.show.trim(), cfg.ui.profile.trim()].into_iter().find(|s| !s.is_empty()).unwrap_or("the show").to_string();
        inner.talkback = cfg.mix.talkback_to_guests;
        let public = g.access == GuestAccess::Custom;
        let want_server = g.enabled;
        let same = inner.server.as_ref().is_some_and(|s| s.port == g.port && s.public == public);
        if !want_server {
            inner.server = None;
            inner.server_problem = None;
        } else if !same {
            inner.server = None;
            match self.start_server(g.port, public) {
                Ok(s) => {
                    inner.server = Some(s);
                    inner.server_problem = None;
                }
                Err(e) => inner.server_problem = Some(format!("{e:#}")),
            }
        }
        let provider = match g.access {
            GuestAccess::Tunnel => Some(Provider::Cloudflare),
            GuestAccess::Tailscale => Some(Provider::Tailscale),
            GuestAccess::Custom => None,
        };
        match provider.filter(|_| g.enabled && inner.server.is_some()) {
            None => inner.tunnel = None,
            Some(provider) => {
                if inner.tunnel.as_ref().is_none_or(|(p, was, _)| *p != g.port || *was != provider) {
                    // The old one closes first, so the port is free for the new one.
                    inner.tunnel = None;
                    inner.tunnel = Some((g.port, provider, Tunnel::start(g.port, provider, waker)));
                }
            }
        }
        if !g.enabled {
            // Everyone leaves.
            let conns: Vec<Conn> = inner.conns.drain().map(|(_, c)| c).collect();
            drop(inner);
            for c in conns {
                self.close_conn(c);
            }
            self.inner.lock_ok().cfg = g;
            return;
        }
        inner.cfg = g;
        // A guest whose spot was removed (or isn't in this show) is hung up
        // on: otherwise their call stays open, still hearing and seeing the
        // show, with nothing on the desk to kick them with.
        let spots = spot_ids(&cfg.sources);
        let gone: Vec<String> = inner.conns.keys().filter(|id| !spots.contains(*id)).cloned().collect();
        let gone: Vec<Conn> = gone.iter().filter_map(|id| inner.conns.remove(id)).collect();
        drop(inner);
        if !gone.is_empty() {
            for c in gone {
                self.close_conn(c);
            }
            self.wake();
        }
    }

    /// Cutaway is quitting: close the tunnel (its program would otherwise
    /// outlive Cutaway, the hub being kept for the life of the app), the
    /// guest page and every guest's call.
    pub fn shutdown(&self) {
        let mut inner = self.inner.lock_ok();
        let tunnel = inner.tunnel.take();
        let server = inner.server.take();
        let conns: Vec<Conn> = inner.conns.drain().map(|(_, c)| c).collect();
        drop(inner);
        drop((tunnel, server));
        for c in conns {
            self.close_conn(c);
        }
    }

    /// The guest page's public address, once there is one.
    pub fn base_url(&self) -> Option<String> {
        let inner = self.inner.lock_ok();
        inner.server.as_ref()?;
        match inner.cfg.access {
            GuestAccess::Tunnel | GuestAccess::Tailscale => inner.tunnel.as_ref().and_then(|(_, _, t)| t.address()),
            GuestAccess::Custom => Some(inner.cfg.public_url.trim().trim_end_matches('/').to_string()).filter(|u| u.starts_with("https://") || u.starts_with("http://")),
        }
    }

    pub fn link(&self, id: &str) -> Option<String> {
        self.base_url().map(|b| format!("{b}/g/{id}"))
    }

    /// The tunnel (or why guests can't reach the page).
    pub fn reach(&self) -> TunnelState {
        let inner = self.inner.lock_ok();
        if !inner.cfg.enabled {
            return TunnelState::Off;
        }
        if let Some(p) = &inner.server_problem {
            return TunnelState::Failed(format!("the guest page couldn't start: {p}"));
        }
        match inner.cfg.access {
            GuestAccess::Tunnel | GuestAccess::Tailscale => inner.tunnel.as_ref().map(|(_, _, t)| t.state.lock_ok().clone()).unwrap_or_default(),
            GuestAccess::Custom => {
                if inner.cfg.public_url.trim().starts_with("https://") {
                    TunnelState::Up(inner.cfg.public_url.trim().trim_end_matches('/').to_string())
                } else {
                    TunnelState::Failed("enter your https:// address".into())
                }
            }
        }
    }

    /// The name the guest on a link typed, while they're connected.
    pub fn guest_name(&self, id: &str) -> Option<String> {
        let inner = self.inner.lock_ok();
        inner.conns.get(id).map(|c| c.guest_name.trim().to_string()).filter(|n| !n.is_empty())
    }

    /// Every guest source, connected or not.
    pub fn guests(&self) -> Vec<GuestInfo> {
        let inner = self.inner.lock_ok();
        let now = Instant::now();
        let mut v: Vec<GuestInfo> = inner
            .slots
            .iter()
            .map(|(id, s)| {
                let c = inner.conns.get(id);
                GuestInfo {
                    id: id.clone(),
                    source: s.source.clone(),
                    connected: c.is_some_and(|c| c.connected),
                    connecting: c.is_some_and(|c| !c.connected),
                    dropped: c.is_some_and(|c| !c.connected && c.since.is_some()),
                    voice: c.is_some_and(|c| c.voice),
                    guest_name: c.map(|c| c.guest_name.clone()).unwrap_or_default(),
                    since: c.and_then(|c| c.since),
                    camera: s.camera,
                    screen: s.screen,
                    backup: Self::backup_of(&inner, id),
                    link: c.filter(|c| c.connected).and_then(|c| Self::link_of(c, s, now)),
                }
            })
            .collect();
        v.sort_by(|a, b| a.source.cmp(&b.source));
        v
    }

    /// A connected guest's quality: from their browser's reports, or poor
    /// outright when their picture has stopped coming.
    fn link_of(c: &Conn, s: &Slot, now: Instant) -> Option<(LinkQuality, String)> {
        let reported = c.link.as_ref().and_then(|l| l.current(now));
        let since_video = s.last_video.lock_ok().map(|t| now.duration_since(t));
        let started = c.since.is_some_and(|t| now.duration_since(t) > Duration::from_secs(5));
        let camera_on = !c.voice && c.link.as_ref().is_none_or(|l| l.camera_on);
        match since_video {
            Some(d) if started && camera_on && d > Duration::from_secs(3) => Some((LinkQuality::Poor, format!("no picture for {} s", d.as_secs()))),
            _ => reported,
        }
    }

    /// A guest's browser reporting on its connection; what it should show them.
    /// (`voice`: whether they're on without a camera, if it says.)
    fn link_report(&self, id: &str, report: &LinkReport, voice: Option<bool>) -> Option<(LinkQuality, String)> {
        let mut inner = self.inner.lock_ok();
        let c = inner.conns.get_mut(id)?;
        let now = Instant::now();
        let next = LinkState::update(c.link.as_ref(), judge(report), report.camera_on, now);
        let voice = voice.unwrap_or(c.voice);
        let changed = c.link.as_ref().map(|l| l.shown) != Some(next.shown) || c.voice != voice;
        let off = voice && !c.voice;
        c.voice = voice;
        let out = next.current(now);
        c.link = Some(next);
        if off {
            // (So their pictures aren't called late the moment it's back on.)
            if let Some(s) = inner.slots.get(id) {
                *s.last_video.lock_ok() = None;
            }
        }
        drop(inner);
        if changed {
            self.wake();
        }
        out
    }

    /// The take being recorded now: (token, folder, how long ago it started).
    fn recording(inner: &mut Inner) -> Option<(String, std::path::PathBuf, Duration)> {
        let (since, folder) = match &inner.engine.as_ref()?.status.lock_ok().rec {
            RecState::Recording { since, folder } => (*since, folder.clone()),
            _ => return None,
        };
        let token = match inner.takes.iter().find(|t| t.1 == folder) {
            Some(t) => t.0.clone(),
            None => {
                let t = new_id();
                inner.takes.push((t.clone(), folder.clone()));
                if inner.takes.len() > 8 {
                    inner.takes.remove(0);
                }
                t
            }
        };
        Some((token, folder, since.elapsed()))
    }

    fn backup_of(inner: &Inner, id: &str) -> Option<BackupInfo> {
        let current = inner.engine.as_ref().and_then(|e| match &e.status.lock_ok().rec {
            RecState::Recording { folder, .. } => Some(folder.clone()),
            _ => None,
        });
        // The latest take's, the part still coming in first.
        let mine: Vec<&BackupFile> = inner.backups.values().filter(|b| b.id == id).collect();
        let latest = inner.takes.iter().rev().find(|t| mine.iter().any(|b| b.take == t.0))?;
        let parts: Vec<&&BackupFile> = mine.iter().filter(|b| b.take == latest.0).collect();
        let open = parts.iter().find(|b| !b.done).or(parts.last())?;
        Some(BackupInfo {
            bytes: parts.iter().map(|b| b.bytes).sum(),
            done: parts.iter().all(|b| b.done),
            recording: current.as_ref() == Some(&latest.1),
            file: open.path.clone(),
        })
    }

    /// Write a note to a guest, which pops up on their page (and nowhere
    /// else). False if they haven't joined, or there's nothing in it.
    /// (Pages ask for these themselves, so one gets through even while the
    /// guest's picture is having trouble.)
    pub fn send_note(&self, id: &str, text: &str) -> bool {
        let text = note_text(text);
        let mut inner = self.inner.lock_ok();
        // (A phone camera or a shared screen has nobody reading it.)
        if text.is_empty() || !inner.slots.get(id).is_some_and(|s| !s.camera && !s.screen) {
            return false;
        }
        let Some(c) = inner.conns.get_mut(id).filter(|c| c.since.is_some()) else { return false };
        c.note = Some((self.gens.fetch_add(1, Ordering::Relaxed), text));
        true
    }

    /// What the guest's page needs to know while they're on: whether their
    /// picture (or the screen they're sharing) is in the program, the last
    /// note to them, and whether the show is recording (and so whether to
    /// record a backup). With it, a mark that changes when any of it does,
    /// and whether they've joined. `who`: the number of the asking page's
    /// connection and what the page calls itself, to hear how that stands.
    fn state_of(&self, id: &str, who: Option<(u64, &str)>) -> Option<(serde_json::Value, String, bool)> {
        // (Asked with the hub let go: it takes the switcher's lock.)
        let ask = self.inner.lock_ok().engine.as_ref().map(|e| e.on_air.clone());
        let seen = ask.map(|f| f()).unwrap_or_default();
        let mut inner = self.inner.lock_ok();
        if !inner.cfg.enabled {
            return None;
        }
        let camera = inner.slots.get(id)?.camera;
        // (Still on through a moment's trouble with their connection: their
        // last picture is up there, and they can be back any second.)
        let shown = |key: &str| seen.contains(key) && inner.conns.get(key).is_some_and(|c| c.since.is_some());
        let on_air = shown(id) || shown(&screen_key(id));
        let joined = inner.conns.contains_key(id);
        let note = inner.conns.get(id).and_then(|c| c.note.clone());
        let backup = inner.cfg.backup && !camera;
        let rec = if backup { Self::recording(&mut inner) } else { None };
        let you = who.map(|(gen, page)| inner.place_of(id, gen, page));
        let mark = format!("{}.{}.{}.{}", on_air as u8, note.as_ref().map_or(0, |n| n.0), rec.as_ref().map_or("", |r| r.0.as_str()), you.unwrap_or(""));
        let mut v = match rec {
            Some((take, _, elapsed)) => serde_json::json!({ "backup": true, "recording": true, "take": take, "elapsedMs": elapsed.as_millis() as u64 }),
            None => serde_json::json!({ "backup": backup, "recording": false }),
        };
        v["onAir"] = on_air.into();
        if let Some(you) = you {
            v["you"] = you.into();
        }
        if let Some((n, text)) = note {
            v["note"] = serde_json::json!({ "n": n, "text": text });
        }
        Some((v, mark, joined))
    }

    /// The answer to a page asking how things are. A page that says what it
    /// has `seen` hears back as soon as that changes, so a light turns red
    /// or a note appears at once without it asking many times a second.
    fn state_json(&self, id: &str, seen: Option<&str>, who: Option<(u64, &str)>) -> Option<String> {
        let asked = Instant::now();
        loop {
            let (mut v, mark, joined) = self.state_of(id, who)?;
            if seen != Some(mark.as_str()) || !joined || asked.elapsed() >= STATE_WAIT {
                v["seen"] = mark.into();
                v["waitedMs"] = (asked.elapsed().as_millis() as u64).into();
                return Some(v.to_string());
            }
            std::thread::sleep(STATE_STEP);
        }
    }

    /// A piece of a guest's backup recording. `at_ms`: when (after the
    /// take began) their recording started, with the first piece.
    #[allow(clippy::too_many_arguments)]
    /// Whether a backup piece for `take` from link `id` would be taken, checked
    /// before any of it is read (so the public address can't be used to make
    /// Cutaway hold lots of data for links that don't exist).
    fn backup_wanted(&self, id: &str, take: &str, part: &str) -> std::result::Result<(), (&'static str, String)> {
        let inner = self.inner.lock_ok();
        if !inner.cfg.enabled || !inner.cfg.backup {
            return Err(("403 Forbidden", "backup recordings are off".into()));
        }
        if !inner.slots.get(id).is_some_and(|s| !s.camera) {
            return Err(("404 Not Found", "this link isn't active".into()));
        }
        if !inner.takes.iter().any(|t| t.0 == take) {
            return Err(("404 Not Found", "that recording has gone".into()));
        }
        // (Said before it's all sent, on a slow connection.)
        if inner.backups.get(&(id.to_string(), take.to_string(), part.to_string())).is_some_and(|b| b.given_up) {
            return Err((GIVEN_UP.0, GIVEN_UP.1.into()));
        }
        Ok(())
    }

    /// Where the recording in `folder` carried on when its drive stopped:
    /// the same name, on the backup drive.
    fn moved_to(inner: &mut Inner, folder: &std::path::Path) -> Option<std::path::PathBuf> {
        // (The one recording now is on the list from here on, the latest last.)
        Self::recording(inner);
        let later = inner.takes.iter().map(|t| &t.1).skip_while(|f| f.as_path() != folder).skip(1);
        later.filter(|f| f.file_name() == folder.file_name()).last().cloned()
    }

    /// Whether another recording than `take` is being made now. (Its folder
    /// can't be written to any more, then: they chose another one.)
    fn another_records(inner: &mut Inner, take: &str) -> bool {
        Self::recording(inner).is_some_and(|r| r.0 != take)
    }

    /// Whether guests' own recordings, or parts of them, are in this
    /// recording's `folder`.
    pub fn has_backups_in(&self, folder: &std::path::Path) -> bool {
        self.inner.lock_ok().backups.values().any(|b| b.next > 0 && b.path.starts_with(folder))
    }

    fn backup_piece(&self, id: &str, take: &str, part: &str, seq: u64, ext: &str, at_ms: Option<f64>, last: bool, data: &[u8]) -> std::result::Result<(), (&'static str, String)> {
        let ok_id = |s: &str| !s.is_empty() && s.len() <= 32 && s.chars().all(|c| c.is_ascii_alphanumeric());
        if !ok_id(take) || !ok_id(part) || !matches!(ext, "webm" | "mp4") {
            return Err(("400 Bad Request", "bad request".into()));
        }
        let key = (id.to_string(), take.to_string(), part.to_string());
        let (path, next, fresh, source) = {
            let mut inner = self.inner.lock_ok();
            if !inner.cfg.enabled || !inner.cfg.backup {
                return Err(("403 Forbidden", "backup recordings are off".into()));
            }
            let Some(slot) = inner.slots.get(id).filter(|s| !s.camera) else {
                return Err(("404 Not Found", "this link isn't active".into()));
            };
            let source = slot.source.clone();
            let Some(folder) = inner.takes.iter().find(|t| t.0 == take).map(|t| t.1.clone()) else {
                return Err(("404 Not Found", "that recording has gone".into()));
            };
            let r = match inner.backups.get(&key) {
                Some(b) => (b.path.clone(), b.next, false, source),
                None => {
                    if seq != 0 {
                        return Err(("409 Conflict", "expected piece 0".into()));
                    }
                    // (None of it has come yet: all of it can go where the
                    // recording is now.)
                    let moved = Self::moved_to(&mut inner, &folder);
                    let elsewhere = moved.is_none() && Self::another_records(&mut inner, take);
                    let folder = moved.unwrap_or(folder);
                    let dir = folder.join("Guests");
                    if let Err(e) = std::fs::create_dir_all(&dir) {
                        return Err(if elsewhere { (GIVEN_UP.0, GIVEN_UP.1.into()) } else { ("500 Error", format!("can't make {}: {e}", dir.display())) });
                    }
                    let base = crate::util::safe_file_name(&source);
                    let taken: Vec<std::path::PathBuf> = inner.backups.values().map(|b| b.path.clone()).collect();
                    let path = (1..)
                        .map(|n| dir.join(if n == 1 { format!("{base}_backup.{ext}") } else { format!("{base}_backup_{n}.{ext}") }))
                        // (Numbered whatever the kind of file, so parts read in order.)
                        .find(|p| ["webm", "mp4"].iter().all(|e| !p.with_extension(e).exists() && !taken.contains(&p.with_extension(e))))
                        .unwrap();
                    inner.backups.insert(key.clone(), BackupFile { id: id.to_string(), path: path.clone(), next: 0, bytes: 0, done: false, take: take.to_string(), writing: false, given_up: false });
                    (path, 0, true, source)
                }
            };
            // This piece is being written: the same piece sent again
            // meanwhile (a retry) waits its turn instead of going in twice.
            if seq == r.1 {
                if let Some(b) = inner.backups.get_mut(&key) {
                    if b.writing {
                        return Err(("429 Too Many Requests", format!("still writing piece {seq}")));
                    }
                    b.writing = true;
                }
            }
            r
        };
        if seq < next {
            return Ok(()); // sent again: already have it
        }
        if seq > next {
            return Err(("409 Conflict", format!("expected piece {next}")));
        }
        let write = || -> std::io::Result<()> {
            // (Not opened to append: Windows won't shorten a file that is.)
            let mut f = std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(&path)?;
            // A full drive takes part of a piece before it says so, and the
            // piece is sent again: none of it may stay, or the file is broken
            // from there on. (Looked at first too: a drive that went away
            // couldn't be tidied then.)
            let len = f.metadata()?.len();
            let had = self.inner.lock_ok().backups.get(&key).map_or(0, |b| b.bytes).min(len);
            if len > had {
                f.set_len(had)?;
            }
            f.seek(std::io::SeekFrom::End(0))?;
            let wrote = f.write_all(data).and_then(|_| f.flush());
            if wrote.is_err() {
                let _ = f.set_len(had);
            }
            wrote
        };
        let written = write();
        let mut given_up = false;
        {
            let mut inner = self.inner.lock_ok();
            // (Trying again is right when the drive may be back in a moment.
            // Not when the recording has left it: what's behind this piece
            // would never come.)
            let folder = path.parent().and_then(|g| g.parent()).unwrap_or(&path);
            let moved = written.is_err() && Self::moved_to(&mut inner, folder).is_some();
            let gone = moved || (written.is_err() && Self::another_records(&mut inner, take));
            if gone && next == 0 {
                // (Nothing of it was kept there: sent again, it starts in
                // the other folder, if the recording moved to one.)
                inner.backups.remove(&key);
                return Err(if moved { ("500 Error", "the recording has just moved to another folder".into()) } else { (GIVEN_UP.0, GIVEN_UP.1.into()) });
            }
            if let Some(b) = inner.backups.get_mut(&key) {
                b.writing = false;
                if gone {
                    given_up = !std::mem::replace(&mut b.given_up, true);
                    b.done = true;
                }
            }
            if gone {
                drop(inner);
                if given_up {
                    let file = path.file_name().unwrap_or_default().to_string_lossy();
                    self.log(LogLevel::Warning, if moved {
                        format!("{source}'s own recording ({file}) stops where the main recording drive did. It carries on in a new file on the backup drive")
                    } else {
                        format!("{source}'s own recording ({file}) stops where its drive did")
                    });
                }
                self.wake();
                return Err((GIVEN_UP.0, GIVEN_UP.1.into()));
            }
        }
        written.map_err(|e| ("500 Error", format!("can't write {}: {e}", path.display())))?;
        if fresh {
            if let Some(at) = at_ms {
                let note = format!(
                    "{}: {}'s own recording, uploaded from their browser.\nIt starts {:.2} s after the main recording (line them up by the sound if it matters).\n",
                    path.file_name().unwrap_or_default().to_string_lossy(),
                    source,
                    at / 1000.0
                );
                let _ = std::fs::write(path.with_extension("txt"), note);
            }
        }
        let (done_now, bytes) = {
            let mut inner = self.inner.lock_ok();
            let Some(b) = inner.backups.get_mut(&key) else { return Ok(()) };
            b.next += 1;
            b.bytes += data.len() as u64;
            let done_now = last && !b.done;
            b.done |= last;
            (done_now, b.bytes)
        };
        if done_now {
            let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
            self.log(LogLevel::Info, format!("{source}'s backup recording is in: Guests/{name} ({:.1} MB)", bytes as f64 / 1e6));
        }
        self.wake();
        Ok(())
    }

    /// Whether a page asking to hang up would hang up on somebody else.
    /// `gen`: the number its connection was given (none: a page from before
    /// there were numbers). If the link has a newer one by now (they joined
    /// again on another device, then closed the old page), that one stays on.
    fn is_anothers(&self, id: &str, gen: Option<u64>, page: &str) -> bool {
        let asks = gen.is_some() || !page.is_empty();
        asks && self.inner.lock_ok().conns.get(id).is_some_and(|c| gen != Some(c.gen) && (page.is_empty() || c.page != page))
    }

    /// A guest's page says they left.
    fn leave(&self, id: &str, gen: Option<u64>, page: &str) {
        if self.is_anothers(id, gen, page) {
            return;
        }
        self.hang_up(&screen_key(id));
        self.hang_up(id);
    }

    /// Disconnect a guest from the desk: their page doesn't get back by
    /// itself (they can still press Join again).
    pub fn kick(&self, id: &str) {
        let mut inner = self.inner.lock_ok();
        if let Some(page) = inner.conns.get(id).map(|c| c.page.clone()).filter(|p| !p.is_empty()) {
            let pages = inner.hung_up.entry(id.to_string()).or_default();
            pages.retain(|p| *p != page);
            pages.push(page);
            if pages.len() > HUNG_UP_KEPT {
                pages.remove(0);
            }
        }
        drop(inner);
        self.hang_up(id);
    }

    fn hang_up(&self, id: &str) {
        let mut inner = self.inner.lock_ok();
        let source = inner.slots.get(id).map(|s| s.source.clone()).unwrap_or_default();
        let camera = inner.slots.get(id).is_some_and(|s| s.camera);
        let screen = inner.slots.get(id).is_some_and(|s| s.screen);
        let c = inner.conns.remove(id);
        drop(inner);
        if let Some(c) = c {
            let who = if camera { "The phone".to_string() } else if c.guest_name.is_empty() { "The guest".to_string() } else { c.guest_name.clone() };
            let was_on = c.connected;
            self.close_conn(c);
            if was_on {
                self.log(LogLevel::Info, if screen { format!("{who} stopped sharing their screen ({source})") } else { format!("{who} left ({source})") });
            }
            self.wake();
        }
    }

    fn close_conn(&self, c: Conn) {
        c.close(self.rt());
    }

    /// Someone who dropped out hasn't got back for a good while: their spot
    /// is free again. (Their page keeps trying, and is let in if it gets
    /// through.)
    fn give_up_on(&self, id: &str, after: Duration) {
        let mut inner = self.inner.lock_ok();
        if !inner.conns.get(id).is_some_and(|c| !c.connected && c.lost.is_some_and(|t| t.elapsed() > after)) {
            return;
        }
        let c = inner.conns.remove(id).unwrap();
        let slot = inner.slots.get(id);
        let source = slot.map(|s| s.source.clone()).unwrap_or_default();
        let (camera, screen) = (slot.is_some_and(|s| s.camera), slot.is_some_and(|s| s.screen));
        drop(inner);
        let who = if camera { "The phone" } else if c.guest_name.is_empty() { "The guest" } else { c.guest_name.as_str() };
        self.note(if screen { format!("{who}'s screen hasn't come back ({source})") } else { format!("{who} hasn't come back ({source})") }, &source, false);
        self.close_conn(c);
        self.wake();
    }

    pub fn attach_engine(&self, link: EngineLink) {
        let mut inner = self.inner.lock_ok();
        inner.engine = Some(link);
        let feeding = inner.conns.values().any(|c| c.video_out.is_some());
        drop(inner);
        if feeding {
            self.ensure_program_feed();
        }
    }

    /// The engine's audio inputs changed (added, removed or moved).
    pub fn set_engine_inputs(&self, inputs: Vec<(String, usize)>) {
        if let Some(e) = self.inner.lock_ok().engine.as_mut() {
            e.inputs = inputs;
        }
    }

    pub fn detach_engine(&self) {
        let mut inner = self.inner.lock_ok();
        inner.engine = None;
        if let Some(stop) = inner.program_feed.take() {
            stop.store(true, Ordering::Relaxed);
        }
    }

    // ---- the guest page ----------------------------------------------------------------

    fn start_server(&self, port: u16, public: bool) -> Result<Server> {
        let addr = if public { format!("0.0.0.0:{port}") } else { format!("127.0.0.1:{port}") };
        let listener = TcpListener::bind(&addr).with_context(|| format!("port {port} is in use (change it in Sources › Guests)"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let hub = self.arc();
        let busy = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let thread = std::thread::Builder::new().name("guest page".into()).spawn(move || {
            while !s2.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok(_) if s2.load(Ordering::Relaxed) => break,
                    Ok((conn, _)) => {
                        // (The page can be on the internet: at most this many
                        // requests at once, so nobody can tie up every thread.)
                        if busy.load(Ordering::Relaxed) >= MAX_REQUESTS {
                            drop(conn);
                            continue;
                        }
                        busy.fetch_add(1, Ordering::Relaxed);
                        let hub = hub.clone();
                        let count = busy.clone();
                        let spawned = std::thread::Builder::new().name("guest request".into()).spawn(move || {
                            let _ = conn.set_nonblocking(false);
                            if let Err(e) = handle(conn, &hub) {
                                eprintln!("guest page: {e}");
                            }
                            count.fetch_sub(1, Ordering::Relaxed);
                        });
                        if spawned.is_err() {
                            busy.fetch_sub(1, Ordering::Relaxed);
                        }
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(500)),
                }
            }
        })?;
        Ok(Server { port, public, stop, thread: Some(thread) })
    }

    /// The address and relay servers for a connection (`who`: the guest
    /// it's for, which a time-limited TURN login is made out to).
    fn ice_servers(&self, who: &str) -> Vec<RTCIceServer> {
        let cfg = self.inner.lock_ok().cfg.clone();
        let mut v = vec![RTCIceServer { urls: STUN.iter().map(|s| s.to_string()).collect(), ..Default::default() }];
        if !cfg.turn_url.trim().is_empty() {
            let (username, credential) = if cfg.turn_shared_secret {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                turn_login(&cfg.turn_password, now + TURN_LOGIN_LASTS, who)
            } else {
                (cfg.turn_username.clone(), cfg.turn_password.clone())
            };
            // (Only what a browser takes: one bad address, or a missing login,
            // and a guest couldn't join at all. Settings says what's wrong.)
            let login = has_turn_login(&cfg);
            let urls: Vec<String> = turn_urls(&cfg.turn_url).into_iter().flatten().filter(|u| login || u.starts_with("stun")).collect();
            if !urls.is_empty() {
                v.push(RTCIceServer { urls, username, credential });
            }
        }
        v
    }

    fn info_json(&self, id: &str) -> Option<String> {
        let inner = self.inner.lock_ok();
        if !inner.cfg.enabled {
            return None;
        }
        let slot = inner.slots.get(id)?;
        let camera = slot.camera;
        let (show, rv) = (inner.show.clone(), inner.cfg.return_video && !camera);
        let backup = inner.cfg.backup && !camera;
        let source = slot.source.clone();
        // Whether there's a source for their screen, so the page offers to share it.
        let screen = !camera && inner.slots.contains_key(&screen_key(id));
        drop(inner);
        let ice: Vec<serde_json::Value> = self
            .ice_servers(id)
            .into_iter()
            .map(|s| if s.username.is_empty() { serde_json::json!({ "urls": s.urls }) } else { serde_json::json!({ "urls": s.urls, "username": s.username, "credential": s.credential }) })
            .collect();
        Some(serde_json::json!({ "show": show, "slot": source, "returnVideo": rv, "camera": camera, "screen": screen, "backup": backup, "iceServers": ice }).to_string())
    }

    // ---- connecting --------------------------------------------------------------------

    /// A guest's offer in, Cutaway's answer out, with the number of this
    /// connection (for `leave`).
    async fn negotiate(self: Arc<Self>, id: String, offer: String, who: Joiner) -> Result<(String, u64)> {
        let (return_video, camera) = {
            let inner = self.inner.lock_ok();
            let Some(slot) = inner.slots.get(&id).filter(|_| inner.cfg.enabled) else {
                bail!("this link isn't active");
            };
            if let Some(why) = inner.refuses(&id, &who.page).filter(|_| who.again) {
                return Err(why.into());
            }
            (inner.cfg.return_video && !slot.camera && !slot.screen, slot.camera || slot.screen)
        };
        let gen = self.gens.fetch_add(1, Ordering::Relaxed);

        let mut me = MediaEngine::default();
        let opus = RTCRtpCodec { mime_type: MIME_TYPE_OPUS.to_owned(), clock_rate: 48_000, channels: 2, sdp_fmtp_line: "minptime=10;useinbandfec=1".into(), rtcp_feedback: vec![] };
        me.register_codec(RTCRtpCodecParameters { rtp_codec: opus.clone(), payload_type: 111 }, RtpCodecKind::Audio)?;
        let fb = || vec![RTCPFeedback { typ: "nack".into(), parameter: String::new() }, RTCPFeedback { typ: "nack".into(), parameter: "pli".into() }, RTCPFeedback { typ: "ccm".into(), parameter: "fir".into() }];
        let h264 = |profile: &str| RTCRtpCodec {
            mime_type: MIME_TYPE_H264.to_owned(),
            clock_rate: 90_000,
            channels: 0,
            sdp_fmtp_line: format!("level-asymmetry-allowed=1;packetization-mode=1;profile-level-id={profile}"),
            rtcp_feedback: fb(),
        };
        for (pt, profile) in [(102u8, "42e01f"), (104, "42001f"), (106, "4d001f"), (108, "640c1f"), (112, "640032")] {
            me.register_codec(RTCRtpCodecParameters { rtp_codec: h264(profile), payload_type: pt }, RtpCodecKind::Video)?;
        }
        let registry = register_default_interceptors(rtc::interceptor::Registry::new(), &mut me)?;
        let config = RTCConfigurationBuilder::new().with_ice_servers(self.ice_servers(&id)).build();
        let (gathered_tx, mut gathered_rx) = webrtc::runtime::channel::<()>(1);
        let handler = Arc::new(Handler { hub: Arc::downgrade(&self), id: id.clone(), gen, gathered: gathered_tx });
        let runtime = webrtc::runtime::default_runtime().ok_or_else(|| anyhow!("no async runtime"))?;
        let pc: Arc<dyn PeerConnection> = Arc::new(
            PeerConnectionBuilder::new()
                .with_configuration(config)
                .with_media_engine(me)
                .with_interceptor_registry(registry)
                .with_handler(handler)
                .with_runtime(runtime)
                .with_udp_addrs(vec!["0.0.0.0:0"])
                .build()
                .await?,
        );
        pc.set_remote_description(RTCSessionDescription::offer(offer)?).await.map_err(|e| anyhow!("the browser's offer wasn't usable: {e}"))?;

        // What the guest hears and sees.
        let track = |kind: RtpCodecKind, codec: RTCRtpCodec, name: &str| -> Result<Arc<TrackLocalStaticSample>> {
            Ok(Arc::new(TrackLocalStaticSample::new(
                Instant::now(),
                MediaStreamTrack::new(
                    "cutaway".to_owned(),
                    format!("cutaway-{name}"),
                    format!("Cutaway {name}"),
                    kind,
                    vec![RTCRtpEncodingParameters { rtp_coding_parameters: RTCRtpCodingParameters { ssrc: Some(rand_u32()), ..Default::default() }, codec, ..Default::default() }],
                ),
            )?))
        };
        // (A phone camera gets nothing back.)
        let audio = if camera {
            None
        } else {
            let a = track(RtpCodecKind::Audio, opus, "audio")?;
            let s = pc.add_track(a.clone() as Arc<dyn TrackLocal>).await?;
            Some((a, s))
        };
        // (A browser without H.264 gets no picture back, but can still join.)
        let video = if return_video {
            let v = track(RtpCodecKind::Video, h264("42e01f"), "program")?;
            match pc.add_track(v.clone() as Arc<dyn TrackLocal>).await {
                Ok(s) => Some((v, s)),
                Err(e) => {
                    eprintln!("guest {id}: no program picture for them ({e})");
                    None
                }
            }
        } else {
            None
        };

        let answer = pc.create_answer(None).await?;
        pc.set_local_description(answer).await?;
        // Every way to reach Cutaway, in the one answer.
        let _ = tokio::time::timeout(Duration::from_secs(4), gathered_rx.recv()).await;
        let sdp = pc.local_description().await.ok_or_else(|| anyhow!("no answer was made"))?.sdp;

        // Senders for the return feeds.
        let stop = Arc::new(AtomicBool::new(false));
        if let Some((audio, audio_sender)) = audio {
            let (atx, arx) = tokio::sync::mpsc::channel::<bytes::Bytes>(100);
            self.rt().spawn(write_samples(audio, audio_sender, arx, Duration::from_millis(20)));
            let hub = self.clone();
            let (id, stop) = (id.clone(), stop.clone());
            std::thread::Builder::new().name("guest return".into()).spawn(move || return_audio(hub, id, atx, stop))?;
        }
        let video_out = video.map(|(track, sender)| {
            let (vtx, vrx) = tokio::sync::mpsc::channel::<bytes::Bytes>(30);
            self.rt().spawn(write_samples(track, sender, vrx, Duration::from_nanos((NS_PER_SEC / RETURN_FPS as i64) as u64)));
            vtx
        });
        let name = who.name.trim().chars().take(40).collect::<String>();
        // (Fonts for it are found now, not as they come on air.)
        super::shaping::get_ready(vec![name.clone()]);
        let mut new = Conn { gen, pc, guest_name: name, connected: false, since: None, video_out, stop, link: None, note: None, page: who.page, voice: who.voice, lost: None, dead: false, told: false };
        // Joining (or joining again) replaces the connection there was: only
        // now that this one's ready, so a page whose own has gone never finds
        // the spot empty while another device is on its way in.
        let mut inner = self.inner.lock_ok();
        if let Some(why) = inner.refuses(&id, &new.page).filter(|_| who.again) {
            drop(inner);
            self.close_conn(new);
            return Err(why.into());
        }
        let old = inner.conns.remove(&id);
        if let Some(c) = old.as_ref().filter(|c| !new.page.is_empty() && c.page == new.page && c.since.is_some()) {
            // The same page, back after its connection dropped: the same
            // person in the same place.
            new.since = c.since;
            new.note = c.note.clone();
            new.lost = c.lost.or_else(|| Some(Instant::now()));
            new.told = c.told;
        }
        // (Only this page's own: another one disconnected stays off.)
        if let Some(pages) = inner.hung_up.get_mut(&id) {
            pages.retain(|p| *p != new.page);
        }
        inner.conns.insert(id, new);
        drop(inner);
        if let Some(c) = old {
            self.close_conn(c);
        }
        if return_video {
            self.ensure_program_feed();
        }
        self.wake();
        Ok((sdp, gen))
    }

    /// The program, encoded once for every guest who sees it.
    fn ensure_program_feed(&self) {
        let mut inner = self.inner.lock_ok();
        if inner.program_feed.is_some() || inner.engine.is_none() {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        inner.program_feed = Some(stop.clone());
        drop(inner);
        let hub = self.arc();
        let _ = std::thread::Builder::new().name("guest program".into()).spawn(move || {
            if let Err(e) = program_feed(&hub, &stop) {
                hub.log(LogLevel::Warning, format!("Guests can't see the program: {e:#}"));
            }
            let mut inner = hub.inner.lock_ok();
            if inner.program_feed.as_ref().is_some_and(|s| Arc::ptr_eq(s, &stop)) {
                inner.program_feed = None;
            }
        });
    }

    fn connection_changed(&self, id: &str, gen: u64, state: RTCPeerConnectionState) {
        // The hub's lock is handed over and is always gone by the time
        // this wakes the desk: waking takes the same lock, and holding it
        // there froze the whole app the moment a guest's Wi-Fi dropped.
        if self.connection_state(self.inner.lock_ok(), id, gen, state) {
            self.wake();
        }
    }

    /// What a change in a guest's connection means, with the hub locked
    /// (`inner`, let go before anything else takes it). Whether it was
    /// theirs (not an old connection's).
    fn connection_state(&self, mut inner: std::sync::MutexGuard<'_, Inner>, id: &str, gen: u64, state: RTCPeerConnectionState) -> bool {
        let source = inner.slots.get(id).map(|s| s.source.clone()).unwrap_or_default();
        let Some(c) = inner.conns.get_mut(id).filter(|c| c.gen == gen) else { return false };
        match state {
            RTCPeerConnectionState::Connected => {
                // They joined the first time they connect: a link that
                // drops for a moment and comes back isn't a second join.
                let first = c.since.is_none();
                c.connected = true;
                c.lost = None;
                let back = std::mem::take(&mut c.told);
                c.since.get_or_insert_with(Instant::now);
                let who = if c.guest_name.is_empty() { "A guest".to_string() } else { c.guest_name.clone() };
                let camera = inner.slots.get(id).is_some_and(|s| s.camera);
                let screen = inner.slots.get(id).is_some_and(|s| s.screen);
                if let Some(s) = inner.slots.get(id) {
                    s.want_key.store(true, Ordering::Relaxed);
                }
                drop(inner);
                self.keyframe.store(true, Ordering::Relaxed);
                if first {
                    self.note(
                        if screen {
                            format!("{who} is sharing their screen ({source})")
                        } else if camera {
                            format!("A phone is connected as {source}")
                        } else {
                            format!("{who} joined as {source}")
                        },
                        &source,
                        false,
                    );
                } else if back {
                    self.note(if screen { format!("{who}'s screen is back ({source})") } else if camera { format!("The phone is back ({source})") } else { format!("{who} is back ({source})") }, &source, false);
                }
            }
            RTCPeerConnectionState::Disconnected => {
                c.connected = false;
                drop(inner);
            }
            // Their page gets back by itself: until it does (or they've been
            // gone a good while), their place is kept.
            RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed if !c.page.is_empty() && c.since.is_some() => {
                c.connected = false;
                c.link = None;
                c.video_out = None;
                c.lost.get_or_insert_with(Instant::now);
                let closed = std::mem::replace(&mut c.dead, true);
                let told = std::mem::replace(&mut c.told, true);
                if !closed {
                    c.close(self.rt());
                }
                let who = c.guest_name.clone();
                let slot = inner.slots.get(id);
                let (camera, screen) = (slot.is_some_and(|s| s.camera), slot.is_some_and(|s| s.screen));
                drop(inner);
                if !told {
                    let who = if camera { "the phone" } else if who.is_empty() { "the guest" } else { who.as_str() };
                    let (s, its) = if screen { ("'s screen", "its") } else { ("", if camera { "its" } else { "their" }) };
                    self.note(format!("Getting {who}{s} back: {its} connection dropped ({source})"), &source, true);
                }
            }
            RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed => {
                let c = inner.conns.remove(id).unwrap();
                let was = c.connected || c.since.is_some();
                let camera = inner.slots.get(id).is_some_and(|s| s.camera);
                let screen = inner.slots.get(id).is_some_and(|s| s.screen);
                let who = if camera { "The phone".to_string() } else if c.guest_name.is_empty() { "The guest".to_string() } else { c.guest_name.clone() };
                drop(inner);
                self.close_conn(c);
                if was {
                    self.note(if screen { format!("{who} stopped sharing their screen ({source})") } else { format!("{who} left ({source})") }, &source, true);
                } else if state == RTCPeerConnectionState::Failed {
                    self.log(LogLevel::Warning, format!("{who} couldn't connect to {source}: their network blocks direct connections. A TURN server (Sources › Guests) gets round that."));
                }
            }
            _ => drop(inner),
        }
        true
    }

    /// Run `f` on the guest source's decoder, if the engine has it.
    fn with_slot<T>(&self, id: &str, f: impl FnOnce(&Slot) -> T) -> Option<T> {
        let inner = self.inner.lock_ok();
        inner.slots.get(id).map(f)
    }

    /// The guest source's decoder, to feed without holding up the hub
    /// (decoding can take a while; other guests and the page shouldn't wait).
    fn feeder_of(&self, id: &str) -> Option<(Arc<Mutex<Feeder>>, Arc<Mutex<Option<Instant>>>)> {
        self.with_slot(id, |s| (s.feeder.clone(), s.last_video.clone()))
    }

    /// Whether someone is on without their camera, by what their page last
    /// said. (Not once it's been quiet a while: then the pictures that come
    /// are shown, whatever they are.)
    fn without_camera(&self, id: &str) -> bool {
        self.inner.lock_ok().conns.get(id).is_some_and(|c| c.voice && c.link.as_ref().is_none_or(|l| l.at.elapsed() < LINK_STALE))
    }

    /// Which of the engine's inputs are the guest's own voice (to leave
    /// out of what they hear).
    fn feed_minus(&self, id: &str) -> Option<u64> {
        let inner = self.inner.lock_ok();
        let engine = inner.engine.as_ref()?;
        let source = inner.slots.get(id)?.source.to_lowercase();
        let own = engine.inputs.iter().find(|(d, _)| d.trim().to_lowercase().strip_prefix("source:").is_some_and(|n| n.trim() == source)).map(|(_, i)| *i);
        Some(own.filter(|i| *i < 64).map(|i| 1u64 << i).unwrap_or(0))
    }

    /// Tap the engine's mix for a guest: everything but their own voice.
    fn feed_tap(&self, id: &str) -> Option<(u64, crossbeam_channel::Receiver<AudioBlock>, MixTaps)> {
        let minus = self.feed_minus(id)?;
        let inner = self.inner.lock_ok();
        let engine = inner.engine.as_ref()?;
        let (tx, rx) = bounded(200);
        let tap = self.tap_ids.fetch_add(1, Ordering::Relaxed);
        engine.mix_taps.lock_ok().push((tap, MixKind::Feed { stream: false, minus, talkback: inner.talkback }, tx));
        Some((tap, rx, engine.mix_taps.clone()))
    }
}

/// Write samples to a track in order, as they come.
async fn write_samples(track: Arc<TrackLocalStaticSample>, sender: Arc<dyn RtpSender>, mut rx: tokio::sync::mpsc::Receiver<bytes::Bytes>, duration: Duration) {
    let Some(&ssrc) = track.ssrcs().await.first() else { return };
    let mut pt = None;
    while let Some(data) = rx.recv().await {
        if pt.is_none() {
            pt = sender.get_parameters().await.ok().and_then(|p| p.rtp_parameters.codecs.first().map(|c| c.payload_type));
        }
        let Some(pt) = pt else { continue };
        let sample = Sample { data, duration, ..Sample::new(Instant::now()) };
        if track.sample_writer(ssrc, pt).write_sample(&sample).await.is_err() && rx.is_closed() {
            break;
        }
    }
}

/// The guest's ears: the mix without them, as Opus.
fn return_audio(hub: Arc<GuestHub>, id: String, tx: tokio::sync::mpsc::Sender<bytes::Bytes>, stop: Arc<AtomicBool>) {
    let Ok(mut enc) = super::opus::Encoder::new(64_000) else { return };
    while !stop.load(Ordering::Relaxed) {
        // (Again after the engine restarts.)
        let Some((tap, rx, taps)) = hub.feed_tap(&id) else {
            std::thread::sleep(Duration::from_millis(300));
            continue;
        };
        let mut checked = Instant::now();
        loop {
            match rx.recv_timeout(Duration::from_millis(300)) {
                Ok(block) => {
                    for p in enc.push(&block.samples) {
                        let _ = tx.try_send(bytes::Bytes::from(p));
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            // Their own voice added as an input (or moved) since: still
            // left out of what they hear.
            if checked.elapsed() > Duration::from_secs(1) {
                checked = Instant::now();
                if let Some(now) = hub.feed_minus(&id) {
                    for t in taps.lock_ok().iter_mut().filter(|t| t.0 == tap) {
                        if let MixKind::Feed { minus, .. } = &mut t.1 {
                            *minus = now;
                        }
                    }
                }
            }
            if stop.load(Ordering::Relaxed) || tx.is_closed() {
                break;
            }
        }
        taps.lock_ok().retain(|t| t.0 != tap);
        if tx.is_closed() {
            break;
        }
    }
}

/// An encoded picture as H.264 Annex B, with its parameter sets on keyframes.
fn annexb(p: &crate::media::VideoPacket) -> Vec<u8> {
    let mut nals: Vec<&[u8]> = Vec::new();
    if p.keyframe {
        nals.extend(p.config.parameter_sets.iter().map(|x| x.as_slice()));
    }
    nals.extend(h264::split_avcc(&p.data));
    h264::to_annexb(nals)
}

/// Encode the program small for guests to watch.
fn program_feed(hub: &Arc<GuestHub>, stop: &AtomicBool) -> Result<()> {
    let backend = super::encode::resolve_backend(VideoCodec::H264, "auto")?;
    let settings = super::encode::VideoSettings {
        codec: VideoCodec::H264,
        width: RETURN_SIZE.0,
        height: RETURN_SIZE.1,
        fps: RETURN_FPS,
        bitrate_kbps: 800,
        purpose: super::encode::Purpose::Stream,
        backend: backend.into(),
    };
    let (ptx, prx) = crossbeam_channel::unbounded();
    let mut enc = super::encode::create_video(&settings, Arc::new(move |p| {
        let _ = ptx.send(p);
    }))?;
    let (ftx, frx) = bounded::<VideoFrame>(2);
    let tap = hub.tap_ids.fetch_add(1, Ordering::Relaxed);
    let taps = {
        let inner = hub.inner.lock_ok();
        let Some(e) = inner.engine.as_ref() else { return Ok(()) };
        e.video_taps.lock_ok().listeners.push((tap, ftx));
        e.video_taps.clone()
    };
    let step = NS_PER_SEC / RETURN_FPS as Ns;
    let mut next: Option<Ns> = None;
    let mut t0 = None;
    let mut idle_since = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        let watching = hub.inner.lock_ok().conns.values().any(|c| c.video_out.is_some());
        if watching {
            idle_since = Instant::now();
        } else if idle_since.elapsed() > Duration::from_secs(5) {
            break;
        }
        let f = match frx.recv_timeout(Duration::from_millis(300)) {
            Ok(f) => f,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if next.is_some_and(|n| f.pts < n) || !watching {
            continue;
        }
        // Every other frame or so; catch up rather than burst after a gap.
        next = Some(match next {
            Some(n) if f.pts - n < step => n + step,
            _ => f.pts + step,
        });
        let start = *t0.get_or_insert(f.pts);
        let small = f.scaled(RETURN_SIZE.0, RETURN_SIZE.1);
        let key = hub.keyframe.swap(false, Ordering::Relaxed);
        enc.encode(&small, f.pts - start, key)?;
        while let Ok(p) = prx.try_recv() {
            let data = bytes::Bytes::from(annexb(&p));
            let inner = hub.inner.lock_ok();
            for c in inner.conns.values().filter(|c| c.connected) {
                if let Some(v) = &c.video_out {
                    let _ = v.try_send(data.clone());
                }
            }
        }
    }
    taps.lock_ok().listeners.retain(|l| l.0 != tap);
    Ok(())
}

// ---- the browser's media coming in ----------------------------------------------------

struct Handler {
    hub: Weak<GuestHub>,
    id: String,
    gen: u64,
    gathered: webrtc::runtime::Sender<()>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state == RTCIceGatheringState::Complete {
            let _ = self.gathered.try_send(());
        }
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        if let Some(h) = self.hub.upgrade() {
            h.connection_changed(&self.id, self.gen, state);
        }
    }

    async fn on_track(&self, track: Arc<dyn TrackRemote>) {
        let Some(hub) = self.hub.upgrade() else { return };
        let id = self.id.clone();
        match track.kind().await {
            RtpCodecKind::Video => {
                hub.rt().spawn(receive_video(hub.clone(), id, track));
            }
            _ => {
                hub.rt().spawn(receive_audio(hub.clone(), id, track));
            }
        }
    }
}

/// RTP timestamps on the host clock: anchored to the first packet's
/// arrival, unwrapped as they go round.
struct RtpClock {
    rate: i64,
    first: Option<(u32, Ns)>,
    last: u32,
    turns: i64,
    /// The earliest any packet came in this stretch, against its time
    /// (the network's best case), and when the stretch began.
    best: Option<Ns>,
    since: Ns,
}

impl RtpClock {
    fn new(rate: u32) -> Self {
        RtpClock { rate: rate as i64, first: None, last: 0, turns: 0, best: None, since: 0 }
    }

    fn host(&mut self, ts: u32) -> Ns {
        self.host_at(ts, clock::now())
    }

    /// `host`, for a packet that came in at `now`.
    fn host_at(&mut self, ts: u32, now: Ns) -> Ns {
        let (t0, at) = *self.first.get_or_insert((ts, now));
        if self.since == 0 {
            self.since = now;
        }
        if self.last > 0xC000_0000 && ts < 0x4000_0000 {
            self.turns += 1;
        } else if ts > 0xC000_0000 && self.last < 0x4000_0000 && self.turns > 0 {
            // A late packet from before the wrap.
            return at + ((((self.turns - 1) << 32) + ts as i64 - t0 as i64) * NS_PER_SEC / self.rate);
        }
        self.last = ts;
        let t = at + (((self.turns << 32) + ts as i64 - t0 as i64) * NS_PER_SEC / self.rate);
        // The guest's clock and ours drift apart a little (a tenth of a
        // millisecond a second is normal). Follow it gently: a packet
        // that's "early" moves the timeline at once (it can't be in the
        // future); and every 10 s it's moved later by half the best case,
        // so it doesn't creep behind and use up the jitter buffer.
        let late = now - t;
        if late < 0 {
            self.first = Some((t0, at + late));
            return t + late;
        }
        self.best = Some(self.best.map_or(late, |b| b.min(late)));
        if now - self.since > 10 * NS_PER_SEC {
            if let (Some(best), Some((t0, at))) = (self.best.take(), self.first) {
                if best > 2_000_000 {
                    self.first = Some((t0, at + best / 2));
                }
            }
            self.since = now;
        }
        t
    }
}

async fn receive_video(hub: Arc<GuestHub>, id: String, track: Arc<dyn TrackRemote>) {
    let ssrc = track.ssrcs().await.first().copied().unwrap_or(0);
    let mut depacketizer = H264Packet::default();
    depacketizer.is_avc = true;
    let mut builder = SampleBuilder::new(512, depacketizer, 90_000).with_max_time_delay(Duration::from_millis(500));
    let mut clock = RtpClock::new(90_000);
    let mut got_key = false;
    let mut skipped = false;
    let mut last_pli: Option<Instant> = None;
    while let Some(ev) = track.poll().await {
        let TrackRemoteEvent::OnRtpPacket(packet) = ev else { continue };
        // Ask for a keyframe at the start, and when a new decoder needs one.
        let want = hub.with_slot(&id, |s| s.want_key.swap(false, Ordering::Relaxed)).unwrap_or(false);
        if want {
            got_key = false;
        }
        if want || (!got_key && last_pli.is_none_or(|t| t.elapsed() > Duration::from_millis(800))) {
            last_pli = Some(Instant::now());
            let _ = track.write_rtcp(vec![Box::new(PictureLossIndication { sender_ssrc: 0, media_ssrc: ssrc })]).await;
        }
        builder.push(Instant::now(), packet);
        while let Some(sample) = builder.pop(Instant::now()) {
            let pts = clock.host(sample.packet_timestamp);
            let nals = h264::split_avcc(&sample.data);
            let key = nals.iter().any(|n| h264::h264_nal_type(n) == 5);
            // (With their camera off a browser goes on sending, in black:
            // their name is up instead. After that, a whole picture first.)
            if hub.without_camera(&id) {
                skipped = true;
                continue;
            }
            if skipped && !key {
                got_key = false;
                continue;
            }
            skipped = false;
            let ps: Vec<Vec<u8>> = nals.iter().filter(|n| matches!(h264::h264_nal_type(n), 7 | 8)).map(|n| n.to_vec()).collect();
            let data = h264::to_avcc(nals.iter().copied().filter(|n| h264::h264_nal_type(n) != h264::NAL_AUD));
            got_key |= key;
            if let Some((feeder, last_video)) = hub.feeder_of(&id) {
                let mut f = feeder.lock_ok();
                // (A no-op unless they changed or the decoder is new.)
                if ps.len() >= 2 {
                    f.video_config(VideoCodec::H264, ps.clone());
                }
                f.video(VideoCodec::H264, pts, pts, key, &data);
                *last_video.lock_ok() = Some(Instant::now());
            }
        }
    }
}

async fn receive_audio(hub: Arc<GuestHub>, id: String, track: Arc<dyn TrackRemote>) {
    let Ok(mut dec) = super::opus::Decoder::new() else { return };
    let mut clock = RtpClock::new(48_000);
    let mut mix = None;
    let mut last: Option<(u16, u32)> = None;
    while let Some(ev) = track.poll().await {
        let TrackRemoteEvent::OnRtpPacket(packet) = ev else { continue };
        let (seq, ts) = (packet.header.sequence_number, packet.header.timestamp);
        // A gap: let the decoder fill it in, each lost packet as long as
        // it was, played just before this one (so the sound stays smooth
        // and on time).
        let mut filled = Vec::new();
        if let Some((prev, prev_ts)) = last {
            let missing = seq.wrapping_sub(prev).wrapping_sub(1);
            if missing > 0 && missing < 5 {
                let each = super::opus::lost_packet_samples(ts.wrapping_sub(prev_ts), missing as u32);
                for _ in 0..missing {
                    filled.extend(dec.decode_lost(each));
                }
            } else if missing >= 0x8000 {
                continue; // old, already played
            }
        }
        last = Some((seq, ts));
        let pts = clock.host(ts);
        let pcm = dec.decode(Some(&packet.payload));
        if let Some((feeder, _)) = hub.feeder_of(&id) {
            let mut f = feeder.lock_ok();
            if !filled.is_empty() {
                f.pcm(pts - (filled.len() / 2) as i64 * NS_PER_SEC / 48_000, 48_000, 2, &filled, &mut mix);
            }
            if !pcm.is_empty() {
                f.pcm(pts, 48_000, 2, &pcm, &mut mix);
            }
        }
    }
}

// ---- the guest page's requests ------------------------------------------------------------

fn respond(conn: &mut TcpStream, status: &str, ctype: &str, body: &[u8]) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n",
        body.len()
    );
    conn.write_all(head.as_bytes())?;
    conn.write_all(body)
}

/// Answer a POST we won't take, then read off what they are still sending
/// (up to `left` bytes, for a few seconds at most) before the connection
/// closes. Closing with their body unread makes the system reset the
/// connection, and the reset can reach them before our answer does: they'd
/// see a network error instead of the reason.
fn refuse(conn: &mut TcpStream, left: usize, status: &str, msg: &[u8]) -> std::io::Result<()> {
    respond(conn, status, "text/plain", msg)?;
    let _ = conn.shutdown(std::net::Shutdown::Write);
    let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
    let mut left = left.min(4 * 1024 * 1024);
    let mut sink = [0u8; 16 * 1024];
    while left > 0 {
        match conn.read(&mut sink) {
            Ok(0) | Err(_) => break,
            Ok(n) => left = left.saturating_sub(n),
        }
    }
    Ok(())
}

/// What a page calls itself, as sent: letters and digits, not too many.
fn page_name(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric()).take(32).collect()
}

fn handle(mut conn: TcpStream, hub: &Arc<GuestHub>) -> std::io::Result<()> {
    conn.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut buf = Vec::with_capacity(8192);
    let mut chunk = [0u8; 8192];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() > 32 * 1024 {
            return respond(&mut conn, "431 Too Large", "text/plain", b"too large");
        }
        let n = conn.read(&mut chunk)?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.lines();
    let mut first = lines.next().unwrap_or("").split_whitespace();
    let method = first.next().unwrap_or("GET").to_string();
    let target = first.next().unwrap_or("/").to_string();
    let path = target.split('?').next().unwrap_or("/");
    let query: HashMap<&str, &str> = target.split_once('?').map(|(_, q)| q.split('&').filter_map(|kv| kv.split_once('=')).collect()).unwrap_or_default();
    let length: usize = lines.find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap_or(0))).unwrap_or(0);
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    if parts.first() != Some(&"g") || parts.len() < 2 || !parts[1].chars().all(|c| c.is_ascii_alphanumeric()) {
        return respond(&mut conn, "404 Not Found", "text/plain", b"not found");
    }
    let id = parts[1].to_string();
    // The number of the asking page's connection, and what the page calls itself.
    let number: Option<u64> = query.get("conn").and_then(|n| n.parse().ok());
    let page = page_name(query.get("page").copied().unwrap_or(""));
    match (method.as_str(), parts.get(2).copied()) {
        ("GET", None) => {
            let camera = hub.with_slot(&id, |s| s.camera).unwrap_or(false);
            respond(&mut conn, "200 OK", "text/html; charset=utf-8", if camera { PHONE_PAGE } else { PAGE }.as_bytes())
        }
        ("GET", Some("state")) => match hub.state_json(&id, query.get("seen").copied(), number.map(|n| (n, page.as_str()))) {
            Some(j) => respond(&mut conn, "200 OK", "application/json", j.as_bytes()),
            None => respond(&mut conn, "404 Not Found", "text/plain", b"this link isn't active"),
        },
        ("POST", Some("backup")) => {
            let unread = length.saturating_sub(buf.len() - head_end);
            if length > MAX_PIECE {
                return refuse(&mut conn, unread, "413 Too Large", b"too large");
            }
            if let Err((status, msg)) = hub.backup_wanted(&id, query.get("take").copied().unwrap_or(""), query.get("part").copied().unwrap_or("")) {
                return refuse(&mut conn, unread, status, msg.as_bytes());
            }
            conn.set_read_timeout(Some(Duration::from_secs(60)))?;
            let mut body = buf[head_end..].to_vec();
            body.reserve(length.saturating_sub(body.len()));
            let mut big = vec![0u8; 256 * 1024];
            while body.len() < length {
                let n = conn.read(&mut big)?;
                if n == 0 {
                    return Ok(()); // they went away mid-piece; it'll come again
                }
                body.extend_from_slice(&big[..n]);
            }
            body.truncate(length);
            let q = |k: &str| query.get(k).copied().unwrap_or("");
            let seq = q("seq").parse::<u64>().unwrap_or(u64::MAX);
            let at = q("at").parse::<f64>().ok();
            match hub.backup_piece(&id, q("take"), q("part"), seq, q("ext"), at, q("last") == "1", &body) {
                Ok(()) => respond(&mut conn, "204 No Content", "text/plain", b""),
                Err((status, msg)) => respond(&mut conn, status, "text/plain", msg.as_bytes()),
            }
        }
        ("GET", Some("info")) => match hub.info_json(&id) {
            Some(j) => respond(&mut conn, "200 OK", "application/json", j.as_bytes()),
            None => respond(&mut conn, "404 Not Found", "text/plain", b"this link isn't active"),
        },
        ("POST", Some(part @ ("offer" | "screen"))) => {
            // Their screen comes on a connection of its own.
            let id = if part == "screen" { screen_key(&id) } else { id };
            if length > 256 * 1024 {
                return respond(&mut conn, "413 Too Large", "text/plain", b"too large");
            }
            let mut body = buf[head_end..].to_vec();
            while body.len() < length {
                let n = conn.read(&mut chunk)?;
                if n == 0 {
                    break;
                }
                body.extend_from_slice(&chunk[..n]);
            }
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
            let sdp = v["sdp"].as_str().unwrap_or("").to_string();
            let who = Joiner { name: v["name"].as_str().unwrap_or("").to_string(), page: page_name(v["page"].as_str().unwrap_or("")), again: v["again"] == true, voice: v["voice"] == true };
            if sdp.is_empty() {
                return respond(&mut conn, "400 Bad Request", "application/json", br#"{"error":"no offer"}"#);
            }
            let h = hub.clone();
            let r = hub.rt().block_on(async move { tokio::time::timeout(Duration::from_secs(15), h.negotiate(id, sdp, who)).await });
            match r {
                Ok(Ok((answer, gen))) => respond(&mut conn, "200 OK", "application/json", serde_json::json!({ "sdp": answer, "conn": gen }).to_string().as_bytes()),
                Ok(Err(e)) => respond(&mut conn, "409 Conflict", "application/json", serde_json::json!({ "error": format!("{e:#}"), "why": e.downcast_ref::<Refused>().map(|r| r.word()) }).to_string().as_bytes()),
                Err(_) => respond(&mut conn, "504 Timeout", "application/json", br#"{"error":"the show took too long to answer"}"#),
            }
        }
        ("POST", Some("leave")) => {
            hub.leave(&id, number, &page);
            respond(&mut conn, "204 No Content", "text/plain", b"")
        }
        ("POST", Some("stats")) => {
            // About their camera's connection, or (?part=screen) their screen's.
            let key = if query.get("part") == Some(&"screen") { screen_key(&id) } else { id.clone() };
            let length = length.min(4096);
            let mut body = buf[head_end..].to_vec();
            while body.len() < length {
                let n = conn.read(&mut chunk)?;
                if n == 0 {
                    break;
                }
                body.extend_from_slice(&chunk[..n]);
            }
            body.truncate(length);
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
            // (Only from the page that's on: with the link alone, anyone could
            // put a name up in place of the guest's picture.)
            let own = hub.inner.lock_ok().conns.get(&key).is_some_and(|c| c.page.is_empty() || c.page == page);
            match own.then(|| hub.link_report(&key, &LinkReport::from_json(&v), v["voice"].as_bool())).flatten() {
                Some((q, note)) => respond(&mut conn, "200 OK", "application/json", serde_json::json!({ "quality": q.word(), "note": note }).to_string().as_bytes()),
                None => respond(&mut conn, "404 Not Found", "application/json", br#"{"quality":"unknown"}"#),
            }
        }
        ("POST", Some("screen-stop")) => {
            // (Only this page's own share, like leaving.)
            if !hub.is_anothers(&screen_key(&id), number, &page) {
                hub.hang_up(&screen_key(&id));
            }
            respond(&mut conn, "204 No Content", "text/plain", b"")
        }
        _ => respond(&mut conn, "404 Not Found", "text/plain", b"not found"),
    }
}

// ---- the guest as a video source ------------------------------------------------------------

struct GuestRunning {
    id: String,
    /// This source's own slot (a newer one for the same guest may have
    /// taken its place by the time this one closes).
    mine: Arc<Mutex<Option<Instant>>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for GuestRunning {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let h = hub();
        let mut inner = h.inner.lock_ok();
        if inner.slots.get(&self.id).is_some_and(|s| Arc::ptr_eq(&s.last_video, &self.mine)) {
            inner.slots.remove(&self.id);
        }
        drop(inner);
        h.wake();
    }
}

/// The picture while nobody's there (or of someone who's there by voice
/// only): `title` large, and a line under it.
fn slate(cfg: &SourceConfig, title: &str, line: &str) -> VideoFrame {
    use super::text::{draw_text, fonts, text_width};
    let (w, h) = (cfg.width.max(160), cfg.height.max(90));
    let mut img = image::RgbaImage::from_pixel(w, h, image::Rgba([18, 22, 30, 255]));
    let (bold, regular) = fonts(std::path::Path::new(""));
    let big = h as f32 * 0.09;
    let small = h as f32 * 0.05;
    // (A long name gets smaller letters rather than running off the sides.)
    let big = big.min(big * w as f32 * 0.9 / text_width(&bold, big, title).max(1.0));
    let tw = text_width(&bold, big, title);
    draw_text(&mut img, &bold, big, (w as f32 - tw) / 2.0, h as f32 * 0.47, title, [235, 238, 245]);
    let lw = text_width(&regular, small, line);
    draw_text(&mut img, &regular, small, (w as f32 - lw) / 2.0, h as f32 * 0.60, line, [140, 147, 160]);
    super::player::image_frame(&img, (w, h), clock::now())
}

/// Start a guest source ("guest:ID", "phone:ID" or "guest-screen:ID").
pub fn start_source(cfg: &SourceConfig, slot: Arc<SourceSlot>, audio: Arc<AudioHub>) -> Result<Box<dyn Running>> {
    let (id, camera, screen) = match (cfg.guest_screen_id(), cfg.link_id()) {
        (Some(of), _) => (screen_key(of), false, true),
        (None, Some((id, camera))) => (id.to_string(), camera, false),
        (None, None) => bail!("{}: the link id is missing", cfg.name),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let latency = if cfg.network_latency_ms == 0 { 250 } else { cfg.network_latency_ms };
    let feeder = Feeder::new(&cfg.name, slot.clone(), audio, (cfg.width, cfg.height), latency, stop.clone());
    let want_key = Arc::new(AtomicBool::new(true));
    let last_video = Arc::new(Mutex::new(None));
    let h = hub();
    let mine = last_video.clone();
    h.inner.lock_ok().slots.insert(id.clone(), Slot { source: cfg.name.clone(), camera, screen, feeder: Arc::new(Mutex::new(feeder)), want_key, last_video: last_video.clone() });
    h.wake();
    // The slate, until (and whenever) no pictures come.
    let (c2, s2, id2) = (cfg.clone(), stop.clone(), id.clone());
    let thread = std::thread::Builder::new().name(format!("guest {}", cfg.name)).spawn(move || {
        let mut shown: Option<((String, String), VideoFrame)> = None;
        let mut named: Option<Instant> = None;
        while !s2.load(Ordering::Relaxed) {
            let h = hub();
            h.give_up_on(&id2, KEEP_PLACE);
            // (Their camera's off: their name goes up at once, whatever pictures
            // are still on their way through.)
            let fresh = last_video.lock_ok().is_some_and(|t| t.elapsed() < Duration::from_secs(2)) && !h.without_camera(&id2);
            let mut next = None;
            if !fresh {
                let state = h.guests().into_iter().find(|g| g.id == id2);
                let mut title = c2.name.clone();
                let mut voice = false;
                let line = match state {
                    Some(g) if g.dropped && !screen && !camera && !g.guest_name.is_empty() => format!("{} is reconnecting…", g.guest_name),
                    Some(g) if g.dropped => "Reconnecting…".to_string(),
                    Some(g) if screen && (g.connected || g.connecting) => "Their screen is on its way…".to_string(),
                    _ if screen => {
                        // Who it belongs to, if they're on.
                        let owner = id2.strip_suffix(".screen").and_then(|o| h.guests().into_iter().find(|g| g.id == o && g.connected));
                        match owner {
                            Some(g) if !g.guest_name.is_empty() => format!("{} can share their screen from their page", g.guest_name),
                            Some(_) => "The guest can share their screen from their page".to_string(),
                            None => "Waiting for the guest to share their screen".to_string(),
                        }
                    }
                    Some(g) if g.connected && camera => "Connected: waiting for the picture".to_string(),
                    Some(g) if g.connected && (g.voice || named.is_some_and(|t| t.elapsed() < NAME_STAYS)) => {
                        voice = true;
                        if g.voice {
                            named = Some(Instant::now());
                        }
                        if !g.guest_name.is_empty() {
                            title = g.guest_name;
                        }
                        "Voice only".to_string()
                    }
                    Some(g) if g.connected => format!("{}: waiting for their camera", if g.guest_name.is_empty() { "Connected" } else { &g.guest_name }),
                    Some(g) if g.connecting => "Joining…".to_string(),
                    _ if camera => "Scan the QR code with a phone to connect it".to_string(),
                    _ => "Waiting for the guest to join".to_string(),
                };
                let now = (title, line);
                let new = shown.as_ref().is_none_or(|(l, _)| *l != now);
                if new {
                    let picture = slate(&c2, &now.0, &now.1);
                    shown = Some((now, picture));
                }
                let mut f = shown.as_ref().unwrap().1.clone();
                f.pts = clock::now();
                if voice {
                    // Someone who's on without a camera is on: this is their
                    // picture, at the rate a camera's would come.
                    if new {
                        slot.push(f);
                    } else {
                        slot.push_repeat(f);
                    }
                    let fps = c2.fps.max(1);
                    next = Some(super::grid_time(super::grid_index(clock::now() + 1, fps), fps));
                } else {
                    // (The slate alone leaves the source offline.)
                    slot.push_standin(f);
                }
            }
            match next {
                Some(t) => clock::sleep_until(t),
                None => std::thread::sleep(Duration::from_millis(400)),
            }
        }
    })?;
    Ok(Box::new(GuestRunning { id, mine, stop, thread: Some(thread) }))
}

/// The hub is the app's one hub: tests that use it (directly, or by
/// starting an engine, which attaches to it) take turns.
#[cfg(test)]
pub(crate) fn test_turn() -> std::sync::MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_logins_from_a_shared_secret() {
        // (Checked against Python's hmac: base64(HMAC-SHA1("north", "1700000000:abc123")).)
        assert_eq!(turn_login("north", 1_700_000_000, "abc123"), ("1700000000:abc123".to_string(), "goAllKpbNiqI7pAGyWTsAvjOk/Y=".to_string()));
        // Odd characters in who it's for don't end up in the username.
        assert_eq!(turn_login("north", 5, "a:b c").0, "5:abc");
        assert_eq!(turn_login("north", 5, "").0, "5");
    }

    #[test]
    fn a_turn_address_is_tidied_and_a_bad_one_never_reaches_guests() {
        let one = |s: &str| turn_urls(s).pop().unwrap().ok();
        assert_eq!(one("turn.example.com:3478").as_deref(), Some("turn:turn.example.com:3478"));
        assert_eq!(one(" turn.example.com ").as_deref(), Some("turn:turn.example.com"));
        assert_eq!(one("203.0.113.7:3478?transport=tcp").as_deref(), Some("turn:203.0.113.7:3478?transport=tcp"));
        assert_eq!(one("TURN:turn.example.com:3478?transport=TCP").as_deref(), Some("turn:turn.example.com:3478?transport=tcp"));
        for as_it_is in ["turn:turn.example.com:3478", "turns:turn.example.com:5349?transport=tcp", "stun:stun.example.com", "turn:[2001:db8::1]:3478"] {
            assert_eq!(one(as_it_is).as_deref(), Some(as_it_is));
        }
        for bad in ["https://turn.example.com", "turn://turn.example.com:3478", "turn example.com", "turn:", "turn.example.com:port", "turn.example.com:0", "turn:a.com?transport=quic", "stun:a.com?transport=udp", "me@turn.example.com", "turn:[2001:db8::1]3478"] {
            assert_eq!(one(bad), None, "{bad}");
        }
        // Several, with commas: the good one still goes.
        assert_eq!(turn_urls("a.com, https://b.com,, turns:c.com"), vec![Ok("turn:a.com".into()), Err("https://b.com".into()), Ok("turns:c.com".into())]);

        let mut g = GuestsConfig { turn_url: "turn.example.com:3478".into(), turn_username: "me".into(), turn_password: "secret".into(), ..Default::default() };
        assert_eq!(turn_problem(&g), None);
        g.turn_url = "https://turn.example.com".into();
        assert!(turn_problem(&g).unwrap().contains("https://turn.example.com"));
        g.turn_url = "turn.example.com".into();
        g.turn_username.clear();
        assert!(turn_problem(&g).is_some());
        g.turn_shared_secret = true;
        assert_eq!(turn_problem(&g), None, "Cutaway makes the username");
        g.turn_password.clear();
        assert!(turn_problem(&g).is_some());
        g.turn_url = "stun:stun.example.com".into();
        assert_eq!(turn_problem(&g), None, "no login needed");
        g.turn_url.clear();
        assert_eq!(turn_problem(&g), None);
    }
    use std::io::{Read, Write};

    fn turn() -> std::sync::MutexGuard<'static, ()> {
        super::test_turn()
    }

    fn get(port: u16, path: &str) -> String {
        let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(c, "GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let mut s = String::new();
        c.read_to_string(&mut s).unwrap();
        s
    }

    fn post(port: u16, path: &str, body: &[u8]) -> String {
        let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(c, "POST {path} HTTP/1.1\r\nHost: x\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\n\r\n", body.len()).unwrap();
        c.write_all(body).unwrap();
        let mut s = String::new();
        c.read_to_string(&mut s).unwrap();
        s
    }

    fn guests_on(port: u16, backup: bool) -> Config {
        let mut cfg = Config::default();
        cfg.guests = GuestsConfig { enabled: true, port, access: GuestAccess::Custom, public_url: format!("http://127.0.0.1:{port}"), return_video: false, backup, ..Default::default() };
        hub().apply(&cfg, Arc::new(|| {}));
        cfg
    }

    /// The guest page's listener sleeps in accept() and still lets go of
    /// its port at once when closed (a new one can open on it).
    #[test]
    fn the_guest_page_lets_go_of_its_port() {
        let port = crate::util::free_tcp_port();
        let s = hub().start_server(port, false).unwrap();
        assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());
        drop(s);
        let s = hub().start_server(port, false).expect("the port is free again");
        drop(s);
        assert!(std::net::TcpListener::bind(("127.0.0.1", port)).is_ok());
    }

    #[test]
    fn spots_by_their_hub_ids() {
        let s = |device: &str| SourceConfig { name: device.into(), device: device.into(), ..Default::default() };
        let ids = spot_ids(&[s("guest:abc"), s("phone:def"), s("guest-screen:abc"), s("FaceTime HD Camera")]);
        let mut ids: Vec<String> = ids.into_iter().collect();
        ids.sort();
        assert_eq!(ids, vec!["abc".to_string(), screen_key("abc"), "def".to_string()]);
    }

    #[test]
    fn ids_and_clocks() {
        let a = new_id();
        assert_eq!(a.len(), 12);
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric()));
        assert_ne!(a, new_id());
        let mut c = RtpClock::new(90_000);
        let now = 1_000 * NS_PER_SEC;
        let t0 = c.host_at(0xFFFF_0000, now);
        let t1 = c.host_at(0xFFFF_0000u32.wrapping_add(90_000), now + NS_PER_SEC + 5_000_000);
        assert_eq!(t1 - t0, NS_PER_SEC, "across the wrap");
        assert_eq!(c.host_at(0xFFFF_0000u32.wrapping_add(45_000), now + NS_PER_SEC + 6_000_000) - t0, NS_PER_SEC / 2, "a late packet");
    }

    /// A guest's clock a little slow or fast against ours: the timeline
    /// follows, rather than drifting into (or out of) the jitter buffer.
    #[test]
    fn follows_a_drifting_clock() {
        for ppm in [-200i64, 200] {
            let mut c = RtpClock::new(90_000);
            let start = 1_000 * NS_PER_SEC;
            let mut worst: Ns = 0;
            // An hour of 30 fps, each packet arriving 1 to 6 ms after it was made.
            for i in 0..(30 * 3600i64) {
                let real = i * NS_PER_SEC / 30;
                let ts = (i * 3000) as u32;
                let now = start + real + real * ppm / 1_000_000 + 1_000_000 + (i * 7919 % 5) * 1_000_000;
                let t = c.host_at(ts, now);
                worst = worst.max(now - t);
                assert!(t <= now, "never in the future");
            }
            assert!(worst < 40_000_000, "{ppm} ppm: up to {} ms behind after an hour", worst / 1_000_000);
        }
    }

    /// Somebody who has joined and is sending, until this is dropped.
    struct Sending {
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<Result<()>>>,
    }

    impl Drop for Sending {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            let _ = self.thread.take().map(|t| t.join());
        }
    }

    /// Join as a browser would (a WebRTC client standing in for one), with
    /// the guest's offer or ("screen") their screen share, and go on sending
    /// H.264 and, if asked, Opus. Returns Cutaway's answer once connected.
    /// (It keeps sending while the test looks: on a busy machine the pictures
    /// take their time, and once they stop the slate is soon back.)
    fn join_and_send(port: u16, id: &str, part: &str, sound: bool) -> (String, Sending) {
        let stop = Arc::new(AtomicBool::new(false));
        let (id, part, stop2) = (id.to_string(), part.to_string(), stop.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
            rt.block_on(join_until(port, &id, &part, sound, &stop2, tx))
        });
        let mut sending = Sending { stop, thread: Some(thread) };
        match rx.recv_timeout(Duration::from_secs(90)) {
            Ok(answer) => (answer, sending),
            Err(_) => {
                sending.stop.store(true, Ordering::Relaxed);
                panic!("never connected: {:?}", sending.thread.take().map(|t| t.join()));
            }
        }
    }

    async fn join_until(port: u16, id: &str, part: &str, sound: bool, stop: &AtomicBool, joined: std::sync::mpsc::Sender<String>) -> Result<()> {
        use crate::media::testsrc::TestPattern;
        let mut me = MediaEngine::default();
        let opus = RTCRtpCodec { mime_type: MIME_TYPE_OPUS.to_owned(), clock_rate: 48_000, channels: 2, sdp_fmtp_line: "minptime=10;useinbandfec=1".into(), rtcp_feedback: vec![] };
        let h264 = RTCRtpCodec { mime_type: MIME_TYPE_H264.to_owned(), clock_rate: 90_000, channels: 0, sdp_fmtp_line: "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f".into(), rtcp_feedback: vec![] };
        me.register_codec(RTCRtpCodecParameters { rtp_codec: opus.clone(), payload_type: 111 }, RtpCodecKind::Audio)?;
        me.register_codec(RTCRtpCodecParameters { rtp_codec: h264.clone(), payload_type: 102 }, RtpCodecKind::Video)?;
        let registry = register_default_interceptors(rtc::interceptor::Registry::new(), &mut me)?;
        struct Client {
            gathered: webrtc::runtime::Sender<()>,
            connected: webrtc::runtime::Sender<()>,
        }
        #[async_trait::async_trait]
        impl PeerConnectionEventHandler for Client {
            async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
                if state == RTCIceGatheringState::Complete {
                    let _ = self.gathered.try_send(());
                }
            }
            async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
                if state == RTCPeerConnectionState::Connected {
                    let _ = self.connected.try_send(());
                }
            }
        }
        let (gtx, mut grx) = webrtc::runtime::channel::<()>(1);
        let (ctx, mut crx) = webrtc::runtime::channel::<()>(1);
        let pc = PeerConnectionBuilder::new()
            .with_configuration(RTCConfigurationBuilder::new().build())
            .with_media_engine(me)
            .with_interceptor_registry(registry)
            .with_handler(Arc::new(Client { gathered: gtx, connected: ctx }))
            .with_runtime(webrtc::runtime::default_runtime().unwrap())
            .with_udp_addrs(vec!["0.0.0.0:0"])
            .build()
            .await?;
        let mk = |kind, codec: RTCRtpCodec| {
            Arc::new(
                TrackLocalStaticSample::new(
                    Instant::now(),
                    MediaStreamTrack::new("guest".into(), format!("guest-{kind:?}"), "guest".into(), kind, vec![RTCRtpEncodingParameters { rtp_coding_parameters: RTCRtpCodingParameters { ssrc: Some(rand_u32()), ..Default::default() }, codec, ..Default::default() }]),
                )
                .unwrap(),
            )
        };
        let vtrack = mk(RtpCodecKind::Video, h264);
        let vs = pc.add_track(vtrack.clone() as Arc<dyn TrackLocal>).await?;
        let audio = if sound {
            let atrack = mk(RtpCodecKind::Audio, opus);
            let asnd = pc.add_track(atrack.clone() as Arc<dyn TrackLocal>).await?;
            Some((atrack, asnd))
        } else {
            None
        };
        let offer = pc.create_offer(None).await?;
        pc.set_local_description(offer).await?;
        let _ = tokio::time::timeout(Duration::from_secs(20), grx.recv()).await;
        let sdp = pc.local_description().await.unwrap().sdp;
        // Join, as the page does.
        let body = serde_json::json!({ "sdp": sdp, "name": "Robo Guest" }).to_string();
        let path = format!("/g/{id}/{part}");
        let answer = tokio::task::spawn_blocking(move || {
            let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
            write!(c, "POST {path} HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
            let mut s = String::new();
            c.read_to_string(&mut s).unwrap();
            s
        })
        .await
        .unwrap();
        let json = answer.split("\r\n\r\n").nth(1).unwrap_or("");
        let v: serde_json::Value = serde_json::from_str(json).map_err(|e| anyhow!("{e}: {answer}"))?;
        let sdp = v["sdp"].as_str().ok_or_else(|| anyhow!("no answer: {answer}"))?.to_string();
        pc.set_remote_description(RTCSessionDescription::answer(sdp.clone())?).await?;
        tokio::time::timeout(Duration::from_secs(60), crx.recv()).await.map_err(|_| anyhow!("never connected"))?;
        let _ = joined.send(sdp);

        // Picture (and sound), with a whole picture every second, as a
        // browser sends when one was lost.
        let vpt = vs.get_parameters().await?.rtp_parameters.codecs[0].payload_type;
        let vssrc = *vtrack.ssrcs().await.first().unwrap();
        let mut asend = None;
        if let Some((atrack, asnd)) = &audio {
            asend = Some((asnd.get_parameters().await?.rtp_parameters.codecs[0].payload_type, *atrack.ssrcs().await.first().unwrap(), atrack.clone()));
        }
        let (ptx, prx) = crossbeam_channel::unbounded();
        let settings = super::super::encode::VideoSettings { codec: VideoCodec::H264, width: 320, height: 180, fps: 30, bitrate_kbps: 600, purpose: super::super::encode::Purpose::Stream, backend: "auto".into() };
        let mut enc = super::super::encode::create_video(&settings, Arc::new(move |p| {
            let _ = ptx.send(p);
        }))?;
        let mut tp = TestPattern::new("colors", 320, 180);
        let mut opus_enc = super::super::opus::Encoder::new(64_000)?;
        for i in (0..i64::MAX).take_while(|_| !stop.load(Ordering::Relaxed)) {
            let pts = i * NS_PER_SEC / 30;
            let img = tp.render(pts, 30);
            enc.encode(&VideoFrame::new_nv12(320, 180, pts, img.y, img.uv, i as u64), pts, i % 30 == 0)?;
            while let Ok(p) = prx.try_recv() {
                let sample = Sample { data: bytes::Bytes::from(annexb(&p)), duration: Duration::from_millis(33), ..Sample::new(Instant::now()) };
                vtrack.sample_writer(vssrc, vpt).write_sample(&sample).await?;
            }
            if let Some((apt, assrc, atrack)) = &asend {
                // 33 ms of a 440 Hz tone.
                let tone: Vec<f32> = (0..1600)
                    .flat_map(|k| {
                        let t = (i * 1600 + k) as f32 / 48_000.0;
                        let v = (t * 440.0 * std::f32::consts::TAU).sin() * 0.5;
                        [v, v]
                    })
                    .collect();
                for p in opus_enc.push(&tone) {
                    let sample = Sample { data: bytes::Bytes::from(p), duration: Duration::from_millis(20), ..Sample::new(Instant::now()) };
                    atrack.sample_writer(*assrc, *apt).write_sample(&sample).await?;
                }
            }
            tokio::time::sleep(Duration::from_millis(33)).await;
        }
        let _ = pc.close().await;
        Ok(())
    }

    /// Wait for the sender's pictures: 40 more once the test pattern is on
    /// screen, and the test pattern still. (The slate has hardly any levels.)
    fn pictures_arrive(slot: &SourceSlot, w: u32, h: u32) {
        let until = Instant::now() + Duration::from_secs(60);
        let mut first = None;
        loop {
            let levels = not_the_slate(slot, w, h);
            let from = *first.get_or_insert_with(|| slot.frames());
            if levels < 4 {
                first = None;
            } else if slot.frames() - from > 40 {
                return;
            }
            assert!(Instant::now() < until, "the pictures never came ({levels} levels, {} pictures)", slot.frames() - from);
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn not_the_slate(slot: &SourceSlot, w: u32, h: u32) -> usize {
        let last = slot.pick(clock::now() + NS_PER_SEC).unwrap();
        assert_eq!((last.width, last.height), (w, h));
        last.pixels.with_planes(|p| {
            let mut seen = std::collections::HashSet::new();
            for x in (0..w as usize).step_by(16) {
                seen.insert(p.y[(h as usize / 2) * p.y_stride + x] / 16);
            }
            seen.len()
        })
    }

    /// A guest sending picture and sound: the picture reaches the source,
    /// the voice the mixer.
    #[test]
    fn a_guest_joins_with_picture_and_sound() {
        let _turn = turn();
        let port = crate::util::free_tcp_port();
        let id = "e2etestguest";
        // The guest spot, as the engine would start it.
        let slot = SourceSlot::new(0, 0, 0);
        let audio = AudioHub::new();
        let (atx, arx) = bounded::<AudioBlock>(1000);
        audio.register("Guest E2E", atx);
        let src = SourceConfig { name: "Guest E2E".into(), device: format!("guest:{id}"), width: 320, height: 180, fps: 30, network_latency_ms: 100, ..Default::default() };
        let running = start_source(&src, slot.clone(), audio.clone()).unwrap();
        let mut cfg = guests_on(port, false);
        let h = hub();
        assert_eq!(h.link(id).as_deref(), Some(format!("http://127.0.0.1:{port}/g/{id}").as_str()));
        // The page and its settings.
        assert!(get(port, &format!("/g/{id}")).contains("Join the show"));
        let info = get(port, &format!("/g/{id}/info"));
        assert!(info.contains("\"slot\":\"Guest E2E\"") && info.contains("\"camera\":false"), "{info}");
        assert!(get(port, "/g/nosuchguest/info").starts_with("HTTP/1.1 404"));
        assert!(get(port, "/").starts_with("HTTP/1.1 404"), "only guest pages are served");

        let (answer, sending) = join_and_send(port, id, "offer", true);
        assert!(answer.contains("a=sendrecv"), "they hear the show");
        pictures_arrive(&slot, 320, 180);
        // The voice, in the mixer's input.
        let (mut blocks, mut loud) = (0, 0);
        while loud <= 50 {
            let b = arx.recv_timeout(Duration::from_secs(30)).unwrap_or_else(|_| panic!("the voice stopped: {blocks} audio blocks, {loud} with the tone"));
            blocks += 1;
            loud += usize::from((b.samples.iter().map(|v| v * v).sum::<f32>() / b.samples.len().max(1) as f32).sqrt() > 0.15);
            assert!(blocks < 10_000, "{blocks} audio blocks, {loud} with the tone");
        }
        println!("guest: {:?}; {blocks} audio blocks", h.guests().into_iter().find(|g| g.id == id));
        drop(sending);
        cfg.guests.enabled = false;
        h.apply(&cfg, Arc::new(|| {}));
        drop(running);
    }

    /// A phone camera: its own page, picture only, nothing sent back.
    #[test]
    fn a_phone_camera_sends_pictures() {
        let _turn = turn();
        let port = crate::util::free_tcp_port();
        let id = "e2etestphone";
        let slot = SourceSlot::new(0, 0, 0);
        let src = SourceConfig { name: "Phone E2E".into(), device: format!("phone:{id}"), width: 320, height: 180, fps: 30, network_latency_ms: 100, ..Default::default() };
        assert_eq!(src.link_id(), Some((id, true)));
        let running = start_source(&src, slot.clone(), AudioHub::new()).unwrap();
        let mut cfg = guests_on(port, true);
        let h = hub();
        let page = get(port, &format!("/g/{id}"));
        assert!(page.contains("Phone camera") && !page.contains("Join the show"), "the phone's page");
        let info = get(port, &format!("/g/{id}/info"));
        assert!(info.contains("\"camera\":true") && info.contains("\"backup\":false") && info.contains("\"returnVideo\":false"), "{info}");
        assert!(get(port, &format!("/g/{id}/state")).contains("\"backup\":false"), "phones don't record backups");

        let (answer, sending) = join_and_send(port, id, "offer", false);
        assert!(answer.contains("a=recvonly") && !answer.contains("a=sendrecv") && !answer.contains("m=audio"), "nothing goes back to a phone: {answer}");
        pictures_arrive(&slot, 320, 180);
        let g = h.guests().into_iter().find(|g| g.id == id).unwrap();
        assert!(g.camera);
        // Settings applied with its spot still there: still on.
        cfg.sources = vec![src.clone()];
        h.apply(&cfg, Arc::new(|| {}));
        assert!(h.guests().into_iter().find(|g| g.id == id).is_some_and(|g| g.connected));
        // Its spot removed: the phone is hung up on, not left connected.
        cfg.sources.clear();
        h.apply(&cfg, Arc::new(|| {}));
        assert!(h.guests().into_iter().find(|g| g.id == id).is_some_and(|g| !g.connected && !g.connecting));
        drop(sending);
        cfg.guests.enabled = false;
        h.apply(&cfg, Arc::new(|| {}));
        drop(running);
    }

    #[test]
    fn a_guest_shares_their_screen() {
        let _turn = turn();
        let port = crate::util::free_tcp_port();
        let id = "e2etestscreen";
        let (cam_slot, screen_slot) = (SourceSlot::new(0, 0, 0), SourceSlot::new(0, 0, 0));
        let cam = SourceConfig { name: "Guest E2E".into(), device: format!("guest:{id}"), width: 320, height: 180, fps: 30, network_latency_ms: 100, ..Default::default() };
        let scr = SourceConfig { name: "Guest E2E's screen".into(), device: format!("guest-screen:{id}"), width: 320, height: 180, fps: 30, network_latency_ms: 100, ..Default::default() };
        assert_eq!(scr.guest_screen_id(), Some(id));
        assert_eq!(scr.link_id(), None);
        let running_cam = start_source(&cam, cam_slot.clone(), AudioHub::new()).unwrap();
        let mut cfg = guests_on(port, false);
        let h = hub();
        assert!(get(port, &format!("/g/{id}/info")).contains("\"screen\":false"), "no screen source yet");
        let running_screen = start_source(&scr, screen_slot.clone(), AudioHub::new()).unwrap();
        assert!(get(port, &format!("/g/{id}/info")).contains("\"screen\":true"), "the page offers to share");

        let (answer, sending) = join_and_send(port, id, "screen", false);
        assert!(!answer.contains("a=sendrecv") && !answer.contains("m=audio"), "nothing goes back on the screen's connection: {answer}");
        pictures_arrive(&screen_slot, 320, 180);
        let g = h.guests().into_iter().find(|g| g.id == screen_key(id)).unwrap();
        assert!(g.screen && !g.camera);
        // Their browser says how the connection is doing; the window shows it.
        let r = post(port, &format!("/g/{id}/stats?part=screen"), br#"{"loss":12,"rtt":80,"camera":false,"limited":"none"}"#);
        assert!(r.contains(r#""quality":"poor""#), "{r}");
        let g = h.guests().into_iter().find(|g| g.id == screen_key(id)).unwrap();
        assert_eq!(g.link.map(|l| l.0), Some(LinkQuality::Poor));
        assert!(post(port, &format!("/g/{id}/stats"), br#"{"loss":0}"#).starts_with("HTTP/1.1 404"), "their camera isn't connected");
        assert!(h.guests().into_iter().find(|g| g.id == id).is_some_and(|g| !g.connected), "their camera spot is separate");
        // Stopping the share closes only that connection.
        post(port, &format!("/g/{id}/screen-stop"), b"");
        assert!(h.guests().into_iter().find(|g| g.id == screen_key(id)).is_some_and(|g| !g.connected && !g.connecting));
        drop(sending);
        cfg.guests.enabled = false;
        h.apply(&cfg, Arc::new(|| {}));
        drop(running_screen);
        drop(running_cam);
    }

    #[test]
    fn judges_a_connection() {
        let good = LinkReport { rtt_ms: Some(40.0), loss_pct: Some(0.2), kbps: Some(2400.0), fps: Some(30.0), bandwidth_limited: false, camera_on: true };
        assert_eq!(judge(&good).0, LinkQuality::Good);
        let r = LinkReport { loss_pct: Some(3.0), ..good.clone() };
        assert_eq!(judge(&r), (LinkQuality::Weak, "losing 3% of the picture".into()));
        let r = LinkReport { rtt_ms: Some(900.0), loss_pct: Some(3.0), ..good.clone() };
        assert_eq!(judge(&r), (LinkQuality::Poor, "slow to answer (900 ms round trip)".into()), "the worst reason wins");
        let r = LinkReport { fps: Some(5.0), ..good.clone() };
        assert_eq!(judge(&r).0, LinkQuality::Poor);
        assert_eq!(judge(&LinkReport { camera_on: false, ..r }).0, LinkQuality::Good, "a camera that's off sends few frames, and that's fine");
        let r = LinkReport { bandwidth_limited: true, kbps: Some(400.0), ..good.clone() };
        assert_eq!(judge(&r), (LinkQuality::Weak, "slow upload (0.4 Mbps)".into()));
        assert_eq!(judge(&LinkReport::default()).0, LinkQuality::Good, "nothing known yet");
        let v = serde_json::json!({ "rtt": 120.5, "loss": 250, "fps": -1, "limited": "bandwidth", "camera": false });
        let r = LinkReport::from_json(&v);
        assert_eq!((r.rtt_ms, r.loss_pct, r.fps, r.bandwidth_limited, r.camera_on), (Some(120.5), Some(100.0), None, true, false));
    }

    #[test]
    fn worse_shows_at_once_better_once_it_lasts() {
        let t0 = Instant::now();
        let s = |q: LinkQuality| (q, q.word().to_string());
        let a = LinkState::update(None, s(LinkQuality::Good), true, t0);
        let b = LinkState::update(Some(&a), s(LinkQuality::Poor), true, t0 + Duration::from_secs(2));
        assert_eq!(b.shown, LinkQuality::Poor, "bad news straight away");
        let c = LinkState::update(Some(&b), s(LinkQuality::Good), true, t0 + Duration::from_secs(4));
        assert_eq!(c.shown, LinkQuality::Poor, "one good report isn't enough");
        let d = LinkState::update(Some(&c), s(LinkQuality::Good), true, t0 + Duration::from_secs(8));
        assert_eq!(d.shown, LinkQuality::Poor);
        let e = LinkState::update(Some(&d), s(LinkQuality::Good), true, t0 + Duration::from_secs(10));
        assert_eq!(e.shown, LinkQuality::Good, "good for six seconds");
        let f = LinkState::update(Some(&e), s(LinkQuality::Weak), true, t0 + Duration::from_secs(11));
        let g = LinkState::update(Some(&f), s(LinkQuality::Good), true, t0 + Duration::from_secs(13));
        let h = LinkState::update(Some(&g), s(LinkQuality::Weak), true, t0 + Duration::from_secs(15));
        let i = LinkState::update(Some(&h), s(LinkQuality::Good), true, t0 + Duration::from_secs(19));
        assert_eq!(i.shown, LinkQuality::Weak, "a relapse starts the wait again");
        assert!(i.current(t0 + Duration::from_secs(19)).is_some());
        assert!(i.current(t0 + Duration::from_secs(40)).is_none(), "old news counts for nothing");
    }

    /// Nobody at the other end of a guest's connection (for tests of what
    /// their page is told).
    struct Quiet;
    #[async_trait::async_trait]
    impl PeerConnectionEventHandler for Quiet {}

    /// Put a joined guest (or phone, or shared screen) on a spot.
    fn joined(h: &GuestHub, rt: &tokio::runtime::Runtime, key: &str, name: &str) {
        let pc: Arc<dyn PeerConnection> = Arc::new(rt.block_on(PeerConnectionBuilder::new().with_handler(Arc::new(Quiet)).with_udp_addrs(vec!["127.0.0.1:0"]).build()).unwrap());
        let gen = h.gens.fetch_add(1, Ordering::Relaxed);
        h.inner.lock_ok().conns.insert(key.to_string(), Conn { gen, pc, guest_name: name.into(), connected: false, since: None, video_out: None, stop: Arc::new(AtomicBool::new(false)), link: None, note: None, page: String::new(), voice: false, lost: None, dead: false, told: false });
        h.connection_changed(key, gen, RTCPeerConnectionState::Connected);
    }

    /// What a page hears when it asks how things are (having `seen` a mark).
    fn page_state(port: u16, id: &str, seen: &str) -> serde_json::Value {
        let q = if seen.is_empty() { String::new() } else { format!("?seen={seen}") };
        serde_json::from_str(get(port, &format!("/g/{id}/state{q}")).split("\r\n\r\n").nth(1).unwrap()).unwrap()
    }

    /// The ON AIR light and written notes: each guest's page hears about
    /// its own picture and its own notes, and as soon as they change.
    #[test]
    fn a_guest_hears_when_theyre_on_air_and_reads_their_own_notes() {
        let _turn = turn();
        let port = crate::util::free_tcp_port();
        let src = |name: &str, device: &str| SourceConfig { name: name.into(), device: device.into(), width: 320, height: 180, fps: 30, ..Default::default() };
        let spots = [src("Guest M", "guest:airmaya"), src("Guest M's screen", "guest-screen:airmaya"), src("Guest S", "guest:airsal"), src("Phone A", "phone:airphone")];
        let running: Vec<_> = spots.iter().map(|s| start_source(s, SourceSlot::new(0, 0, 0), AudioHub::new()).unwrap()).collect();
        let mut cfg = guests_on(port, false);
        let h = hub();
        // What's in the program, as the engine would say.
        let program: Arc<Mutex<HashSet<String>>> = Default::default();
        let p2 = program.clone();
        h.attach_engine(EngineLink {
            mix_taps: Arc::new(Mutex::new(Vec::new())),
            video_taps: Arc::new(Mutex::new(VideoTaps::default())),
            inputs: Vec::new(),
            status: Arc::new(Mutex::new(Status::default())),
            waker: Arc::new(|| {}),
            on_air: Arc::new(move || p2.lock_ok().clone()),
        });
        let show = |ids: &[String]| *program.lock_ok() = ids.iter().cloned().collect();
        let on_air = |id: &str| page_state(port, id, "")["onAir"] == true;
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();

        // Their empty spot in the program isn't them.
        show(&["airmaya".into()]);
        assert!(!on_air("airmaya"), "nobody has joined");
        assert!(!h.send_note("airmaya", "Hello"), "nobody to read it");
        joined(&h, &rt, "airmaya", "Maya");
        joined(&h, &rt, "airsal", "Sal");
        joined(&h, &rt, "airphone", "");
        assert!(on_air("airmaya") && !on_air("airsal") && !on_air("airphone"));
        // The page that's waiting hears at once that they're off.
        let seen = page_state(port, "airmaya", "")["seen"].as_str().unwrap().to_string();
        let asked = Instant::now();
        let waiting = std::thread::spawn(move || page_state(port, "airmaya", &seen));
        std::thread::sleep(Duration::from_millis(400));
        assert!(!waiting.is_finished(), "nothing new yet");
        show(&["airphone".into()]);
        assert_eq!(waiting.join().unwrap()["onAir"], false);
        assert!(asked.elapsed() < STATE_WAIT / 2, "as it happened, not when the wait ran out");
        assert!(on_air("airphone"), "a phone camera has the light too");
        // Their screen in the program is them too, once they're sharing it.
        show(&[screen_key("airmaya")]);
        assert!(!on_air("airmaya"));
        joined(&h, &rt, &screen_key("airmaya"), "Maya");
        assert!(on_air("airmaya") && !on_air("airsal"));

        // A note reaches the guest it's for, and nobody else.
        assert!(page_state(port, "airmaya", "")["note"].is_null());
        assert!(h.send_note("airmaya", "  On in 2 minutes <b>&\n look up "));
        let first = page_state(port, "airmaya", "")["note"].clone();
        assert_eq!(first["text"], "On in 2 minutes <b>& look up", "one line, and otherwise as written");
        assert!(page_state(port, "airsal", "")["note"].is_null());
        assert!(page_state(port, "airphone", "")["note"].is_null());
        assert!(!get(port, "/g/airsal/info").contains("On in 2"));
        // The same words again are a new note.
        assert!(h.send_note("airmaya", "On in 2 minutes <b>& look up"));
        assert_ne!(page_state(port, "airmaya", "")["note"]["n"], first["n"]);
        // No longer than a guest can take in, and nothing from nothing.
        assert!(h.send_note("airsal", &"é".repeat(500)));
        assert_eq!(page_state(port, "airsal", "")["note"]["text"].as_str().unwrap().chars().count(), NOTE_MAX);
        assert!(!h.send_note("airsal", " \n "));
        assert!(!h.send_note("airphone", "Hello") && !h.send_note(&screen_key("airmaya"), "Hello"), "nobody's reading those");
        // Whoever opens the link next doesn't get the last person's notes.
        h.kick("airmaya");
        joined(&h, &rt, "airmaya", "Someone else");
        assert!(page_state(port, "airmaya", "")["note"].is_null());

        h.detach_engine();
        assert!(!on_air("airmaya"), "no show, not on air");
        cfg.guests.enabled = false;
        h.apply(&cfg, Arc::new(|| {}));
        drop(running);
    }

    /// A guest joins on their phone, then closes the page still open on
    /// their laptop: the phone, and the screen it shares, stay on.
    #[test]
    fn closing_an_old_page_leaves_the_newer_connection_on() {
        let _turn = turn();
        let port = crate::util::free_tcp_port();
        let src = |name: &str, device: &str| SourceConfig { name: name.into(), device: device.into(), width: 320, height: 180, fps: 30, ..Default::default() };
        let running: Vec<_> = [src("Guest L", "guest:leavel"), src("Guest L's screen", "guest-screen:leavel")].iter().map(|s| start_source(s, SourceSlot::new(0, 0, 0), AudioHub::new()).unwrap()).collect();
        let mut cfg = guests_on(port, false);
        let h = hub();
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let number = || h.inner.lock_ok().conns.get("leavel").map(|c| c.gen);
        let screen = || h.inner.lock_ok().conns.contains_key(&screen_key("leavel"));
        joined(&h, &rt, "leavel", "Laptop");
        let laptop = number().unwrap();
        joined(&h, &rt, "leavel", "Phone");
        joined(&h, &rt, &screen_key("leavel"), "Phone");
        let phone = number().unwrap();
        post(port, &format!("/g/leavel/leave?conn={laptop}"), b"");
        assert_eq!(number(), Some(phone), "the laptop's page only hangs up the laptop");
        assert!(screen());
        post(port, &format!("/g/leavel/leave?conn={phone}"), b"");
        assert!(number().is_none() && !screen(), "the phone's own page hangs up the phone");
        // A page that doesn't say which (one opened before an update): as before.
        joined(&h, &rt, "leavel", "Phone");
        post(port, "/g/leavel/leave", b"");
        assert_eq!(number(), None);
        // The desk's own ✕ always works.
        joined(&h, &rt, "leavel", "Phone");
        h.kick("leavel");
        assert_eq!(number(), None);
        cfg.guests.enabled = false;
        h.apply(&cfg, Arc::new(|| {}));
        drop(running);
    }

    /// From the sources on air to the guests seen in them.
    #[test]
    fn a_close_up_of_a_guest_puts_them_on_air() {
        let s = |uid: u64, name: &str, device: &str| SourceConfig { uid, name: name.into(), device: device.into(), ..Default::default() };
        let all = [s(1, "Guest 1", "guest:abc"), s(2, "Guest 1's screen", "guest-screen:abc"), s(3, "Tight", "vptz:guest 1"), s(4, "Tighter", "frame:Tight"), s(5, "Cam", "test"), s(6, "Phone", "phone:def")];
        let on = |uids: &[u64]| {
            let mut v: Vec<String> = spots_on_air(uids, &all).into_iter().collect();
            v.sort();
            v
        };
        assert!(on(&[]).is_empty() && on(&[5]).is_empty());
        assert_eq!(on(&[1]), vec!["abc"]);
        assert_eq!(on(&[3]), vec!["abc"]);
        assert_eq!(on(&[4, 5]), vec!["abc"]);
        assert_eq!(on(&[2, 6]), vec![screen_key("abc"), "def".to_string()]);
    }

    /// A note is put in the page as plain text, never as page code.
    #[test]
    fn the_guest_page_shows_notes_as_plain_text() {
        let note = PAGE.split("function showNote(").nth(1).unwrap().split("\n}\n").next().unwrap();
        assert!(note.contains("$('notetext').textContent = n.text;") && note.contains("$('lastnote').textContent = "));
        for bad in ["innerHTML", "outerHTML", "insertAdjacentHTML", "document.write"] {
            assert!(!note.contains(bad), "{bad}");
        }
        // Nothing else in the page touches the note, and the only innerHTML empties a list.
        assert_eq!(PAGE.matches("s.note").count(), 1);
        assert_eq!(PAGE.matches("innerHTML").count(), PAGE.matches("innerHTML = '';").count());
    }

    /// A guest whose connection just stops (their Wi-Fi drops, the laptop
    /// sleeps): WebRTC says "disconnected" first. That used to leave the
    /// hub locked for good, freezing the desk, every other guest and the
    /// recording controls. And a link that comes back isn't a second join.
    #[test]
    fn a_guest_dropping_out_leaves_the_hub_working() {
        let _turn = turn();
        let id = "droptester";
        let src = SourceConfig { name: "Guest D".into(), device: format!("guest:{id}"), width: 320, height: 180, fps: 30, ..Default::default() };
        let running = start_source(&src, SourceSlot::new(0, 0, 0), AudioHub::new()).unwrap();
        let h = hub();
        let status = Arc::new(Mutex::new(Status::default()));
        h.attach_engine(EngineLink { mix_taps: Arc::new(Mutex::new(Vec::new())), video_taps: Arc::new(Mutex::new(VideoTaps::default())), inputs: Vec::new(), status: status.clone(), waker: Arc::new(|| {}), on_air: Arc::new(HashSet::new) });
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let pc: Arc<dyn PeerConnection> = Arc::new(rt.block_on(PeerConnectionBuilder::new().with_handler(Arc::new(Quiet)).with_udp_addrs(vec!["127.0.0.1:0"]).build()).unwrap());
        let gen = h.gens.fetch_add(1, Ordering::Relaxed);
        let stop = Arc::new(AtomicBool::new(false));
        h.inner.lock_ok().conns.insert(id.to_string(), Conn { gen, pc, guest_name: "Dana".into(), connected: false, since: None, video_out: None, stop, link: None, note: None, page: String::new(), voice: false, lost: None, dead: false, told: false });

        // Each change on its own thread: one that never finishes is the freeze.
        let change = |state: RTCPeerConnectionState| {
            let (tx, rx) = bounded(1);
            let h = h.clone();
            std::thread::spawn(move || {
                h.connection_changed(id, gen, state);
                let _ = tx.send(h.guests().into_iter().find(|g| g.id == id).map(|g| g.connected));
            });
            rx.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| panic!("the guest hub locked up after {state:?}"))
        };
        let notes = |left: bool| status.lock_ok().guest_notes.iter().filter(|n| n.left == left).count();
        assert_eq!(change(RTCPeerConnectionState::Connected), Some(true));
        assert_eq!(change(RTCPeerConnectionState::Disconnected), Some(false), "their Wi-Fi dropped");
        assert_eq!(change(RTCPeerConnectionState::Connected), Some(true), "and came back");
        assert_eq!((notes(false), notes(true)), (1, 0), "joined once: {:?}", status.lock_ok().guest_notes);
        assert_eq!(change(RTCPeerConnectionState::Disconnected), Some(false));
        assert_eq!(change(RTCPeerConnectionState::Failed), Some(false), "gone for good");
        assert!(!h.inner.lock_ok().conns.contains_key(id));
        assert_eq!((notes(false), notes(true)), (1, 1), "and left once: {:?}", status.lock_ok().guest_notes);
        h.detach_engine();
        drop(running);
    }

    /// A page's offer to join, as a browser would make it.
    fn an_offer(rt: &tokio::runtime::Runtime) -> String {
        rt.block_on(async {
            let mut me = MediaEngine::default();
            let h264 = RTCRtpCodec { mime_type: MIME_TYPE_H264.to_owned(), clock_rate: 90_000, channels: 0, sdp_fmtp_line: "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f".into(), rtcp_feedback: vec![] };
            me.register_codec(RTCRtpCodecParameters { rtp_codec: h264.clone(), payload_type: 102 }, RtpCodecKind::Video).unwrap();
            let pc = PeerConnectionBuilder::new().with_media_engine(me).with_handler(Arc::new(Quiet)).with_udp_addrs(vec!["127.0.0.1:0"]).build().await.unwrap();
            let track = TrackLocalStaticSample::new(
                Instant::now(),
                MediaStreamTrack::new("guest".into(), "guest-video".into(), "guest".into(), RtpCodecKind::Video, vec![RTCRtpEncodingParameters { rtp_coding_parameters: RTCRtpCodingParameters { ssrc: Some(rand_u32()), ..Default::default() }, codec: h264, ..Default::default() }]),
            );
            pc.add_track(Arc::new(track.unwrap()) as Arc<dyn TrackLocal>).await.unwrap();
            let sdp = pc.create_offer(None).await.unwrap().sdp;
            let _ = pc.close().await;
            sdp
        })
    }

    /// A page called `page` asks to join (`again`: by itself, after its
    /// connection dropped): its connection's number, or why not.
    fn ask_to_join(port: u16, id: &str, offer: &str, page: &str, again: bool) -> std::result::Result<u64, String> {
        let body = serde_json::json!({ "sdp": offer, "name": "Maya", "page": page, "again": again }).to_string();
        let r = post(port, &format!("/g/{id}/offer"), body.as_bytes());
        let v: serde_json::Value = serde_json::from_str(r.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        v["conn"].as_u64().ok_or_else(|| v["why"].as_str().unwrap_or("").to_string())
    }

    /// How a page's own connection stands, as it's told.
    fn told_you(port: u16, id: &str, page: &str, conn: u64) -> String {
        let r = get(port, &format!("/g/{id}/state?page={page}&conn={conn}"));
        let v: serde_json::Value = serde_json::from_str(r.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        v["you"].as_str().unwrap().to_string()
    }

    /// Two devices on one link: the newer has it, and the older is told so
    /// and can't take it back by itself. They used to push each other off
    /// every few seconds, for ever. The same for one disconnected here.
    #[test]
    fn two_devices_on_one_link_dont_fight_over_it() {
        let _turn = turn();
        let port = crate::util::free_tcp_port();
        let src = |name: &str, device: &str| SourceConfig { name: name.into(), device: device.into(), width: 320, height: 180, fps: 30, ..Default::default() };
        let running: Vec<_> = [src("Phone F", "phone:fightp"), src("Guest F", "guest:fightg"), src("Guest F's screen", "guest-screen:fightg")].iter().map(|s| start_source(s, SourceSlot::new(0, 0, 0), AudioHub::new()).unwrap()).collect();
        let mut cfg = guests_on(port, false);
        let h = hub();
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let offer = an_offer(&rt);
        let number = |id: &str| h.inner.lock_ok().conns.get(id).map(|c| c.gen);
        for id in ["fightp", "fightg"] {
            let first = ask_to_join(port, id, &offer, "first", false).unwrap();
            assert_eq!(told_you(port, id, "first", first), "on");
            // Its own connection dropped: it gets back by itself.
            let first = ask_to_join(port, id, &offer, "first", true).unwrap();
            let second = ask_to_join(port, id, &offer, "second", false).unwrap();
            assert_eq!(told_you(port, id, "first", first), "taken");
            assert_eq!(ask_to_join(port, id, &offer, "first", true), Err("taken".into()));
            assert_eq!(number(id), Some(second), "the second is still on");
            assert_eq!(told_you(port, id, "second", second), "on");
            // Someone pressing the button on the first gets it back.
            let first = ask_to_join(port, id, &offer, "first", false).unwrap();
            assert_eq!((number(id), told_you(port, id, "second", second).as_str()), (Some(first), "taken"));
            // Disconnected from the desk: it stays off until it's pressed again.
            h.kick(id);
            assert_eq!(told_you(port, id, "first", first), "hungup");
            assert_eq!(ask_to_join(port, id, &offer, "first", true), Err("hungup".into()));
            assert_eq!(number(id), None);
            assert!(ask_to_join(port, id, &offer, "first", false).is_ok());
            assert!(ask_to_join(port, id, &offer, "first", true).is_ok());
            // Someone else on the link since doesn't let one that was
            // disconnected back in by itself.
            h.kick(id);
            let other = ask_to_join(port, id, &offer, "other", false).unwrap();
            post(port, &format!("/g/{id}/leave?page=other&conn={other}"), b"");
            assert_eq!(number(id), None);
            assert_eq!(ask_to_join(port, id, &offer, "first", true), Err("hungup".into()));
            // (The last few are remembered, not every one there ever was.)
            for n in 0..2 * HUNG_UP_KEPT {
                ask_to_join(port, id, &offer, &format!("n{n}"), false).unwrap();
                h.kick(id);
            }
            assert_eq!(h.inner.lock_ok().hung_up[id].len(), HUNG_UP_KEPT);
        }
        // An old page ends its own screen share, not the one they've started
        // on another device since.
        let screen = || h.inner.lock_ok().conns.contains_key(&screen_key("fightg"));
        joined(&h, &rt, &screen_key("fightg"), "Maya");
        let old = number(&screen_key("fightg")).unwrap();
        joined(&h, &rt, &screen_key("fightg"), "Maya");
        post(port, &format!("/g/fightg/screen-stop?page=first&conn={old}"), b"");
        assert!(screen(), "the newer share stays on");
        post(port, &format!("/g/fightg/screen-stop?page=first&conn={}", old + 1), b"");
        assert!(!screen());
        // A page from before pages had names ends whatever is shared.
        joined(&h, &rt, &screen_key("fightg"), "Maya");
        post(port, "/g/fightg/screen-stop", b"");
        assert!(!screen());
        cfg.guests.enabled = false;
        h.apply(&cfg, Arc::new(|| {}));
        drop(running);
    }

    /// Someone whose connection drops keeps their place while their page
    /// gets back: their name, their time on and the last note. The desk
    /// hears once that they dropped out and once that they're back.
    #[test]
    fn a_guest_whose_connection_drops_gets_back_to_their_place() {
        let _turn = turn();
        let port = crate::util::free_tcp_port();
        let id = "backagain";
        let src = SourceConfig { name: "Guest R".into(), device: format!("guest:{id}"), width: 320, height: 180, fps: 30, ..Default::default() };
        let running = start_source(&src, SourceSlot::new(0, 0, 0), AudioHub::new()).unwrap();
        let mut cfg = guests_on(port, false);
        let h = hub();
        let status = Arc::new(Mutex::new(Status::default()));
        h.attach_engine(EngineLink { mix_taps: Arc::new(Mutex::new(Vec::new())), video_taps: Arc::new(Mutex::new(VideoTaps::default())), inputs: Vec::new(), status: status.clone(), waker: Arc::new(|| {}), on_air: Arc::new(HashSet::new) });
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let offer = an_offer(&rt);
        let me = || h.guests().into_iter().find(|g| g.id == id).unwrap();
        let notes = || status.lock_ok().guest_notes.iter().map(|n| (n.text.clone(), n.left)).collect::<Vec<_>>();

        let first = ask_to_join(port, id, &offer, "maya", false).unwrap();
        h.connection_changed(id, first, RTCPeerConnectionState::Connected);
        assert!(me().connected && !me().dropped);
        let since = me().since;
        assert!(h.send_note(id, "Two minutes"));
        let note = page_state(port, id, "")["note"].clone();

        h.connection_changed(id, first, RTCPeerConnectionState::Disconnected);
        h.connection_changed(id, first, RTCPeerConnectionState::Failed);
        assert_eq!((me().connected, me().dropped, me().guest_name.as_str(), me().since), (false, true, "Maya", since), "their place is kept");
        assert_eq!(told_you(port, id, "maya", first), "gone", "so their page gets back at once");
        // A try that doesn't get through either changes nothing.
        let second = ask_to_join(port, id, &offer, "maya", true).unwrap();
        h.connection_changed(id, second, RTCPeerConnectionState::Failed);
        assert!(me().dropped);
        let third = ask_to_join(port, id, &offer, "maya", true).unwrap();
        assert_eq!(told_you(port, id, "maya", third), "on");
        h.connection_changed(id, third, RTCPeerConnectionState::Connected);
        assert_eq!((me().connected, me().dropped, me().since), (true, false, since));
        assert_eq!(page_state(port, id, "")["note"], note, "the same note, not a new one");
        assert_eq!(notes(), [("Maya joined as Guest R".to_string(), false), ("Getting Maya back: their connection dropped (Guest R)".into(), true), ("Maya is back (Guest R)".into(), false)]);

        // Not back for a good while: the spot is free again.
        h.connection_changed(id, third, RTCPeerConnectionState::Failed);
        h.give_up_on(id, KEEP_PLACE);
        assert!(me().dropped, "not yet");
        h.give_up_on(id, Duration::ZERO);
        assert!(!me().dropped && !me().connecting && me().guest_name.is_empty());
        assert_eq!(notes().last().unwrap(), &("Maya hasn't come back (Guest R)".to_string(), false));
        // (Their page still gets in if it gets through after all.)
        assert!(ask_to_join(port, id, &offer, "maya", true).is_ok());
        h.detach_engine();
        cfg.guests.enabled = false;
        h.apply(&cfg, Arc::new(|| {}));
        drop(running);
    }

    /// Someone on by voice only has a picture (their name) at a camera's
    /// rate, so nothing says their source has no signal, a scene set to cut
    /// away when it drops stays on them, and their own file is recorded.
    #[test]
    fn a_guest_without_a_camera_is_a_picture_of_their_name() {
        let _turn = turn();
        let port = crate::util::free_tcp_port();
        let id = "voiceonly";
        let slot = SourceSlot::new(0, 0, 0);
        let src = SourceConfig { name: "Guest V".into(), device: format!("guest:{id}"), width: 320, height: 180, fps: 30, ..Default::default() };
        let running = start_source(&src, slot.clone(), AudioHub::new()).unwrap();
        let mut cfg = guests_on(port, false);
        let h = hub();
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        joined(&h, &rt, id, "Maya");
        std::thread::sleep(Duration::from_millis(900));
        assert_eq!(slot.frames(), 0, "waiting for a camera isn't a picture");
        let (tx, rx) = crossbeam_channel::unbounded();
        slot.add_watcher(1, tx);
        // Their page says they've no camera.
        post(port, &format!("/g/{id}/stats"), br#"{"camera":false,"voice":true,"rtt":20}"#);
        let until = Instant::now() + Duration::from_secs(20);
        while slot.frames() < 20 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(slot.frames() >= 20 && !slot.stale(3.0), "{} pictures", slot.frames());
        slot.remove_watcher(1);
        let pictures: Vec<VideoFrame> = rx.try_iter().collect();
        assert!(pictures.windows(2).all(|w| w[1].pts > w[0].pts), "in order");
        let last = pictures.last().unwrap();
        assert_eq!((last.width, last.height), (320, 180));
        let bright = last.pixels.with_planes(|p| p.y.iter().filter(|y| **y > 180).count());
        assert!(bright > 50, "their name is on it ({bright})");
        let g = h.guests().into_iter().find(|g| g.id == id).unwrap();
        assert!(g.voice && g.connected);
        assert_eq!(g.link.map(|l| l.0), Some(LinkQuality::Good), "no picture isn't a poor connection");
        // A camera after all: back to its pictures.
        post(port, &format!("/g/{id}/stats"), br#"{"camera":true,"voice":false}"#);
        assert!(h.guests().into_iter().find(|g| g.id == id).is_some_and(|g| !g.voice));
        cfg.guests.enabled = false;
        h.apply(&cfg, Arc::new(|| {}));
        drop(running);
    }

    /// The link alone (forwarded, or used by someone who was disconnected)
    /// doesn't say how a guest is doing: only the guest's own page does. Anyone
    /// could put a name up in place of their picture, on air, with no trace.
    #[test]
    fn only_the_page_thats_on_says_how_a_guest_is_doing() {
        let _turn = turn();
        let port = crate::util::free_tcp_port();
        let src = |name: &str, device: &str| SourceConfig { name: name.into(), device: device.into(), width: 320, height: 180, fps: 30, ..Default::default() };
        let running: Vec<_> = [src("Guest N", "guest:nametest"), src("Guest N's screen", "guest-screen:nametest"), src("Phone N", "phone:nametestp")].iter().map(|s| start_source(s, SourceSlot::new(0, 0, 0), AudioHub::new()).unwrap()).collect();
        let mut cfg = guests_on(port, false);
        let h = hub();
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let offer = an_offer(&rt);
        let stats = |id: &str, q: &str, body: &str| post(port, &format!("/g/{id}/stats{q}"), body.as_bytes()).split_whitespace().nth(1).unwrap().to_string();
        let me = || h.guests().into_iter().find(|g| g.id == "nametest").unwrap();
        let conn = ask_to_join(port, "nametest", &offer, "maya", false).unwrap();
        h.connection_changed("nametest", conn, RTCPeerConnectionState::Connected);
        for q in ["", "?page=", "?page=other", &format!("?page=other&conn={conn}"), &format!("?conn={conn}")] {
            assert_eq!(stats("nametest", q, r#"{"voice":true,"camera":false}"#), "404", "{q}");
            assert_eq!(stats("nametest", q, r#"{"camera":true,"limited":"bandwidth"}"#), "404", "{q}");
            assert!(!me().voice && !h.without_camera("nametest") && me().link.is_none(), "{q}");
        }
        assert_eq!(stats("nametest", "?page=maya", r#"{"voice":true,"camera":false}"#), "200");
        assert!(me().voice && h.without_camera("nametest"));
        for q in ["", "?page=other"] {
            assert_eq!(stats("nametest", q, r#"{"voice":false,"camera":true}"#), "404", "nor puts it back up");
        }
        assert!(me().voice);
        // Their screen, and a phone, say it the same way.
        let part = post(port, "/g/nametest/screen", serde_json::json!({ "sdp": offer, "page": "maya" }).to_string().as_bytes());
        assert!(part.contains("200 OK"), "{part}");
        assert_eq!((stats("nametest", "?page=maya&part=screen", "{}").as_str(), stats("nametest", "?part=screen", "{}").as_str()), ("200", "404"));
        ask_to_join(port, "nametestp", &offer, "phone", false).unwrap();
        assert_eq!((stats("nametestp", "?page=phone", "{}").as_str(), stats("nametestp", "", "{}").as_str()), ("200", "404"));
        cfg.guests.enabled = false;
        h.apply(&cfg, Arc::new(|| {}));
        drop(running);
    }

    /// A drive fills up in the middle of a piece: the system writes some of
    /// it and then says there's no room. When there is, the same piece comes
    /// again, and the file is as it was sent. (The test runs itself again
    /// with a limit on how big a file may get, which acts the same.)
    #[test]
    #[cfg(unix)]
    fn a_full_drive_leaves_no_torn_piece_in_a_guests_recording() {
        const INSIDE: &str = "CUTAWAY_TEST_SMALL_FILES";
        if std::env::var_os(INSIDE).is_none() {
            let me = std::env::current_exe().unwrap();
            let run = "trap '' XFSZ; ulimit -S -f 16; exec \"$0\" --exact engine::guests::tests::a_full_drive_leaves_no_torn_piece_in_a_guests_recording --nocapture";
            let o = std::process::Command::new("sh").arg("-c").arg(run).arg(me).env(INSIDE, "1").output().unwrap();
            let said = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
            assert!(o.status.success() && said.contains("1 passed"), "{said}");
            return;
        }
        let _turn = turn();
        let port = crate::util::free_tcp_port();
        let id = "fulldrive1";
        let dir = std::env::temp_dir().join(format!("cutaway-guest-full-{}", std::process::id()));
        let take = dir.join("Take 1");
        std::fs::create_dir_all(&take).unwrap();
        let src = SourceConfig { name: "Guest T".into(), device: format!("guest:{id}"), width: 320, height: 180, fps: 30, ..Default::default() };
        let running = start_source(&src, SourceSlot::new(0, 0, 0), AudioHub::new()).unwrap();
        let mut cfg = guests_on(port, true);
        let h = hub();
        let status = Arc::new(Mutex::new(Status { rec: RecState::Recording { since: Instant::now(), folder: take.clone() }, ..Default::default() }));
        h.attach_engine(EngineLink { mix_taps: Arc::new(Mutex::new(Vec::new())), video_taps: Arc::new(Mutex::new(VideoTaps::default())), inputs: Vec::new(), status, waker: Arc::new(|| {}), on_air: Arc::new(HashSet::new) });
        let token = page_state(port, id, "")["take"].as_str().unwrap().to_string();
        let piece = |part: &str, seq: u64, body: &[u8]| post(port, &format!("/g/{id}/backup?take={token}&part={part}&seq={seq}&ext=mp4"), body).split_whitespace().nth(1).unwrap().to_string();
        let file = |n: &str| std::fs::read(take.join("Guests").join(n)).unwrap();
        let (small, big) = (vec![b'A'; 3000], vec![b'B'; 200_000]);
        assert_eq!(piece("one", 0, &small), "204");
        for _ in 0..3 {
            assert_eq!(piece("one", 1, &big), "500", "no room");
            assert!(file("Guest_T_backup.mp4") == small, "none of it stays");
        }
        // The very first piece of a part, too.
        assert_eq!(piece("two", 0, &big), "500");
        assert_eq!(file("Guest_T_backup_2.mp4").len(), 0);
        // There's room now.
        assert_eq!((piece("one", 1, b"CCC").as_str(), piece("two", 0, b"DDD").as_str()), ("204", "204"));
        assert!(file("Guest_T_backup.mp4") == [&small[..], b"CCC"].concat() && file("Guest_T_backup_2.mp4") == b"DDD");
        h.detach_engine();
        cfg.guests.enabled = false;
        h.apply(&cfg, Arc::new(|| {}));
        drop(running);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The main drive stops while guests send their own recordings: a part
    /// that was on it ends there, and its page goes on to the next one, which
    /// lands on the backup drive. (It used to send the same piece for ever.)
    #[test]
    fn a_guests_recording_moves_with_the_show() {
        let _turn = turn();
        let port = crate::util::free_tcp_port();
        let id = "movingguest1";
        let root = std::env::temp_dir().join(format!("cutaway-guest-moves-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (main, backup) = (root.join("main").join("Take 7"), root.join("backup").join("Take 7"));
        for d in [&main, &backup] {
            std::fs::create_dir_all(d).unwrap();
        }
        let src = SourceConfig { name: "Guest M".into(), device: format!("guest:{id}"), width: 320, height: 180, fps: 30, ..Default::default() };
        let running = start_source(&src, SourceSlot::new(0, 0, 0), AudioHub::new()).unwrap();
        let mut cfg = guests_on(port, true);
        let h = hub();
        let status = Arc::new(Mutex::new(Status::default()));
        h.attach_engine(EngineLink { mix_taps: Arc::new(Mutex::new(Vec::new())), video_taps: Arc::new(Mutex::new(VideoTaps::default())), inputs: Vec::new(), status: status.clone(), waker: Arc::new(|| {}), on_air: Arc::new(HashSet::new) });
        let recording_to = |folder: &std::path::Path| status.lock_ok().rec = RecState::Recording { since: Instant::now(), folder: folder.to_path_buf() };
        let token = || -> String { serde_json::from_str::<serde_json::Value>(get(port, &format!("/g/{id}/state")).split("\r\n\r\n").nth(1).unwrap()).unwrap()["take"].as_str().unwrap().to_string() };
        let piece = |take: &str, part: &str, seq: u64, body: &[u8]| post(port, &format!("/g/{id}/backup?take={take}&part={part}&seq={seq}&ext=webm"), body);
        let code = |r: String| r.split_whitespace().nth(1).unwrap().to_string();

        recording_to(&main);
        let before = token();
        for (seq, body) in [(0, b"AAA"), (1, b"BBB")] {
            assert_eq!(code(piece(&before, "one", seq, body)), "204");
        }
        assert_eq!(code(piece(&before, "two", 0, b"222")), "204");
        assert!(h.has_backups_in(&main) && !h.has_backups_in(&backup));
        // The drive goes. Until the recording has moved, a piece is sent
        // again (the drive may be back in a moment)...
        std::fs::remove_dir_all(&main).unwrap();
        std::fs::write(&main, "in the way").unwrap();
        assert_eq!(code(piece(&before, "one", 2, b"CCC")), "500");
        assert_eq!(code(piece(&before, "three", 0, b"333")), "500");
        // ...then the rest of what was going there is let go of, unread.
        recording_to(&backup);
        assert_eq!(code(piece(&before, "one", 2, b"CCC")), "410");
        assert_eq!(code(piece(&before, "one", 3, b"DDD")), "410");
        assert_eq!(status.lock_ok().log.iter().filter(|l| l.text.contains("Guest M's own recording")).count(), 1, "said once");
        // A part none of which had come starts in the new folder.
        assert_eq!(code(piece(&before, "three", 0, b"333")), "204");
        // And so does what the page records from now on.
        let after = token();
        assert_ne!(before, after);
        assert_eq!(code(piece(&after, "four", 0, b"444")), "204");
        assert_eq!(code(piece(&after, "four", 1, b"555")), "204");
        let read = |n: &str| std::fs::read(backup.join("Guests").join(n)).unwrap();
        assert_eq!((read("Guest_M_backup.webm"), read("Guest_M_backup_2.webm")), (b"333".to_vec(), b"444555".to_vec()));
        // The show has ended, with a part still to be let go of.
        status.lock_ok().rec = RecState::Idle;
        assert_eq!(code(piece(&before, "two", 1, b"XXX")), "410");
        // The backup drive goes too: there's nowhere further, so its pieces wait.
        std::fs::remove_dir_all(&backup).unwrap();
        std::fs::write(&backup, "in the way").unwrap();
        for (part, seq) in [("four", 2), ("five", 0)] {
            assert_eq!(code(piece(&after, part, seq, b"666")), "500");
        }
        // They record again, on another drive: what was meant for the old one
        // is let go of, also a part that hadn't started, so that the new
        // recording gets its own.
        let elsewhere = root.join("other").join("Take 8");
        std::fs::create_dir_all(&elsewhere).unwrap();
        recording_to(&elsewhere);
        for (part, seq) in [("four", 2), ("four", 3), ("five", 0)] {
            assert_eq!(code(piece(&after, part, seq, b"666")), "410", "{part} {seq}");
        }
        // (Also when its folder is there, and only the file can't be made.)
        #[cfg(unix)]
        {
            std::fs::remove_file(&backup).unwrap();
            std::fs::create_dir_all(backup.join("Guests")).unwrap();
            for n in 2..9 {
                std::os::unix::fs::symlink(root.join("nowhere").join("x"), backup.join("Guests").join(format!("Guest_M_backup_{n}.webm"))).unwrap();
            }
            assert_eq!(code(piece(&after, "seven", 0, b"888")), "410");
        }
        assert_eq!(status.lock_ok().log.iter().filter(|l| l.text.ends_with("stops where its drive did")).count(), 1, "said once");
        assert_eq!(code(piece(&token(), "six", 0, b"777")), "204");
        assert_eq!(std::fs::read(elsewhere.join("Guests").join("Guest_M_backup.webm")).unwrap(), b"777");

        h.detach_engine();
        cfg.guests.enabled = false;
        h.apply(&cfg, Arc::new(|| {}));
        drop(running);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A guest who turns their camera off is a picture of their name too
    /// (their browser goes on sending, in black), and their camera is back
    /// when they turn it on.
    #[test]
    fn a_guest_with_their_camera_off_is_their_name_until_its_back_on() {
        let _turn = turn();
        let port = crate::util::free_tcp_port();
        let id = "cameraoff";
        let slot = SourceSlot::new(0, 0, 0);
        let src = SourceConfig { name: "Guest O".into(), device: format!("guest:{id}"), width: 320, height: 180, fps: 30, ..Default::default() };
        let running = start_source(&src, slot.clone(), AudioHub::new()).unwrap();
        let mut cfg = guests_on(port, false);
        let h = hub();
        let (_, sending) = join_and_send(port, id, "offer", false);
        pictures_arrive(&slot, 320, 180);
        // Their name: 40 pictures of it one after the other, though the
        // camera's keep coming.
        let until = Instant::now() + Duration::from_secs(60);
        let mut first = None;
        loop {
            post(port, &format!("/g/{id}/stats"), br#"{"camera":false,"voice":true}"#);
            let from = *first.get_or_insert_with(|| slot.frames());
            if not_the_slate(&slot, 320, 180) >= 4 {
                first = None;
            } else if slot.frames() - from > 40 {
                break;
            }
            assert!(Instant::now() < until, "their name never came up");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(h.guests().into_iter().find(|g| g.id == id).is_some_and(|g| g.voice && g.connected));
        post(port, &format!("/g/{id}/stats"), br#"{"camera":true,"voice":false}"#);
        pictures_arrive(&slot, 320, 180);
        // (A page that's gone quiet with the camera off: what comes is shown.)
        post(port, &format!("/g/{id}/stats"), br#"{"camera":false,"voice":true}"#);
        assert!(h.without_camera(id));
        if let Some(l) = h.inner.lock_ok().conns.get_mut(id).unwrap().link.as_mut() {
            l.at -= LINK_STALE;
        }
        assert!(!h.without_camera(id));
        drop(sending);
        cfg.guests.enabled = false;
        h.apply(&cfg, Arc::new(|| {}));
        drop(running);
    }

    /// The pages' own code: nothing of a guest recorded or sent before they
    /// press Join, and no getting back for ever. (It needs Node; without it
    /// this says so and passes.)
    #[test]
    fn the_guest_pages_do_as_theyre_told() {
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/guest_page.js");
        match std::process::Command::new("node").arg(script).output() {
            Ok(o) => assert!(o.status.success(), "{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)),
            Err(e) => eprintln!("the guest pages weren't tested: no Node here ({e})"),
        }
    }

    /// Backup recordings: pieces arrive in order into the take's Guests
    /// folder, repeats are ignored, and it's only taken while it should be.
    #[test]
    fn guest_backups_land_in_the_take() {
        let _turn = turn();
        let port = crate::util::free_tcp_port();
        let id = "backuptester";
        let dir = std::env::temp_dir().join(format!("cutaway-backup-{}", std::process::id()));
        let take = dir.join("Take 1");
        std::fs::create_dir_all(&take).unwrap();
        let slot = SourceSlot::new(0, 0, 0);
        let src = SourceConfig { name: "Guest B".into(), device: format!("guest:{id}"), width: 320, height: 180, fps: 30, ..Default::default() };
        let running = start_source(&src, slot, AudioHub::new()).unwrap();
        let phone = SourceConfig { name: "Phone B".into(), device: "phone:backupphone1".into(), width: 320, height: 180, fps: 30, ..Default::default() };
        let phone_running = start_source(&phone, SourceSlot::new(0, 0, 0), AudioHub::new()).unwrap();
        let mut cfg = guests_on(port, true);
        let h = hub();
        let status = Arc::new(Mutex::new(Status::default()));
        h.attach_engine(EngineLink { mix_taps: Arc::new(Mutex::new(Vec::new())), video_taps: Arc::new(Mutex::new(VideoTaps::default())), inputs: Vec::new(), status: status.clone(), waker: Arc::new(|| {}), on_air: Arc::new(HashSet::new) });

        let state = |who: &str| -> serde_json::Value { serde_json::from_str(get(port, &format!("/g/{who}/state")).split("\r\n\r\n").nth(1).unwrap()).unwrap() };
        assert_eq!(state(id)["recording"], false, "not recording yet");
        assert!(post(port, &format!("/g/{id}/backup?take=nosuchtake&part=a1&seq=0&ext=webm"), b"x").starts_with("HTTP/1.1 404"));

        status.lock_ok().rec = RecState::Recording { since: Instant::now() - Duration::from_secs(3), folder: take.clone() };
        let s = state(id);
        assert_eq!(s["recording"], true);
        let token = s["take"].as_str().unwrap().to_string();
        assert!(s["elapsedMs"].as_u64().unwrap() >= 3000);
        assert_eq!(state(id)["take"], token.as_str(), "the same recording, the same token");
        assert_eq!(state("backupphone1")["recording"], false, "phones don't record backups");
        assert!(post(port, &format!("/g/backupphone1/backup?take={token}&part=p1&seq=0&ext=webm"), b"x").starts_with("HTTP/1.1 404"));

        let piece = |seq: u64, extra: &str, body: &[u8]| post(port, &format!("/g/{id}/backup?take={token}&part=partone&seq={seq}&ext=webm{extra}"), body);
        assert!(piece(1, "", b"BBB").starts_with("HTTP/1.1 409"), "the first piece comes first");
        assert!(piece(0, "&at=3250", b"AAA").starts_with("HTTP/1.1 204"));
        assert!(piece(0, "&at=3250", b"AAA").starts_with("HTTP/1.1 204"), "a repeat is fine");
        assert!(piece(2, "", b"CCC").starts_with("HTTP/1.1 409"), "no skipping");
        let g = h.guests().into_iter().find(|g| g.id == id).unwrap();
        let b = g.backup.clone().unwrap();
        assert!(b.recording && !b.done && b.bytes == 3, "{b:?}");
        assert!(piece(1, "", b"BBB").starts_with("HTTP/1.1 204"));
        // Half a piece is left behind by a drive that then went away for a
        // moment: it goes before the next one is added.
        let file = take.join("Guests").join("Guest_B_backup.webm");
        std::fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(b"CC").unwrap();
        // The show stops recording; the last pieces still come in.
        status.lock_ok().rec = RecState::Idle;
        assert_eq!(state(id)["recording"], false);
        assert!(piece(2, "&last=1", b"").starts_with("HTTP/1.1 204"));
        assert_eq!(std::fs::read(&file).unwrap(), b"AAABBB");
        let note = std::fs::read_to_string(file.with_extension("txt")).unwrap();
        assert!(note.contains("3.25 s after"), "{note}");
        let b = h.guests().into_iter().find(|g| g.id == id).unwrap().backup.unwrap();
        assert!(b.done && !b.recording && b.bytes == 6, "{b:?}");
        // A second part (they changed camera, or rejoined) is a second file.
        assert!(post(port, &format!("/g/{id}/backup?take={token}&part=parttwo&seq=0&ext=mp4"), b"MP4").starts_with("HTTP/1.1 204"));
        assert!(take.join("Guests").join("Guest_B_backup_2.mp4").exists());
        assert!(post(port, &format!("/g/{id}/backup?take={token}&part=bad!&seq=0&ext=exe"), b"x").starts_with("HTTP/1.1 400"));
        // Off: nothing's taken.
        cfg.guests.backup = false;
        h.apply(&cfg, Arc::new(|| {}));
        assert!(post(port, &format!("/g/{id}/backup?take={token}&part=partthree&seq=0&ext=webm"), b"x").starts_with("HTTP/1.1 403"));

        h.detach_engine();
        cfg.guests.enabled = false;
        h.apply(&cfg, Arc::new(|| {}));
        drop(running);
        drop(phone_running);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
