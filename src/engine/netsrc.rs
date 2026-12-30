//! Network inputs: SRT (listening or calling) and RTMP (Cutaway as the
//! server), e.g. a phone camera app, OBS on another computer, a hardware
//! encoder or a remote guest's encoder.

use crate::util::LockExt;
use super::feed::{AudioHub, Feeder};
use super::sources::{Running, SourceSlot};
use crate::config::SourceConfig;
use crate::media::tsdemux::{is_keyframe, parameter_sets, TsDemuxer, TsUnit};
use crate::media::{h264, VideoCodec};
use crate::net::rtmp_server::{self, Incoming};
use anyhow::{anyhow, bail, Context, Result};
use futures::StreamExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// What a network source's device setting means.
#[derive(Debug, Clone, PartialEq)]
pub enum NetSpec {
    /// "srt-in:9000": wait for an SRT caller on this port
    /// ("srt-in:9000?passphrase=…": only one that has the passphrase, and
    /// the stream encrypted).
    SrtListen { port: u16, passphrase: Option<String> },
    /// "srt://host:port?streamid=...": call an SRT listener.
    SrtCall { url: String },
    /// "rtmp-in:1935/key": accept an RTMP publisher.
    RtmpListen { port: u16, key: String },
}

pub fn parse_spec(device: &str) -> Option<NetSpec> {
    let d = device.trim();
    let lower = d.to_lowercase();
    if crate::util::strip_prefix_ci(d, "srt-in:").is_some() {
        let rest = &d[7..];
        let (port, query) = rest.split_once('?').unwrap_or((rest, ""));
        return port.trim().parse().ok().map(|port| NetSpec::SrtListen { port, passphrase: crate::net::srt::passphrase_in(query) });
    }
    if lower.starts_with("srt://") {
        let u = crate::net::srt::parse_url(d).ok();
        let host_empty = d[6..].starts_with(':') || u.as_ref().is_some_and(|u| u.host == "0.0.0.0");
        if host_empty || lower.contains("mode=listener") {
            let port = d[6..].split(['?', '/']).next()?.rsplit(':').next()?.parse().ok()?;
            let passphrase = d.split_once('?').and_then(|(_, q)| crate::net::srt::passphrase_in(q));
            return Some(NetSpec::SrtListen { port, passphrase });
        }
        return Some(NetSpec::SrtCall { url: d.to_string() });
    }
    if let Some(rest) = crate::util::strip_prefix_ci(d, "rtmp-in:") {
        let (port, key) = rest.split_once('/').unwrap_or((rest, ""));
        return port.trim().parse().ok().map(|port| NetSpec::RtmpListen { port, key: key.trim().to_string() });
    }
    None
}

/// The password this input should have but that isn't here (it couldn't be
/// read, or was left out of an imported file), by its name on the page.
/// Without it, the input stays closed: opening it would let anyone in.
pub fn missing_secret(spec: &NetSpec) -> Option<&'static str> {
    let gone = |p: &Option<String>| p.as_deref().is_some_and(crate::secrets::missing);
    match spec {
        NetSpec::SrtListen { passphrase, .. } => gone(passphrase).then_some("passphrase"),
        NetSpec::SrtCall { url } => gone(&url.split_once('?').and_then(|(_, q)| crate::net::srt::passphrase_in(q))).then_some("passphrase"),
        NetSpec::RtmpListen { key, .. } => crate::secrets::missing(key).then_some("stream key"),
    }
}

pub fn is_network(device: &str) -> bool {
    parse_spec(device).is_some()
}

/// This computer's address on the local network (for telling senders
/// where to send).
pub fn local_ip() -> Option<String> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?; // nothing is sent
    s.local_addr().ok().map(|a| a.ip().to_string()).filter(|ip| ip != "0.0.0.0")
}

/// Address to give the sender, for the UI.
pub fn sender_address(spec: &NetSpec) -> String {
    let ip = local_ip().unwrap_or_else(|| "<this computer>".into());
    match spec {
        _ if missing_secret(spec).is_some() => "(once that's typed in above)".into(),
        NetSpec::SrtListen { port, passphrase: None } => format!("srt://{ip}:{port}"),
        NetSpec::SrtListen { port, passphrase: Some(p) } => format!("srt://{ip}:{port}?passphrase={}", crate::net::google::encode(p)),
        NetSpec::SrtCall { url } => url.clone(),
        NetSpec::RtmpListen { port, key } => {
            if key.is_empty() {
                format!("rtmp://{ip}:{port}/live  (any stream key)")
            } else {
                format!("rtmp://{ip}:{port}/live  stream key: {key}")
            }
        }
    }
}

struct NetRunning {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for NetRunning {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Live state for the UI.
#[derive(Default, Clone, Debug)]
pub struct NetState {
    pub connected: bool,
    pub detail: String,
}

pub type NetStatus = Arc<Mutex<NetState>>;

/// Feed transport-stream units to the decoder.
fn feed_ts(feeder: &mut Feeder, units: Vec<TsUnit>, params: &mut Option<Vec<Vec<u8>>>) {
    for u in units {
        match u {
            TsUnit::Video { hevc, pts, dts, nals } => {
                let codec = if hevc { VideoCodec::Hevc } else { VideoCodec::H264 };
                let ps = parameter_sets(hevc, &nals);
                if !ps.is_empty() && params.as_ref() != Some(&ps) {
                    *params = Some(ps.clone());
                    feeder.video_config(codec, ps);
                }
                let key = is_keyframe(hevc, &nals);
                let avcc = h264::to_avcc(nals.iter().map(|n| n.as_slice()).filter(|n| {
                    if hevc {
                        let t = (n.first().copied().unwrap_or(0) >> 1) & 0x3f;
                        t != 35 // access unit delimiter
                    } else {
                        h264::h264_nal_type(n) != h264::NAL_AUD
                    }
                }));
                feeder.video(codec, pts, dts, key, &avcc);
            }
            TsUnit::Audio { pts, rate, channels, frame } => {
                feeder.audio_config(&crate::media::h264::aac_asc(rate, channels));
                feeder.audio(pts, &frame);
            }
        }
    }
}

/// Where to call. (Looked up here: the library can't read an IPv6 address
/// written as text, with or without its brackets, and given a name that has
/// both kinds it can take the wrong one. It takes one ready made.)
async fn address(u: &crate::net::srt::SrtUrl) -> Result<std::net::SocketAddr> {
    let found = tokio::net::lookup_host((u.host.as_str(), u.port)).await.with_context(|| format!("can't find {}", u.host))?;
    either(found).ok_or_else(|| anyhow!("can't find {}", u.host))
}

/// The one to use of a name's addresses: IPv4 if it has both kinds.
fn either(found: impl Iterator<Item = std::net::SocketAddr>) -> Option<std::net::SocketAddr> {
    found.min_by_key(|a| a.is_ipv6())
}

/// Call an SRT listener.
async fn call(builder: srt_tokio::SrtSocketBuilder, u: &crate::net::srt::SrtUrl) -> Result<srt_tokio::SrtSocket> {
    crate::net::srt::with_passphrase(builder, u.passphrase.as_deref())?.call(address(u).await?, u.stream_id.as_deref()).await.map_err(|e| {
        let why = e.to_string();
        if why.trim().is_empty() {
            crate::net::srt::wordless_failure(e.kind(), u)
        } else {
            anyhow!("{why}")
        }
    })
}

fn srt_loop(spec: NetSpec, latency_ms: u32, mut feeder: Feeder, stop: Arc<AtomicBool>, state: NetStatus) {
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            state.lock_ok().detail = format!("{e}");
            return;
        }
    };
    while !stop.load(Ordering::Relaxed) {
        let r: Result<()> = rt.block_on(async {
            let builder = srt_tokio::SrtSocket::builder().latency(Duration::from_millis(latency_ms.max(20) as u64));
            let connect = async {
                match &spec {
                    NetSpec::SrtListen { port, passphrase } => crate::net::srt::with_passphrase(builder, passphrase.as_deref())?.listen_on(*port).await.map_err(|e| anyhow!("can't listen on port {port}: {e}")),
                    NetSpec::SrtCall { url } => {
                        call(builder, &crate::net::srt::parse_url(url)?).await
                    }
                    _ => bail!("not SRT"),
                }
            };
            // Wait for a connection, checking for stop.
            tokio::pin!(connect);
            let mut socket = loop {
                tokio::select! {
                    s = &mut connect => break s?,
                    _ = tokio::time::sleep(Duration::from_millis(200)) => {
                        if stop.load(Ordering::Relaxed) { return Ok(()); }
                    }
                }
            };
            {
                let mut st = state.lock_ok();
                st.connected = true;
                st.detail = "receiving".into();
            }
            let mut demux = TsDemuxer::new();
            let mut params = None;
            loop {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                match tokio::time::timeout(Duration::from_millis(200), socket.next()).await {
                    Ok(Some(Ok((_, data)))) => {
                        feed_ts(&mut feeder, demux.push(&data), &mut params);
                        if let Some(e) = feeder.take_error() {
                            state.lock_ok().detail = format!("can't decode the stream: {e}");
                        }
                    }
                    Ok(Some(Err(e))) => bail!("{e}"),
                    Ok(None) => break,
                    Err(_) => {}
                }
            }
            let _ = tokio::time::timeout(Duration::from_millis(300), socket.close_and_finish()).await;
            Ok(())
        });
        feeder.reset();
        {
            let mut st = state.lock_ok();
            st.connected = false;
            st.detail = match &r {
                Ok(()) => "waiting for the sender".into(),
                Err(e) => format!("{e:#}"),
            };
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }
        std::thread::sleep(Duration::from_millis(if r.is_err() { 2000 } else { 300 }));
    }
}

fn rtmp_loop(port: u16, key: String, mut feeder: Feeder, stop: Arc<AtomicBool>, state: NetStatus) {
    while !stop.load(Ordering::Relaxed) {
        let st2 = state.clone();
        let r = rtmp_server::serve(port, &key, &stop, &mut |i| match i {
            Incoming::Started(k) => {
                feeder.reset();
                let mut st = st2.lock_ok();
                st.connected = true;
                st.detail = format!("receiving \"{k}\"");
            }
            Incoming::VideoConfig { codec, parameter_sets } => feeder.video_config(codec, parameter_sets),
            Incoming::Video { pts, dts, keyframe, data } => {
                let codec = feeder_codec(&feeder);
                feeder.video(codec, pts, dts, keyframe, &data);
                if let Some(e) = feeder.take_error() {
                    st2.lock_ok().detail = format!("can't decode the stream: {e}");
                }
            }
            Incoming::AudioConfig { asc } => feeder.audio_config(&asc),
            Incoming::Audio { pts, data } => feeder.audio(pts, &data),
            Incoming::Ended(why) => {
                feeder.reset();
                let mut st = st2.lock_ok();
                st.connected = false;
                st.detail = why.unwrap_or_else(|| "waiting for the sender".into());
            }
        });
        if let Err(e) = r {
            state.lock_ok().detail = format!("{e:#}");
            std::thread::sleep(Duration::from_secs(2));
        }
    }
}

/// The codec the feeder was configured with (RTMP sends it once).
fn feeder_codec(f: &Feeder) -> VideoCodec {
    f.codec().unwrap_or(VideoCodec::H264)
}

/// How far behind real time the feeder plays a stream out. SRT already
/// holds every packet for the Buffer (its latency) before handing it over,
/// so the feeder only adds a little to absorb decoding jitter; RTMP has no
/// buffer of its own, so the feeder holds the whole Buffer.
const SRT_JITTER_MS: u32 = 80;

fn feeder_latency_ms(spec: &NetSpec, buffer_ms: u32) -> u32 {
    match spec {
        NetSpec::RtmpListen { .. } => buffer_ms,
        NetSpec::SrtListen { .. } | NetSpec::SrtCall { .. } => SRT_JITTER_MS,
    }
}

pub fn start(cfg: &SourceConfig, slot: Arc<SourceSlot>, hub: Arc<AudioHub>, state: NetStatus) -> Result<(Box<dyn Running>, String)> {
    let spec = parse_spec(&cfg.device).ok_or_else(|| anyhow!("\"{}\" isn't a network input", cfg.device))?;
    let stop = Arc::new(AtomicBool::new(false));
    let desc = match &spec {
        NetSpec::SrtListen { port, passphrase } => format!("SRT input on port {port}{}", if passphrase.is_some() { " (encrypted)" } else { "" }),
        NetSpec::SrtCall { url } => format!("SRT from {}", url.split('?').next().unwrap_or(url)),
        NetSpec::RtmpListen { port, .. } => format!("RTMP input on port {port}"),
    };
    if let Some(what) = missing_secret(&spec) {
        *state.lock_ok() = NetState { connected: false, detail: format!("nobody can connect until its {what} is typed in again") };
        return Ok((Box::new(NetRunning { stop, thread: None }), desc));
    }
    let feeder = Feeder::new(&cfg.name, slot, hub, (cfg.width, cfg.height), feeder_latency_ms(&spec, cfg.network_latency_ms), stop.clone());
    *state.lock_ok() = NetState { connected: false, detail: "waiting for the sender".into() };
    let s2 = stop.clone();
    let latency = cfg.network_latency_ms;
    let thread = std::thread::Builder::new().name(format!("net {}", cfg.name)).spawn(move || match spec {
        NetSpec::RtmpListen { port, key } => rtmp_loop(port, key, feeder, s2, state),
        other => srt_loop(other, latency, feeder, s2, state),
    })?;
    Ok((Box::new(NetRunning { stop, thread: Some(thread) }), desc))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs() {
        assert_eq!(parse_spec("srt-in:9000"), Some(NetSpec::SrtListen { port: 9000, passphrase: None }));
        assert_eq!(parse_spec("srt://:9001"), Some(NetSpec::SrtListen { port: 9001, passphrase: None }));
        assert_eq!(parse_spec("srt://0.0.0.0:9002"), Some(NetSpec::SrtListen { port: 9002, passphrase: None }));
        assert_eq!(parse_spec("srt-in:9000?passphrase=Keep%20it%20secret"), Some(NetSpec::SrtListen { port: 9000, passphrase: Some("Keep it secret".into()) }));
        assert_eq!(parse_spec("SRT-IN:9000?passphrase=CaseMatters1"), Some(NetSpec::SrtListen { port: 9000, passphrase: Some("CaseMatters1".into()) }));
        assert_eq!(parse_spec("srt://10.0.0.4:9000?streamid=cam"), Some(NetSpec::SrtCall { url: "srt://10.0.0.4:9000?streamid=cam".into() }));
        assert_eq!(parse_spec("rtmp-in:1935/abc"), Some(NetSpec::RtmpListen { port: 1935, key: "abc".into() }));
        assert_eq!(parse_spec("rtmp-in:1936"), Some(NetSpec::RtmpListen { port: 1936, key: String::new() }));
        assert_eq!(parse_spec("FaceTime HD Camera"), None);
    }

    /// A source that calls out and gets no answer says why on its tile.
    #[test]
    fn a_call_nobody_answers_says_so() {
        let quiet = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = quiet.local_addr().unwrap().port();
        let u = crate::net::srt::parse_url(&format!("srt://127.0.0.1:{port}")).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let e = rt.block_on(call(srt_tokio::SrtSocket::builder(), &u)).err().expect("nobody answers");
        assert_eq!(e.to_string(), format!("no SRT listener answered at 127.0.0.1:{port}"));
    }

    /// The SRT library reads "[fe80::1]:9000" as no address at all, so an
    /// IPv6 one is handed over ready made.
    #[test]
    fn calls_ipv6_addresses() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let to = |url: &str| rt.block_on(address(&crate::net::srt::parse_url(url).unwrap()));
        let six = to("srt://[fe80::1]:9000?streamid=cam").unwrap();
        assert_eq!(six.to_string(), "[fe80::1]:9000");
        assert!(srt_tokio::options::CallerOptions::with(six, None, Default::default()).is_ok(), "the library takes it");
        assert_eq!(to("srt://10.0.0.4:9000").unwrap().to_string(), "10.0.0.4:9000");
        assert!(to("srt://localhost:9000").unwrap().ip().is_loopback(), "a name is looked up");
    }

    /// A name with both kinds of address, whichever comes first: the kind
    /// that works everywhere.
    #[test]
    fn a_name_with_both_kinds_of_address_uses_the_ipv4_one() {
        let (four, six) = ("10.0.0.4:9000".parse().unwrap(), "[fd00::4]:9000".parse().unwrap());
        assert_eq!(either([six, four].into_iter()), Some(four));
        assert_eq!(either([four, six].into_iter()), Some(four));
        assert_eq!(either([six].into_iter()), Some(six));
        assert_eq!(either([].into_iter()), None);
    }

    /// An input whose password isn't here starts at once, says what it needs,
    /// and opens nothing; no input's name has its passphrase in it (E6).
    #[test]
    fn an_input_missing_its_password_stays_closed_and_holds_nothing_up() {
        let port = crate::util::free_udp_port();
        for (device, what) in [(format!("srt-in:{port}?passphrase=@removed"), "passphrase"), (format!("srt://127.0.0.1:{port}?passphrase=@keychain:0123456789ab"), "passphrase"), (format!("rtmp-in:{port}/@removed"), "stream key")] {
            let cfg = SourceConfig { name: "In".into(), device: device.clone(), ..Default::default() };
            let state: NetStatus = Default::default();
            let (tx, rx) = std::sync::mpsc::channel();
            let s2 = state.clone();
            std::thread::spawn(move || tx.send(start(&cfg, SourceSlot::new(0, 0, 0), AudioHub::new(), s2)));
            let (_running, name) = rx.recv_timeout(Duration::from_secs(30)).expect("starting never waits for it").unwrap();
            assert!(!name.contains('@'), "{name}");
            assert_eq!(state.lock_ok().detail, format!("nobody can connect until its {what} is typed in again"));
            assert!(std::net::UdpSocket::bind(("0.0.0.0", port)).is_ok() && std::net::TcpListener::bind(("0.0.0.0", port)).is_ok(), "{device} is open");
        }
    }

    #[test]
    fn srt_buffer_is_not_applied_twice() {
        // SRT holds packets for the Buffer itself; the feeder adds only a
        // little. RTMP has no buffer of its own.
        let srt = parse_spec("srt-in:9000").unwrap();
        let call = parse_spec("srt://10.0.0.4:9000").unwrap();
        let rtmp = parse_spec("rtmp-in:1935/abc").unwrap();
        assert_eq!(feeder_latency_ms(&srt, 2000), SRT_JITTER_MS);
        assert_eq!(feeder_latency_ms(&call, 300), SRT_JITTER_MS);
        assert_eq!(feeder_latency_ms(&rtmp, 2000), 2000);
    }
}
