//! Scheduling a live stream on YouTube ahead of the show: the event's page
//! (title, description, thumbnail, start time, who can watch) exists before
//! you go live, so it can be shared, and it goes live by itself when
//! Cutaway's stream arrives.

use super::google::{agent, encode, read_json, reason, Auth, Unreachable};
use super::open_events::OpenEvent;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// What to put on YouTube.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub title: String,
    pub description: String,
    /// When it starts (UTC, RFC 3339).
    pub start: String,
    /// "private", "unlisted" or "public".
    pub privacy: String,
    pub thumbnail: Option<PathBuf>,
    /// The stream key Cutaway already sends to, to tie the event to (so the
    /// key doesn't change). None, or not found: a new key is made.
    pub stream_key: Option<String>,
    /// Change this event instead of making a new one.
    pub existing: Option<String>,
    /// Earlier events that may still be open. They share the stream key, so
    /// this show would be on their pages too: they're ended first.
    pub open: Vec<OpenEvent>,
}

/// The event on YouTube.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Scheduled {
    pub id: String,
    /// The watch page, to share.
    pub url: String,
    /// Where to send the stream: server and key (None when updating an
    /// event that already has its stream).
    pub ingest: Option<(String, String)>,
    /// Something that didn't work but didn't stop it (the thumbnail).
    pub note: Option<String>,
    /// It was to be changed, but it has finished: it wasn't.
    pub over: bool,
    /// It was to be changed, but this account has no such event.
    pub missing: bool,
    /// The earlier events known to be over now (see `Plan::open`).
    pub ended: Vec<String>,
    /// Its title and start (in this computer's time), as they are there now.
    /// (Filled in by whoever asked.)
    pub title: String,
    pub start: String,
}

/// YouTube couldn't be reached, or was too busy to answer: not a refusal,
/// so the same thing may work in a moment.
#[derive(Debug)]
struct NoAnswer(String);

impl std::fmt::Display for NoAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for NoAnswer {}

pub fn no_answer(e: &anyhow::Error) -> bool {
    e.is::<NoAnswer>() || e.is::<Unreachable>()
}

/// Where an event is in its life (YouTube's `lifeCycleStatus`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Made, and not started ("created", "ready").
    Waiting,
    /// On its way to being live ("liveStarting"; or the same for a test).
    Starting,
    OnAir,
    /// Finished or taken down.
    Over,
    /// YouTube doesn't know it: deleted, or it belongs to another channel
    /// than the one Cutaway is signed in to (where it may well be live).
    Missing,
}

fn stage(event: Option<&Value>) -> Stage {
    let Some(event) = event else { return Stage::Missing };
    match event["status"]["lifeCycleStatus"].as_str().unwrap_or("") {
        "complete" | "revoked" => Stage::Over,
        "live" | "testing" => Stage::OnAir,
        "liveStarting" | "testStarting" => Stage::Starting,
        _ => Stage::Waiting,
    }
}

pub fn watch_url(id: &str) -> String {
    format!("https://www.youtube.com/watch?v={id}")
}

/// One call to YouTube's API, with a fresh token (and once more if the
/// token had just expired).
fn call(auth: &mut Auth, method: &str, url: &str, body: Option<&Value>) -> Result<Value> {
    let http = agent(Duration::from_secs(30));
    for attempt in 0..2 {
        let token = auth.token()?;
        let bearer = format!("Bearer {token}");
        let resp = match (method, body) {
            ("POST", Some(b)) => http.post(url).header("Authorization", &bearer).header("Content-Type", "application/json; charset=UTF-8").send(b.to_string().as_bytes()),
            ("POST", None) => http.post(url).header("Authorization", &bearer).send_empty(),
            ("PUT", Some(b)) => http.put(url).header("Authorization", &bearer).header("Content-Type", "application/json; charset=UTF-8").send(b.to_string().as_bytes()),
            ("DELETE", _) => http.delete(url).header("Authorization", &bearer).call(),
            _ => http.get(url).header("Authorization", &bearer).call(),
        };
        let mut r = resp.map_err(|e| NoAnswer(format!("couldn't reach YouTube ({e})")))?;
        let code = r.status().as_u16();
        if code == 401 && attempt == 0 {
            auth.expired();
            continue;
        }
        if code == 204 {
            return Ok(Value::Null);
        }
        let v = read_json(&mut r).unwrap_or_default();
        if !(200..300).contains(&code) {
            let why = reason(&v);
            if v["error"]["errors"][0]["reason"].as_str() == Some("liveStreamingNotEnabled") || why.contains("not enabled for live streaming") {
                bail!("live streaming isn't turned on for this YouTube channel yet: turn it on at youtube.com/features (it can take a day the first time)");
            }
            if code == 403 && why.to_lowercase().contains("insufficient") {
                bail!("sign in again and allow Cutaway to manage your YouTube live streams");
            }
            if code >= 500 || code == 429 {
                return Err(NoAnswer(format!("YouTube couldn't do it just now ({code}): {why}")).into());
            }
            bail!("YouTube said no ({code}): {why}");
        }
        return Ok(v);
    }
    bail!("YouTube wouldn't take the sign-in; sign in again")
}

fn snippet(p: &Plan) -> Value {
    json!({
        "title": p.title.chars().take(100).collect::<String>(),
        "description": p.description.chars().take(5000).collect::<String>(),
        "scheduledStartTime": p.start,
    })
}

/// The event as YouTube has it now; None if it isn't there.
fn look_up(auth: &mut Auth, id: &str) -> Result<Option<Value>> {
    let api = auth.client.ep.youtube_api.clone();
    let v = call(auth, "GET", &format!("{api}/liveBroadcasts?part=id,status,contentDetails&id={}", encode(id)), None)?;
    Ok(v["items"].as_array().and_then(|l| l.first()).cloned())
}

/// Where the event is in its life now.
pub fn stage_of(auth: &mut Auth, id: &str) -> Result<Stage> {
    Ok(stage(look_up(auth, id)?.as_ref()))
}

/// The change that turns off "end about a minute after the stream stops
/// arriving": YouTube can't tell the internet dropping from the end of the
/// show, and a finished event can't be started again. Cutaway ends it itself
/// (`end_event`). Only that: some settings can't be sent at all once the
/// stream is arriving, and what's left out stays as it is. Except these: a
/// change has to name the monitor stream, leaving out the captions turns them
/// off, and a 360 event has to say it's one.
fn kept_open(details: &Value) -> Value {
    let mut out = json!({ "enableAutoStop": false });
    if !details["closedCaptionsType"].is_null() {
        out["closedCaptionsType"] = details["closedCaptionsType"].clone();
    }
    if details["projection"] == "360" {
        out["projection"] = "360".into();
    }
    let monitor = &details["monitorStream"];
    // (On, with no delay, is what an event has unless it's told otherwise.)
    out["monitorStream"] = json!({
        "enableMonitorStream": monitor["enableMonitorStream"].as_bool().unwrap_or(true),
        "broadcastStreamDelayMs": monitor["broadcastStreamDelayMs"].as_u64().unwrap_or(0),
    });
    out
}

/// Going live now, for an event already made: YouTube is told not to end it
/// at a dropped connection, if it's from an older version and hasn't started.
/// Where it was. An error means Cutaway won't be able to end it.
pub fn going_live(auth: &mut Auth, id: &str) -> Result<Stage> {
    let event = look_up(auth, id)?;
    let stage = stage(event.as_ref());
    if let (Some(e), true) = (&event, stage != Stage::Over) {
        if e["contentDetails"]["enableAutoStop"].as_bool() == Some(true) {
            let api = auth.client.ep.youtube_api.clone();
            let body = json!({ "id": id, "contentDetails": kept_open(&e["contentDetails"]) });
            // (Refused: YouTube ends it by itself, as it always did.)
            if let Err(e) = call(auth, "PUT", &format!("{api}/liveBroadcasts?part=contentDetails"), Some(&body)) {
                eprintln!("YouTube event {id}: YouTube still ends it by itself after a dropped connection ({e:#})");
            }
        }
    }
    Ok(stage)
}

/// End an event that's on air.
fn complete(auth: &mut Auth, id: &str) -> Result<()> {
    let api = auth.client.ep.youtube_api.clone();
    call(auth, "POST", &format!("{api}/liveBroadcasts/transition?broadcastStatus=complete&id={}&part=id,status", encode(id)), None).map(|_| ())
}

/// How to end one by hand.
pub const IN_STUDIO: &str = "End it in YouTube Studio";

/// Before another event takes this one's place: it's ended if it's still on
/// air. (Both use the same stream key, so the next show would be on this
/// one's page too.) An error says why it can't be left yet. True: there's no
/// such event on this account.
pub fn leave_behind(auth: &mut Auth, id: &str) -> Result<bool> {
    match stage_of(auth, id).map_err(|e| anyhow!("Cutaway can't tell whether this event has ended ({e:#}). If it's still open, your next show would appear on its page too, so try again in a moment"))? {
        Stage::Over => Ok(false),
        Stage::Missing => Ok(true),
        Stage::OnAir => {
            if let Err(e) = complete(auth, id) {
                // (It may have ended at that very moment.)
                if stage_of(auth, id).ok() != Some(Stage::Over) {
                    bail!("this event is still open on YouTube and Cutaway couldn't end it ({e:#}). Your next show would appear on its page too. {IN_STUDIO}, then try again");
                }
            }
            Ok(false)
        }
        Stage::Starting => bail!("YouTube is still starting this event. Try again in a minute"),
        Stage::Waiting => bail!("this event hasn't been live yet, and it would start along with your next show. Give it the new title and start time and press Update on YouTube, or take it off YouTube first"),
    }
}

/// End the earlier events a new one on `stream` would share its picture with
/// (and any the show had been stopped for already). The ones that are over.
fn end_open(auth: &mut Auth, open: &[OpenEvent], stream: &str) -> Result<Vec<String>> {
    let mut over = Vec::new();
    for o in open {
        let name = o.name();
        let event = look_up(auth, &o.id).with_context(|| format!("checking that {name} has ended"))?;
        match stage(event.as_ref()) {
            Stage::Over | Stage::Missing => over.push(o.id.clone()),
            Stage::OnAir if o.stopped || event.as_ref().is_some_and(|e| e["contentDetails"]["boundStreamId"] == stream) => {
                if let Err(e) = complete(auth, &o.id) {
                    if stage_of(auth, &o.id).ok() != Some(Stage::Over) {
                        bail!("{name} is still open on YouTube, and this show would appear on its page too. {IN_STUDIO}, then try again ({e:#})");
                    }
                }
                over.push(o.id.clone());
            }
            _ => {}
        }
    }
    Ok(over)
}

/// How patient `end_event` is.
#[derive(Clone)]
pub struct Patience {
    /// Before the first try: the last of the picture is still on its way.
    pub first: Duration,
    /// Between looks at an event that hasn't started (yet).
    pub look: Duration,
    /// How long an event may take to start after its stream arrived. (A
    /// stream stopped within seconds can still start it, and then nothing
    /// else would end it.)
    pub start: Duration,
    /// After YouTube couldn't be reached: each wait, the last one repeated.
    pub again: Vec<Duration>,
}

impl Default for Patience {
    fn default() -> Self {
        Patience { first: Duration::from_secs(5), look: Duration::from_secs(5), start: Duration::from_secs(60), again: [5, 10, 20, 30].map(Duration::from_secs).to_vec() }
    }
}

/// What became of an event after the stream stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// It's over.
    Over,
    /// It never started, so it's still there for next time.
    NotStarted,
    /// Live again before it was ended: it carries on.
    LeftOpen,
    /// This account has no such event.
    Missing,
}

/// What the rest of Cutaway is doing, for `end_event`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Meanwhile {
    Carry,
    /// Live again.
    LiveAgain,
    /// Cutaway is closing: one more try, and no more waiting for the internet.
    Closing,
}

/// The stream has stopped: end its event. Keeps trying while YouTube can't be
/// reached (`stuck` is told the first time why); an error is a refusal.
pub fn end_event(auth: &mut Auth, id: &str, patience: &Patience, now: &dyn Fn() -> Meanwhile, stuck: &mut dyn FnMut(&anyhow::Error)) -> Result<Ended> {
    // False: live again. (`cut`: Cutaway closing ends the wait.)
    let wait = |d: Duration, cut: bool| {
        let until = Instant::now() + d;
        while Instant::now() < until && now() != Meanwhile::LiveAgain && !(cut && now() == Meanwhile::Closing) {
            std::thread::sleep(Duration::from_millis(50).min(d));
        }
        now() != Meanwhile::LiveAgain
    };
    let (mut tries, mut refused, mut looked) = (0, 0, Duration::ZERO);
    let mut next = patience.first;
    let mut offline = false;
    loop {
        if !wait(next, offline) {
            return Ok(Ended::LeftOpen);
        }
        next = patience.look;
        offline = false;
        // (Closing as from before this try: a wait cut short gets its try.)
        let closing = now() == Meanwhile::Closing;
        let r = look_up(auth, id).and_then(|event| {
            let stage = stage(event.as_ref());
            if stage == Stage::OnAir {
                complete(auth, id)?;
                return Ok(Stage::Over);
            }
            Ok(stage)
        });
        match r {
            Ok(Stage::Over) => return Ok(Ended::Over),
            Ok(Stage::Missing) => return Ok(Ended::Missing),
            Ok(_) if looked >= patience.start => return Ok(Ended::NotStarted),
            Ok(_) => looked += patience.look,
            Err(e) if no_answer(&e) => {
                if closing {
                    return Err(e);
                }
                offline = true;
                if tries == 0 {
                    stuck(&e);
                }
                next = patience.again.get(tries).or(patience.again.last()).copied().unwrap_or(patience.look);
                tries += 1;
            }
            // (Once or twice can be YouTube changing it at that moment.)
            Err(e) => {
                refused += 1;
                if refused >= 3 || e.to_string().contains("sign in again") {
                    return Err(e);
                }
            }
        }
    }
}

/// Make (or change) the event, tie it to a stream, and set its thumbnail.
pub fn schedule(auth: &mut Auth, p: &Plan) -> Result<Scheduled> {
    if p.title.trim().is_empty() {
        bail!("give the stream a title first");
    }
    let api = auth.client.ep.youtube_api.clone();
    let status = json!({ "privacyStatus": p.privacy, "selfDeclaredMadeForKids": false });
    let mut ended = Vec::new();
    let (id, ingest) = match &p.existing {
        Some(id) => {
            let event = look_up(auth, id)?;
            let stage = stage(event.as_ref());
            if matches!(stage, Stage::Over | Stage::Missing) {
                return Ok(Scheduled { url: watch_url(id), id: id.clone(), ingest: None, note: None, over: stage == Stage::Over, missing: stage == Stage::Missing, ..Default::default() });
            }
            let mut body = json!({ "id": id, "snippet": snippet(p), "status": status });
            let mut parts = "snippet,status";
            // (Its other settings can only change before it starts.)
            if let (Some(e), Stage::Waiting) = (&event, stage) {
                body["contentDetails"] = kept_open(&e["contentDetails"]);
                parts = "snippet,status,contentDetails";
            }
            call(auth, "PUT", &format!("{api}/liveBroadcasts?part={parts}"), Some(&body))?;
            (id.clone(), None)
        }
        None => {
            let body = json!({
                "snippet": snippet(p),
                "status": status,
                // Live as soon as the stream arrives. Not finished when it
                // stops arriving (see `kept_open`).
                "contentDetails": { "enableAutoStart": true, "enableAutoStop": false, "enableDvr": true, "latencyPreference": "normal" },
            });
            let v = call(auth, "POST", &format!("{api}/liveBroadcasts?part=snippet,status,contentDetails"), Some(&body))?;
            let id = v["id"].as_str().ok_or_else(|| anyhow!("YouTube didn't say which event it made"))?.to_string();
            let tied = find_or_make_stream(auth, &api, p.stream_key.as_deref()).and_then(|stream| {
                ended = end_open(auth, &p.open, &stream.0)?;
                call(auth, "POST", &format!("{api}/liveBroadcasts/bind?id={id}&part=id,contentDetails&streamId={}", stream.0), None).context("tying the event to the stream")?;
                Ok(stream)
            });
            match tied {
                Ok(stream) => (id, Some(stream.1)),
                Err(e) => {
                    // Don't leave a half-made event on the channel (trying
                    // again would make another).
                    let _ = cancel(auth, &id);
                    return Err(e);
                }
            }
        }
    };
    let note = match &p.thumbnail {
        Some(path) => set_thumbnail(auth, &id, path).err().map(|e| format!("the thumbnail wasn't set: {e:#}")),
        None => None,
    };
    Ok(Scheduled { url: watch_url(&id), id, ingest, note, ended, ..Default::default() })
}

/// A stream's (server, key): the encrypted RTMPS address when YouTube
/// gives one (as Cutaway's own YouTube default is), so the key isn't sent
/// in the clear and networks that block port 1935 still work.
fn ingest_of(i: &Value) -> (String, String) {
    let server = ["rtmpsIngestionAddress", "ingestionAddress"].iter().find_map(|k| i[*k].as_str().filter(|a| !a.trim().is_empty())).unwrap_or(crate::config::Service::Youtube.default_server());
    (server.to_string(), i["streamName"].as_str().unwrap_or("").to_string())
}

/// The stream with this key (so Cutaway's key stays), or a new one.
/// Returns its id and (server, key).
fn find_or_make_stream(auth: &mut Auth, api: &str, key: Option<&str>) -> Result<(String, (String, String))> {
    let ingest = |s: &Value| ingest_of(&s["cdn"]["ingestionInfo"]);
    if let Some(key) = key.map(str::trim).filter(|k| !k.is_empty()) {
        let mut page = String::new();
        for _ in 0..10 {
            let v = call(auth, "GET", &format!("{api}/liveStreams?part=id,cdn&mine=true&maxResults=50{page}"), None)?;
            if let Some(s) = v["items"].as_array().into_iter().flatten().find(|s| s["cdn"]["ingestionInfo"]["streamName"].as_str() == Some(key)) {
                return Ok((s["id"].as_str().unwrap_or("").to_string(), ingest(s)));
            }
            match v["nextPageToken"].as_str() {
                Some(t) => page = format!("&pageToken={t}"),
                None => break,
            }
        }
    }
    let body = json!({
        "snippet": { "title": "Cutaway" },
        "cdn": { "ingestionType": "rtmp", "resolution": "variable", "frameRate": "variable" },
        "contentDetails": { "isReusable": true },
    });
    let s = call(auth, "POST", &format!("{api}/liveStreams?part=snippet,cdn,contentDetails"), Some(&body))?;
    let id = s["id"].as_str().ok_or_else(|| anyhow!("YouTube didn't make a stream key"))?.to_string();
    Ok((id, ingest(&s)))
}

/// A picture for the event's page (JPEG or PNG, under 2 MB).
fn set_thumbnail(auth: &mut Auth, id: &str, path: &Path) -> Result<()> {
    let data = std::fs::read(path).with_context(|| format!("can't read {}", path.display()))?;
    if data.len() > 2 * 1024 * 1024 {
        bail!("YouTube takes thumbnails up to 2 MB, and this one is {:.1} MB", data.len() as f64 / 1048576.0);
    }
    let mime = if data.starts_with(&[0x89, b'P', b'N', b'G']) { "image/png" } else { "image/jpeg" };
    let url = format!("{}?videoId={id}", auth.client.ep.youtube_thumbnails);
    for attempt in 0..2 {
        let token = auth.token()?;
        let mut r = agent(Duration::from_secs(120))
            .post(&url)
            .header("Authorization", &format!("Bearer {token}"))
            .header("Content-Type", mime)
            .send(&data[..])
            .map_err(|e| anyhow!("couldn't reach YouTube ({e})"))?;
        match r.status().as_u16() {
            401 if attempt == 0 => auth.expired(),
            200..=299 => return Ok(()),
            c => {
                let v = read_json(&mut r).unwrap_or_default();
                bail!("YouTube said no ({c}): {}", reason(&v));
            }
        }
    }
    bail!("YouTube wouldn't take the sign-in")
}

/// Take the event off YouTube.
pub fn cancel(auth: &mut Auth, id: &str) -> Result<()> {
    let api = auth.client.ep.youtube_api.clone();
    call(auth, "DELETE", &format!("{api}/liveBroadcasts?id={id}"), None).map(|_| ())
}

/// "2026-10-25 19:30" (this computer's time) as UTC for YouTube, if it's a
/// time.
pub fn to_utc(local: &str) -> Option<String> {
    let t = parse_local(local)?;
    Some(t.with_timezone(&chrono::Utc).format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

/// "2026-10-25 19:30" (or with seconds, or a T) in this computer's time.
pub fn parse_local(s: &str) -> Option<chrono::DateTime<chrono::Local>> {
    use chrono::TimeZone;
    let s = s.trim().replace('T', " ");
    let naive = ["%Y-%m-%d %H:%M", "%Y-%m-%d %H:%M:%S"].iter().find_map(|f| chrono::NaiveDateTime::parse_from_str(&s, f).ok())?;
    chrono::Local.from_local_datetime(&naive).earliest()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::net::google::{Client, Endpoints};
    use crate::util::LockExt;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    #[test]
    fn ingest_prefers_rtmps() {
        let i = json!({"ingestionAddress": "rtmp://a.rtmp.youtube.com/live2", "rtmpsIngestionAddress": "rtmps://a.rtmps.youtube.com/live2", "streamName": "k"});
        assert_eq!(ingest_of(&i), ("rtmps://a.rtmps.youtube.com/live2".to_string(), "k".to_string()));
        let i = json!({"ingestionAddress": "rtmp://a.rtmp.youtube.com/live2", "streamName": "k"});
        assert_eq!(ingest_of(&i).0, "rtmp://a.rtmp.youtube.com/live2");
        assert_eq!(ingest_of(&json!({})).0, "rtmps://a.rtmps.youtube.com:443/live2");
    }

    /// A stand-in for YouTube: (method, path and query, body) of each
    /// request, and answers by path.
    fn fake(streams: Value) -> (u16, Arc<Mutex<Vec<(String, String, String)>>>) {
        let (port, log, _) = fake_event(streams, &["ready"]);
        (port, log)
    }

    /// What each look at the event says in turn: a lifeCycleStatus (the last
    /// one stays), "gone", "busy" (YouTube's own trouble) or "no" (refused).
    pub type Life = Arc<Mutex<Vec<String>>>;

    fn event_json(life: &str) -> String {
        json!({"items": [{"id": "ev1", "status": {"lifeCycleStatus": life}, "contentDetails": {
            "enableAutoStart": true, "enableAutoStop": true, "enableDvr": true, "latencyPreference": "normal", "closedCaptionsType": "closedCaptionsEmbedded",
            "boundStreamId": "st-mine", "monitorStream": {"enableMonitorStream": false, "embedHtml": "<iframe>"}}}]})
        .to_string()
    }

    pub fn fake_event(streams: Value, life: &[&str]) -> (u16, Arc<Mutex<Vec<(String, String, String)>>>, Life) {
        let life: Life = Arc::new(Mutex::new(life.iter().map(|s| s.to_string()).collect()));
        let l3 = life.clone();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let log = Arc::new(Mutex::new(Vec::new()));
        let l2 = log.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut c) = conn else { continue };
                let mut data = Vec::new();
                let mut buf = [0u8; 65536];
                let head_end = loop {
                    let n = c.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        break None;
                    }
                    data.extend_from_slice(&buf[..n]);
                    if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                        break Some(i + 4);
                    }
                };
                let Some(head_end) = head_end else { continue };
                let head = String::from_utf8_lossy(&data[..head_end]).to_string();
                let len: usize = head.lines().find_map(|l| l.split_once(':').filter(|(a, _)| a.trim().eq_ignore_ascii_case("content-length")).map(|(_, v)| v.trim().parse().unwrap_or(0))).unwrap_or(0);
                while data.len() < head_end + len {
                    let n = c.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    data.extend_from_slice(&buf[..n]);
                }
                let body = String::from_utf8_lossy(&data[head_end..]).to_string();
                let mut first = head.lines().next().unwrap_or("").split_whitespace();
                let (method, target) = (first.next().unwrap_or("").to_string(), first.next().unwrap_or("").to_string());
                l2.lock_ok().push((method.clone(), target.clone(), if target.starts_with("/thumbs") { format!("{} bytes", body.len()) } else { body.clone() }));
                let path = target.split('?').next().unwrap_or("").to_string();
                let answer = match (method.as_str(), path.as_str()) {
                    ("POST", "/token") => r#"{"access_token":"a1","expires_in":3600}"#.to_string(),
                    ("POST", "/yt/liveBroadcasts") => r#"{"id":"ev1"}"#.to_string(),
                    ("PUT", "/yt/liveBroadcasts") => r#"{"id":"ev1"}"#.to_string(),
                    ("GET", "/yt/liveBroadcasts") => {
                        let mut l = l3.lock_ok();
                        let now = if l.len() > 1 { l.remove(0) } else { l[0].clone() };
                        match now.as_str() {
                            "gone" => r#"{"items":[]}"#.to_string(),
                            "busy" | "no" => format!(r#"{{"error":{{"message":"{now}"}}}}"#),
                            life => event_json(life),
                        }
                    }
                    ("POST", "/yt/liveBroadcasts/transition") => {
                        *l3.lock_ok() = vec!["complete".into()];
                        "{}".to_string()
                    }
                    ("GET", "/yt/liveStreams") => streams.to_string(),
                    ("POST", "/yt/liveStreams") => r#"{"id":"st-new","cdn":{"ingestionInfo":{"ingestionAddress":"rtmp://a.rtmp.youtube.com/live2","rtmpsIngestionAddress":"rtmps://a.rtmps.youtube.com/live2","streamName":"new-key"}}}"#.to_string(),
                    ("POST", "/yt/liveBroadcasts/bind") => r#"{"id":"ev1"}"#.to_string(),
                    ("POST", "/thumbs") => "{}".to_string(),
                    _ => r#"{"error":{"message":"not here"}}"#.to_string(),
                };
                let said = |what: &str| answer.contains(&format!(r#""message":"{what}""#));
                let status = if said("not here") { "404 Not Found" } else if said("busy") { "503 Service Unavailable" } else if said("no") { "403 Forbidden" } else { "200 OK" };
                let _ = write!(c, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}", answer.len());
            }
        });
        (port, log, life)
    }

    fn auth(port: u16) -> Auth {
        let base = format!("http://127.0.0.1:{port}");
        let ep = Endpoints {
            token: format!("{base}/token"),
            youtube_api: format!("{base}/yt"),
            youtube_thumbnails: format!("{base}/thumbs"),
            ..Default::default()
        };
        Auth::new(Client { id: "c".into(), secret: "s".into(), ep }, "r1".into())
    }

    fn plan() -> Plan {
        Plan {
            title: "Friday show".into(),
            description: "With guests".into(),
            start: "2026-10-30T18:30:00Z".into(),
            privacy: "unlisted".into(),
            thumbnail: None,
            stream_key: Some("my-key".into()),
            existing: None,
            open: Vec::new(),
        }
    }

    #[test]
    fn schedules_on_the_key_already_in_use() {
        let (port, log) = fake(json!({"items":[{"id":"st-other","cdn":{"ingestionInfo":{"streamName":"other"}}},{"id":"st-mine","cdn":{"ingestionInfo":{"ingestionAddress":"rtmp://a.rtmp.youtube.com/live2","streamName":"my-key"}}}]}));
        let thumb = std::env::temp_dir().join(format!("cutaway-thumb-{}.png", std::process::id()));
        image::RgbaImage::from_pixel(16, 9, image::Rgba([200, 30, 30, 255])).save(&thumb).unwrap();
        let s = schedule(&mut auth(port), &Plan { thumbnail: Some(thumb.clone()), ..plan() }).unwrap();
        let _ = std::fs::remove_file(&thumb);
        assert_eq!(s.id, "ev1");
        assert_eq!(s.url, "https://www.youtube.com/watch?v=ev1");
        assert_eq!(s.ingest, Some(("rtmp://a.rtmp.youtube.com/live2".into(), "my-key".into())), "the key stays the same");
        assert_eq!(s.note, None);
        let log = log.lock_ok().clone();
        let made: Value = serde_json::from_str(&log.iter().find(|r| r.0 == "POST" && r.1.starts_with("/yt/liveBroadcasts?")).unwrap().2).unwrap();
        assert_eq!(made["snippet"]["title"], "Friday show");
        assert_eq!(made["snippet"]["scheduledStartTime"], "2026-10-30T18:30:00Z");
        assert_eq!(made["status"]["privacyStatus"], "unlisted");
        assert_eq!(made["contentDetails"]["enableAutoStart"], true);
        assert_eq!(made["contentDetails"]["enableAutoStop"], false, "a dropped connection doesn't end it");
        assert!(log.iter().any(|r| r.1.contains("/yt/liveBroadcasts/bind?id=ev1") && r.1.contains("streamId=st-mine")), "{log:?}");
        assert!(!log.iter().any(|r| r.0 == "POST" && r.1.starts_with("/yt/liveStreams")), "no new key");
        assert!(log.iter().any(|r| r.1 == "/thumbs?videoId=ev1"), "{log:?}");
    }

    #[test]
    fn makes_a_key_when_needed_and_changes_an_event() {
        let (port, log) = fake(json!({"items":[]}));
        let s = schedule(&mut auth(port), &plan()).unwrap();
        // The encrypted address, not plain RTMP.
        assert_eq!(s.ingest, Some(("rtmps://a.rtmps.youtube.com/live2".into(), "new-key".into())));
        assert!(log.lock_ok().iter().any(|r| r.1.contains("streamId=st-new")));
        // Changing it later: the same event, no new stream.
        log.lock_ok().clear();
        let s = schedule(&mut auth(port), &Plan { title: "Friday show (moved)".into(), existing: Some("ev1".into()), ..plan() }).unwrap();
        assert_eq!((s.id.as_str(), s.ingest), ("ev1", None));
        let log = log.lock_ok().clone();
        assert!(log.iter().any(|r| r.0 == "PUT" && r.2.contains("(moved)") && r.2.contains("\"id\":\"ev1\"")), "{log:?}");
        assert!(!log.iter().any(|r| r.1.contains("bind")));
        // An event from an older version stops ending at a drop too, and
        // keeps the rest of its settings: nothing else is sent.
        let sent: Value = serde_json::from_str(&log.iter().find(|r| r.0 == "PUT").unwrap().2).unwrap();
        assert_eq!(
            sent["contentDetails"],
            json!({"enableAutoStop": false, "closedCaptionsType": "closedCaptionsEmbedded", "monitorStream": {"enableMonitorStream": false, "broadcastStreamDelayMs": 0}})
        );
        assert!(schedule(&mut auth(port), &Plan { title: " ".into(), ..plan() }).is_err());
    }

    pub fn quick() -> Patience {
        let ms = Duration::from_millis;
        Patience { first: ms(20), look: ms(10), start: ms(40), again: vec![ms(10)] }
    }

    pub fn ends(log: &Mutex<Vec<(String, String, String)>>) -> usize {
        log.lock_ok().iter().filter(|r| r.0 == "POST" && r.1.starts_with("/yt/liveBroadcasts/transition?broadcastStatus=complete&id=ev1&")).count()
    }

    /// The stream has stopped: Cutaway ends the event itself, once it has
    /// really started, and carries on trying while YouTube can't be reached.
    #[test]
    fn ends_the_event_when_the_stream_stops() {
        for (life, ended, calls, told) in [
            (&["live"][..], Ended::Over, 1, 0),
            // Stopped seconds after it arrived: YouTube was still starting it.
            (&["ready", "liveStarting", "live"], Ended::Over, 1, 0),
            (&["ready"], Ended::NotStarted, 0, 0),
            // Ended in YouTube Studio.
            (&["complete"], Ended::Over, 0, 0),
            // Not on this account (deleted, or signed in to another one).
            (&["gone"], Ended::Missing, 0, 0),
            (&["busy", "busy", "busy", "live"], Ended::Over, 1, 1),
            (&["no", "live"], Ended::Over, 1, 0),
        ] {
            let (port, log, _) = fake_event(json!({"items": []}), life);
            let mut said = 0;
            let r = end_event(&mut auth(port), "ev1", &quick(), &|| Meanwhile::Carry, &mut |_| said += 1).unwrap();
            assert_eq!((r, ends(&log), said), (ended, calls, told), "{life:?}");
        }
        // Refused for good: said, not tried for ever.
        let (port, log, _) = fake_event(json!({"items": []}), &["no"]);
        assert!(end_event(&mut auth(port), "ev1", &quick(), &|| Meanwhile::Carry, &mut |_| {}).is_err());
        assert_eq!(ends(&log), 0);
    }

    /// Live again straight after stopping: the event isn't ended under the
    /// new stream. Closing Cutaway with no internet doesn't wait for it.
    #[test]
    fn an_event_live_again_is_left_open() {
        let (port, log, _) = fake_event(json!({"items": []}), &["live"]);
        let r = end_event(&mut auth(port), "ev1", &Patience { first: Duration::from_secs(60), ..quick() }, &|| Meanwhile::LiveAgain, &mut |_| {}).unwrap();
        assert_eq!((r, log.lock_ok().len()), (Ended::LeftOpen, 0));
        let nobody = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let e = end_event(&mut auth(nobody), "ev1", &quick(), &|| Meanwhile::Closing, &mut |_| {}).unwrap_err();
        assert!(no_answer(&e), "{e:#}");
        let mut told = String::new();
        let tries = std::cell::Cell::new(0);
        let now = || {
            tries.set(tries.get() + 1);
            if tries.get() > 40 { Meanwhile::LiveAgain } else { Meanwhile::Carry }
        };
        assert_eq!(end_event(&mut auth(nobody), "ev1", &quick(), &now, &mut |e| told = format!("{e:#}")).unwrap(), Ended::LeftOpen);
        assert!(told.contains("couldn't reach"), "{told}");
    }

    /// Going live to an event from an older version: YouTube is told not to
    /// end it at a drop. One that's over is known to be.
    #[test]
    fn an_older_event_is_kept_open_when_going_live() {
        let (port, log, _) = fake_event(json!({"items": []}), &["ready"]);
        assert_eq!(going_live(&mut auth(port), "ev1").unwrap(), Stage::Waiting);
        let log = log.lock_ok().clone();
        let put = log.iter().find(|r| r.0 == "PUT" && r.1 == "/yt/liveBroadcasts?part=contentDetails").expect("changed");
        let sent: Value = serde_json::from_str(&put.2).unwrap();
        assert_eq!((&sent["id"], &sent["contentDetails"]["enableAutoStop"]), (&json!("ev1"), &json!(false)));
        // Only what has to be sent: how it starts can't be, once the stream
        // is arriving, and the whole change would be refused with it.
        let names: Vec<&String> = sent["contentDetails"].as_object().unwrap().keys().collect();
        assert_eq!(names, ["closedCaptionsType", "enableAutoStop", "monitorStream"]);
        assert_eq!(kept_open(&json!({"projection": "360"}))["projection"], "360");
        for (life, stage) in [("complete", Stage::Over), ("gone", Stage::Missing)] {
            let (port, log, _) = fake_event(json!({"items": []}), &[life]);
            assert_eq!(going_live(&mut auth(port), "ev1").unwrap(), stage);
            assert!(!log.lock_ok().iter().any(|r| r.0 == "PUT"));
        }
    }

    /// Last week's event can't be changed into next week's: that's said, not
    /// tried.
    #[test]
    fn a_finished_event_is_not_changed() {
        for life in ["complete", "gone"] {
            let (port, log, _) = fake_event(json!({"items": []}), &[life]);
            let s = schedule(&mut auth(port), &Plan { existing: Some("ev1".into()), ..plan() }).unwrap();
            assert_eq!((s.over, s.missing), (life == "complete", life == "gone"));
            assert!(!log.lock_ok().iter().any(|r| r.0 == "PUT" || r.0 == "DELETE" || (r.0 == "POST" && r.1 != "/token")));
        }
    }

    fn open(stopped: bool) -> OpenEvent {
        OpenEvent { id: "ev1".into(), title: "Show 12".into(), stopped, ..Default::default() }
    }

    /// Last week's event is still open: it's ended before next week's shares
    /// its stream key, or next week's isn't made and it says why.
    #[test]
    fn an_event_still_open_is_ended_before_the_next_shares_its_key() {
        let mine = json!({"items":[{"id":"st-mine","cdn":{"ingestionInfo":{"ingestionAddress":"rtmp://a","streamName":"my-key"}}}]});
        let other = json!({"items":[{"id":"st-other","cdn":{"ingestionInfo":{"ingestionAddress":"rtmp://a","streamName":"my-key"}}}]});
        for (life, stopped, streams, calls, over) in [
            ("live", true, &mine, 1, true),
            // (It closed unexpectedly while live, so it was never stopped.)
            ("live", false, &mine, 1, true),
            // Never stopped, and on another key: none of this show's business.
            ("live", false, &other, 0, false),
            ("live", true, &other, 1, true),
            ("complete", true, &mine, 0, true),
            ("gone", true, &mine, 0, true),
            ("ready", true, &mine, 0, false),
        ] {
            let (port, log, _) = fake_event(streams.clone(), &[life]);
            let s = schedule(&mut auth(port), &Plan { open: vec![open(stopped)], ..plan() }).unwrap();
            assert_eq!((ends(&log), s.ended), (calls, if over { vec!["ev1".to_string()] } else { vec![] }), "{life} {stopped}");
            let log = log.lock_ok();
            let at = |what: &str| log.iter().position(|r| r.1.contains(what));
            assert!(at("transition").is_none_or(|t| t < at("/bind").unwrap()), "ended before the key is shared: {log:?}");
        }
        // It can't be ended: the new event isn't left on the key with it.
        let (port, log, _) = fake_event(mine, &["no"]);
        let e = schedule(&mut auth(port), &Plan { open: vec![open(true)], ..plan() }).unwrap_err();
        assert!(format!("{e:#}").contains("Show 12"), "{e:#}");
        assert!(!log.lock_ok().iter().any(|r| r.1.contains("/bind")));
        assert!(log.lock_ok().iter().any(|r| r.0 == "DELETE"), "the half-made one goes");
    }

    /// Before "Schedule the next one" lets go of an event it's known to be
    /// over, or it's ended, or it says why not.
    #[test]
    fn an_event_is_only_left_behind_once_its_over() {
        for (life, calls, left) in [("live", 1, Ok(false)), ("complete", 0, Ok(false)), ("gone", 0, Ok(true)), ("ready", 0, Err("hasn't been live")), ("liveStarting", 0, Err("still starting")), ("busy", 0, Err("can't tell"))] {
            let (port, log, _) = fake_event(json!({"items": []}), &[life]);
            match (leave_behind(&mut auth(port), "ev1"), left) {
                (Ok(gone), Ok(expected)) => assert_eq!(gone, expected, "{life}"),
                (Err(e), Err(why)) => assert!(format!("{e:#}").contains(why), "{e:#}"),
                (got, _) => panic!("{life}: {got:?}"),
            }
            assert_eq!(ends(&log), calls, "{life}");
        }
        // Offline: refused, not forgotten.
        let nobody = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        assert!(leave_behind(&mut auth(nobody), "ev1").is_err());
    }

    /// Closing while it waits to try again: it tries once more at once (the
    /// internet may be back) and then waits no longer.
    #[test]
    fn closing_tries_once_more_without_waiting() {
        let slow = Patience { again: vec![Duration::from_secs(600)], ..quick() };
        for (life, ended, calls) in [(&["busy", "live"][..], true, 1), (&["busy"], false, 0)] {
            let (port, log, _) = fake_event(json!({"items": []}), life);
            let closing = std::cell::Cell::new(false);
            let now = || if closing.get() { Meanwhile::Closing } else { Meanwhile::Carry };
            let r = end_event(&mut auth(port), "ev1", &slow, &now, &mut |_| closing.set(true));
            assert_eq!((r.is_ok(), ends(&log)), (ended, calls), "{life:?}");
        }
    }

    #[test]
    fn times() {
        let utc = to_utc("2026-10-30 18:30").unwrap();
        let back = chrono::DateTime::parse_from_rfc3339(&utc).unwrap();
        assert_eq!(back.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string(), "2026-10-30 18:30");
        assert!(parse_local("2026-10-30T18:30").is_some());
        assert!(parse_local("tomorrow").is_none());
    }
}
