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
    /// The other events that may be open or waiting. On the same stream key,
    /// this show would be on their pages too. They're only looked at.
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
    /// The other events known to be over now (see `Plan::open`).
    pub ended: Vec<String>,
    /// The other events YouTube starts along with this one: they're waiting
    /// on the same stream key. (What they're called.)
    pub along: Vec<String>,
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

/// Whether a picture is arriving for an event now, from this computer or any
/// other. An error if YouTube doesn't say: then nothing is ended.
fn arriving(auth: &mut Auth, event: &Value) -> Result<bool> {
    let stream = event["contentDetails"]["boundStreamId"].as_str().unwrap_or("");
    if !stream.is_empty() {
        let s = stream_of(auth, stream, "status")?;
        match s["status"]["streamStatus"].as_str().unwrap_or("") {
            "active" => return Ok(true),
            "inactive" | "ready" => return Ok(false),
            _ => {}
        }
    }
    bail!("YouTube doesn't say whether its picture has stopped")
}

/// A stream (what an event's picture arrives on). Null if it isn't there.
fn stream_of(auth: &mut Auth, id: &str, part: &str) -> Result<Value> {
    let api = auth.client.ep.youtube_api.clone();
    let v = call(auth, "GET", &format!("{api}/liveStreams?part=id,{part}&id={}", encode(id)), None)?;
    Ok(v["items"][0].clone())
}

/// Where the event is in its life, and whether it's live with a picture
/// arriving. (Not known: as if not. Nothing is ended on the strength of it.)
pub fn stage_and_picture(auth: &mut Auth, id: &str) -> Result<(Stage, bool)> {
    let event = look_up(auth, id)?;
    let stage = stage(event.as_ref());
    let picture = stage == Stage::OnAir && event.is_some_and(|e| arriving(auth, &e).unwrap_or(false));
    Ok((stage, picture))
}

/// The other events on air that take their picture from one of `keys`, the
/// stream keys of the show that's on (or was until now).
#[derive(Debug, Default, PartialEq)]
pub struct Along {
    /// (Which event, and its title.)
    pub on_air: Vec<(String, String)>,
    /// Those of `watched` that are over.
    pub over: Vec<String>,
}

/// Looks for them: those Cutaway made (`watched`), and whatever else is live
/// on the channel (made in YouTube Studio or on another computer), except
/// `known`. Changes nothing.
pub fn along(auth: &mut Auth, keys: &[String], watched: &[OpenEvent], known: &[String]) -> Result<Along> {
    let mut out = Along::default();
    let mut ours: Vec<(String, bool)> = Vec::new();
    let mut shares = |auth: &mut Auth, event: &Value| -> Result<bool> {
        let id = event["contentDetails"]["boundStreamId"].as_str().unwrap_or("").to_string();
        if id.is_empty() {
            return Ok(false);
        }
        if let Some((_, yes)) = ours.iter().find(|(i, _)| *i == id) {
            return Ok(*yes);
        }
        let s = stream_of(auth, &id, "cdn")?;
        let name = s["cdn"]["ingestionInfo"]["streamName"].as_str().unwrap_or("").trim();
        let yes = !name.is_empty() && keys.iter().any(|k| k.trim() == name);
        ours.push((id, yes));
        Ok(yes)
    };
    for w in watched {
        let Some(event) = look_up(auth, &w.id)? else { continue };
        match stage(Some(&event)) {
            Stage::Over => out.over.push(w.id.clone()),
            Stage::OnAir | Stage::Starting if shares(auth, &event)? => out.on_air.push((w.id.clone(), w.title.clone())),
            _ => {}
        }
    }
    let api = auth.client.ep.youtube_api.clone();
    // (An extra: without an answer, what's known already is still said.)
    let live = call(auth, "GET", &format!("{api}/liveBroadcasts?part=id,snippet,status,contentDetails&broadcastStatus=active&maxResults=50"), None).unwrap_or_else(|e| {
        eprintln!("YouTube, what's live now: {e:#}");
        Value::Null
    });
    for event in live["items"].as_array().into_iter().flatten() {
        let id = event["id"].as_str().unwrap_or("");
        if id.is_empty() || known.iter().any(|k| k == id) || watched.iter().any(|w| w.id == id) || !matches!(stage(Some(event)), Stage::OnAir | Stage::Starting) {
            continue;
        }
        if shares(auth, event).unwrap_or(false) {
            out.on_air.push((id.into(), event["snippet"]["title"].as_str().unwrap_or("").into()));
        }
    }
    Ok(out)
}

/// Before another event takes this one's place: it has to be over. (Both use
/// the same stream key, so the next show would be on this one's page too.)
/// An error says why it can't be left yet; nothing is ended here (only
/// `end_event` does that). True: there's no such event on this account.
pub fn leave_behind(auth: &mut Auth, id: &str) -> Result<bool> {
    let event = look_up(auth, id).map_err(|e| anyhow!("Cutaway can't tell whether this event has ended ({e:#}). If it's still open, your next show would appear on its page too, so try again in a moment"))?;
    match stage(event.as_ref()) {
        Stage::Over => Ok(false),
        Stage::Missing => Ok(true),
        Stage::OnAir => bail!("this event is still open on YouTube, and your next show would appear on its page too. If you've just stopped, Cutaway is ending it: try again in a minute or two. If its show is over and it stays open, end it in YouTube Studio"),
        Stage::Starting => bail!("YouTube is still starting this event. Try again in a minute"),
        Stage::Waiting => bail!("this event hasn't been live yet, and it would start along with your next show. Give it the new title and start time and press Update on YouTube, or take it off YouTube first"),
    }
}

/// The other events on the same stream key as this one: which are over, and
/// what those still waiting are called (YouTube starts them along with it).
/// One that's on air now is an error: this show would be on its page too.
fn on_the_same_key(auth: &mut Auth, open: &[OpenEvent], stream: &str) -> Result<(Vec<String>, Vec<String>)> {
    let (mut over, mut waiting) = (Vec::new(), Vec::new());
    for o in open {
        let name = o.name();
        let event = look_up(auth, &o.id).with_context(|| format!("checking on {name}"))?;
        let details = event.as_ref().map(|e| &e["contentDetails"]);
        let same = details.is_some_and(|d| d["boundStreamId"] == stream);
        match stage(event.as_ref()) {
            Stage::Over => over.push(o.id.clone()),
            Stage::OnAir | Stage::Starting if same => {
                bail!("{name} is still open on YouTube, and this show would appear on its page too. If you've just stopped it, Cutaway is ending it: try again in a minute or two. If its show is over and it stays open, end it in YouTube Studio")
            }
            Stage::Waiting if same && details.is_some_and(|d| d["enableAutoStart"] != false) => waiting.push(name),
            _ => {}
        }
    }
    Ok((over, waiting))
}

/// How patient `end_event` is.
#[derive(Clone)]
pub struct Patience {
    /// Before the first try: the last of the picture is still on its way.
    pub first: Duration,
    /// Between looks at an event that hasn't started (yet), or whose picture
    /// is still arriving.
    pub look: Duration,
    /// How long an event may take to start after its stream arrived. (A
    /// stream stopped within seconds can still start it, and then nothing
    /// else would end it.)
    pub start: Duration,
    /// After YouTube couldn't be reached: each wait, the last one repeated.
    pub again: Vec<Duration>,
    /// How long after Stop YouTube may take to notice that the picture has
    /// stopped. Longer than that, it comes from somewhere else.
    pub lag: Duration,
    /// How long there must have been no picture before an event is ended that
    /// Cutaway lost sight of (it was offline, or closed): another computer
    /// may have carried on with the show, and be reconnecting.
    pub quiet: Duration,
    /// Between looks while this computer is live on YouTube with another show.
    pub busy: Duration,
    /// When to look for other events that started along with a show: these
    /// waits, one after another, while it's live...
    pub along: Vec<Duration>,
    /// ...and once it has stopped.
    pub along_after: Vec<Duration>,
}

impl Default for Patience {
    fn default() -> Self {
        let s = Duration::from_secs;
        Patience { first: s(5), look: s(5), start: s(60), again: [5, 10, 20, 30].map(s).to_vec(), lag: s(180), quiet: s(120), busy: s(60), along: [60, 120, 420].map(s).to_vec(), along_after: [5, 60, 240].map(s).to_vec() }
    }
}

/// What became of an event after the stream stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// It's over.
    Over,
    /// It never started, so it's still there for next time.
    NotStarted,
    /// Not ended yet: live again, so it carries on, or Cutaway is closing and
    /// the next start sees to it.
    LeftOpen,
    /// A picture is still arriving, and not from here: it's left alone.
    Elsewhere,
    /// This account has no such event.
    Missing,
}

/// What the rest of Cutaway is doing, for `end_event`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Meanwhile {
    Carry,
    /// Live again.
    LiveAgain,
    /// Live on YouTube with another show (maybe on the same stream key).
    OtherShow,
    /// Cutaway is closing: one more try, and no more waiting for the internet.
    Closing,
}

/// Why it's taking a while.
pub enum Stuck<'a> {
    /// YouTube can't be reached.
    NoAnswer(&'a anyhow::Error),
    /// The show that's on now is on this event's page too.
    OtherShow,
}

/// The show of this event was stopped: end it. This is the only place that
/// ends an event, and only while no picture is arriving for it. Keeps trying
/// while YouTube can't be reached (`stuck` is told the first time why); an
/// error is a refusal. `late`: it wasn't stopped just now (it's from an
/// earlier start of Cutaway), so another computer may have the show by now.
pub fn end_event(auth: &mut Auth, id: &str, mut late: bool, patience: &Patience, now: &dyn Fn() -> Meanwhile, stuck: &mut dyn FnMut(Stuck)) -> Result<Ended> {
    // False: live again. (`cut`: Cutaway closing ends the wait.)
    let wait = |d: Duration, cut: bool| {
        let until = Instant::now() + d;
        while Instant::now() < until && now() != Meanwhile::LiveAgain && !(cut && now() == Meanwhile::Closing) {
            std::thread::sleep(Duration::from_millis(50).min(d));
        }
        now() != Meanwhile::LiveAgain
    };
    enum Look {
        At(Stage),
        /// Live, and a picture is arriving.
        Arriving,
        /// Live, with no picture, but not to be ended (yet).
        Quiet,
    }
    let (mut tries, mut refused, mut looked) = (0, 0, Duration::ZERO);
    let mut next = patience.first;
    let mut cut = late;
    // Since when a picture still arriving can be the last of this computer's.
    let mut own_picture = (!late).then(Instant::now);
    // Since when there's been no picture, and when that was last seen.
    let mut quiet_since: Option<(Instant, Instant)> = None;
    let mut other_show = false;
    loop {
        if !wait(next, cut) {
            return Ok(Ended::LeftOpen);
        }
        next = patience.look;
        // (Closing as from before this try: a wait cut short gets its try.)
        let closing = now() == Meanwhile::Closing;
        let r = look_up(auth, id).and_then(|event| {
            let stage = stage(event.as_ref());
            let Some(event) = event.filter(|_| stage == Stage::OnAir) else { return Ok(Look::At(stage)) };
            if arriving(auth, &event)? {
                return Ok(Look::Arriving);
            }
            // (After a long gap, a computer that slept say, it starts again.)
            let since = quiet_since.filter(|(_, last)| last.elapsed() < patience.quiet).map_or_else(Instant::now, |(since, _)| since);
            quiet_since = Some((since, Instant::now()));
            let quiet = since.elapsed();
            // (Live again while YouTube was being asked: that can take long.)
            if (late && quiet < patience.quiet) || now() == Meanwhile::LiveAgain {
                return Ok(Look::Quiet);
            }
            complete(auth, id)?;
            Ok(Look::At(Stage::Over))
        });
        if !matches!(r, Ok(Look::Quiet)) {
            quiet_since = None;
        }
        match r {
            Ok(Look::At(Stage::Over)) => return Ok(Ended::Over),
            Ok(Look::At(Stage::Missing)) => return Ok(Ended::Missing),
            // (Forgotten, YouTube could still put it on air.)
            Ok(Look::At(Stage::Starting)) if looked >= patience.start => bail!("YouTube is still starting it, so Cutaway couldn't end it"),
            Ok(Look::At(_)) if looked >= patience.start => return Ok(Ended::NotStarted),
            Ok(Look::At(_)) => looked += patience.look,
            Ok(Look::Arriving) if now() == Meanwhile::OtherShow => {
                if !other_show {
                    stuck(Stuck::OtherShow);
                }
                other_show = true;
                own_picture = Some(Instant::now());
                next = patience.busy;
                late = true;
            }
            Ok(Look::Arriving) if own_picture.is_none_or(|t| t.elapsed() >= patience.lag) => return Ok(Ended::Elsewhere),
            Ok(Look::Arriving | Look::Quiet) => {}
            Err(e) if no_answer(&e) => {
                if closing {
                    return Err(e);
                }
                late = true;
                if tries == 0 {
                    stuck(Stuck::NoAnswer(&e));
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
        // (The long waits aren't for someone who's quitting: the next start
        // does the rest.)
        if closing && late {
            return Ok(Ended::LeftOpen);
        }
        cut = late;
    }
}

/// Make (or change) the event, tie it to a stream, and set its thumbnail.
pub fn schedule(auth: &mut Auth, p: &Plan) -> Result<Scheduled> {
    if p.title.trim().is_empty() {
        bail!("give the stream a title first");
    }
    let api = auth.client.ep.youtube_api.clone();
    let status = json!({ "privacyStatus": p.privacy, "selfDeclaredMadeForKids": false });
    let (mut ended, mut along) = (Vec::new(), Vec::new());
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
            // (Only to be said: if YouTube doesn't answer, it's looked at
            // again when going live.)
            if let Some(stream) = event.as_ref().and_then(|e| e["contentDetails"]["boundStreamId"].as_str()).filter(|_| stage == Stage::Waiting) {
                (ended, along) = on_the_same_key(auth, &p.open, stream).unwrap_or_default();
            }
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
                (ended, along) = on_the_same_key(auth, &p.open, &stream.0)?;
                // (It starts by itself with any picture, even another show's.)
                if stream_of(auth, &stream.0, "status")?["status"]["streamStatus"] == "active" {
                    bail!("a picture is arriving on this stream key now, so YouTube would start the new event at once. Try again a minute after the stream has stopped");
                }
                call(auth, "POST", &format!("{api}/liveBroadcasts/bind?id={id}&part=id,contentDetails&streamId={}", stream.0), None).context("tying the event to the stream")?;
                Ok(stream)
            });
            match tied {
                Ok(stream) => (id, Some(stream.1)),
                Err(e) => {
                    // Don't leave a half-made event on the channel (trying
                    // again would make another).
                    return Err(if delete(auth, &id).is_ok() { e } else { anyhow!("{e:#}. The event may be on YouTube all the same: look in YouTube Studio, and delete it there") });
                }
            }
        }
    };
    let note = match &p.thumbnail {
        Some(path) => set_thumbnail(auth, &id, path).err().map(|e| format!("the thumbnail wasn't set: {e:#}")),
        None => None,
    };
    Ok(Scheduled { url: watch_url(&id), id, ingest, note, ended, along, ..Default::default() })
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

/// Take the event off YouTube (they've been asked). Never while it's on air
/// or a picture is arriving for it, whichever computer that's from.
pub fn cancel(auth: &mut Auth, id: &str) -> Result<()> {
    let event = look_up(auth, id)?;
    match (stage(event.as_ref()), event) {
        (Stage::Missing, _) | (_, None) => bail!("Cutaway can't find this event on the YouTube account it's signed in to"),
        (Stage::OnAir | Stage::Starting, _) => bail!("it's still open on YouTube. If its show is over, end it in YouTube Studio first"),
        // (Without a stream there's no picture to arrive.)
        (Stage::Waiting, Some(e)) if !e["contentDetails"]["boundStreamId"].as_str().unwrap_or("").is_empty() && arriving(auth, &e).map_err(|e| anyhow!("{e:#}. You can also delete it in YouTube Studio"))? => bail!("a picture is arriving on its stream key now. Try again a minute after the stream has stopped"),
        _ => delete(auth, id),
    }
}

fn delete(auth: &mut Auth, id: &str) -> Result<()> {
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

    fn script(l: &[&str]) -> Life {
        Arc::new(Mutex::new(l.iter().map(|s| s.to_string()).collect()))
    }

    fn event_json(id: &str, life: &str) -> Value {
        json!({"id": id, "snippet": {"title": format!("Title of {id}")}, "status": {"lifeCycleStatus": life}, "contentDetails": {
            "enableAutoStart": true, "enableAutoStop": true, "enableDvr": true, "latencyPreference": "normal", "closedCaptionsType": "closedCaptionsEmbedded",
            "boundStreamId": "st-mine", "monitorStream": {"enableMonitorStream": false, "embedHtml": "<iframe>"}}})
    }

    pub type Requests = Arc<Mutex<Vec<(String, String, String)>>>;

    /// What there is on the channel besides "ev1".
    #[derive(Clone)]
    pub struct Channel {
        /// Whether a picture is arriving, look by look: a streamStatus, or
        /// "busy", "no" or "gone", as for `Life`. (Every event is on the
        /// same stream, whose key is "k".)
        pub picture: Life,
        /// Other events: where each is in its life.
        pub others: Arc<Mutex<Vec<(String, String)>>>,
    }

    pub fn channel(picture: &[&str], others: &[(&str, &str)]) -> Channel {
        Channel { picture: script(picture), others: Arc::new(Mutex::new(others.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect())) }
    }

    pub fn fake_event(streams: Value, life: &[&str]) -> (u16, Requests, Life) {
        fake_channel(streams, life, channel(&["inactive"], &[]))
    }

    pub fn fake_channel(streams: Value, life: &[&str], on: Channel) -> (u16, Requests, Life) {
        let life = script(life);
        let l3 = life.clone();
        let turn = |l: &Life| {
            let mut l = l.lock_ok();
            if l.len() > 1 { l.remove(0) } else { l[0].clone() }
        };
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
                let asked = target.split(['?', '&']).find_map(|p| p.strip_prefix("id=")).unwrap_or("").to_string();
                let error = |what: &str| format!(r#"{{"error":{{"message":"{what}"}}}}"#);
                let answer = match (method.as_str(), path.as_str()) {
                    ("POST", "/token") => r#"{"access_token":"a1","expires_in":3600}"#.to_string(),
                    ("POST", "/yt/liveBroadcasts") => r#"{"id":"ev1"}"#.to_string(),
                    ("PUT", "/yt/liveBroadcasts") => r#"{"id":"ev1"}"#.to_string(),
                    ("GET", "/yt/liveBroadcasts") => {
                        let others = on.others.lock_ok().clone();
                        let live = target.contains("broadcastStatus=active");
                        if live || others.iter().any(|(id, _)| *id == asked) {
                            json!({"items": others.iter().filter(|(id, l)| if live { l == "live" } else { *id == asked }).map(|(id, l)| event_json(id, l)).collect::<Vec<_>>()}).to_string()
                        } else {
                            match turn(&l3).as_str() {
                                "gone" => r#"{"items":[]}"#.to_string(),
                                now @ ("busy" | "no") => error(now),
                                life => json!({"items": [event_json(&asked, life)]}).to_string(),
                            }
                        }
                    }
                    ("GET", "/yt/liveStreams") if !asked.is_empty() => match turn(&on.picture).as_str() {
                        "gone" => r#"{"items":[]}"#.to_string(),
                        now @ ("busy" | "no") => error(now),
                        now => json!({"items": [{"id": asked, "status": {"streamStatus": now}, "cdn": {"ingestionInfo": {"streamName": "k"}}}]}).to_string(),
                    },
                    ("POST", "/yt/liveBroadcasts/transition") => {
                        match on.others.lock_ok().iter_mut().find(|(id, _)| target.contains(&format!("&id={id}&"))) {
                            Some(e) => e.1 = "complete".into(),
                            None => *l3.lock_ok() = vec!["complete".into()],
                        }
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
        Patience { first: ms(20), look: ms(10), start: ms(40), again: vec![ms(10)], lag: ms(60_000), quiet: ms(500), busy: ms(10), along: vec![ms(10); 3], along_after: vec![ms(10); 3] }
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
            let r = end_event(&mut auth(port), "ev1", false, &quick(), &|| Meanwhile::Carry, &mut |_| said += 1).unwrap();
            assert_eq!((r, ends(&log), said), (ended, calls, told), "{life:?}");
        }
        // Refused for good: said, not tried for ever.
        let (port, log, _) = fake_event(json!({"items": []}), &["no"]);
        assert!(end_event(&mut auth(port), "ev1", false, &quick(), &|| Meanwhile::Carry, &mut |_| {}).is_err());
        assert_eq!(ends(&log), 0);
    }

    /// Live again straight after stopping: the event isn't ended under the
    /// new stream. Closing Cutaway with no internet doesn't wait for it.
    #[test]
    fn an_event_live_again_is_left_open() {
        let (port, log, _) = fake_event(json!({"items": []}), &["live"]);
        let r = end_event(&mut auth(port), "ev1", false, &Patience { first: Duration::from_secs(60), ..quick() }, &|| Meanwhile::LiveAgain, &mut |_| {}).unwrap();
        assert_eq!((r, log.lock_ok().len()), (Ended::LeftOpen, 0));
        let nobody = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let e = end_event(&mut auth(nobody), "ev1", false, &quick(), &|| Meanwhile::Closing, &mut |_| {}).unwrap_err();
        assert!(no_answer(&e), "{e:#}");
        let mut told = String::new();
        let tries = std::cell::Cell::new(0);
        let now = || {
            tries.set(tries.get() + 1);
            if tries.get() > 40 { Meanwhile::LiveAgain } else { Meanwhile::Carry }
        };
        assert_eq!(end_event(&mut auth(nobody), "ev1", false, &quick(), &now, &mut |e| if let Stuck::NoAnswer(e) = e { told = format!("{e:#}") }).unwrap(), Ended::LeftOpen);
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

    /// Everything that changes something on YouTube.
    pub fn changes(log: &Mutex<Vec<(String, String, String)>>) -> Vec<String> {
        log.lock_ok().iter().filter(|r| r.0 != "GET" && r.1 != "/token").map(|r| format!("{} {}", r.0, r.1)).collect()
    }

    /// Nothing is ended while a picture is arriving, whoever it's from: only
    /// once YouTube says it has stopped (which can take it a moment).
    #[test]
    fn an_event_is_never_ended_while_a_picture_arrives() {
        let ms = Duration::from_millis;
        for (late, picture, lag, ended, calls) in [
            // Straight after Stop: the last of the picture.
            (false, &["active", "active", "inactive"][..], ms(60_000), Ended::Over, 1),
            // It goes on and on: another computer has the show.
            (false, &["active"], ms(60), Ended::Elsewhere, 0),
            // From an earlier start: that's never this computer's own.
            (true, &["active", "inactive"], ms(60_000), Ended::Elsewhere, 0),
            (true, &["inactive"], ms(60_000), Ended::Over, 1),
            // The question itself gets no answer: asked again.
            (false, &["busy", "inactive"], ms(60_000), Ended::Over, 1),
            // Offline at Stop, and somebody else is on by the time it's back.
            (false, &["busy", "active"], ms(0), Ended::Elsewhere, 0),
        ] {
            let (port, log, _) = fake_channel(json!({"items": []}), &["live"], channel(picture, &[]));
            let r = end_event(&mut auth(port), "ev1", late, &Patience { lag, ..quick() }, &|| Meanwhile::Carry, &mut |_| {}).unwrap();
            assert_eq!((r, changes(&log).len()), (ended, calls), "{late} {picture:?}");
        }
        // YouTube won't say: nothing's ended, and that's an error to be said.
        for picture in ["gone", "no", "error"] {
            let (port, log, _) = fake_channel(json!({"items": []}), &["live"], channel(&[picture], &[]));
            assert!(end_event(&mut auth(port), "ev1", false, &quick(), &|| Meanwhile::Carry, &mut |_| {}).is_err());
            assert!(changes(&log).is_empty(), "{picture}");
        }
    }

    /// Cutaway lost sight of it: a picture that's only away for a moment
    /// (another computer reconnecting) isn't the end of the show.
    #[test]
    fn a_late_try_waits_for_a_long_quiet() {
        let (port, log, _) = fake_event(json!({"items": []}), &["live"]);
        // (Long enough for a few looks, then someone goes live again.)
        let now = || {
            if log.lock_ok().iter().filter(|r| r.1.starts_with("/yt/liveStreams")).count() >= 4 { Meanwhile::LiveAgain } else { Meanwhile::Carry }
        };
        let r = end_event(&mut auth(port), "ev1", true, &Patience { quiet: Duration::from_secs(600), ..quick() }, &now, &mut |_| {}).unwrap();
        assert_eq!((r, changes(&log).len()), (Ended::LeftOpen, 0));
    }

    /// Going live again while Cutaway is asking YouTube: the event isn't
    /// ended under the new stream.
    #[test]
    fn live_again_during_the_look_ends_nothing() {
        let (port, log, _) = fake_event(json!({"items": []}), &["live"]);
        let now = || if log.lock_ok().iter().any(|r| r.1.starts_with("/yt/liveStreams")) { Meanwhile::LiveAgain } else { Meanwhile::Carry };
        let r = end_event(&mut auth(port), "ev1", false, &quick(), &now, &mut |_| {}).unwrap();
        assert_eq!((r, changes(&log).len()), (Ended::LeftOpen, 0));
    }

    /// This computer is live with another show on the same key: the last
    /// event is ended once that has stopped too, and it's said meanwhile.
    #[test]
    fn another_show_on_the_key_is_waited_for() {
        let on = channel(&["active"], &[]);
        let (port, log, _) = fake_channel(json!({"items": []}), &["live"], on.clone());
        let live = std::cell::Cell::new(true);
        let now = || if live.get() { Meanwhile::OtherShow } else { Meanwhile::Carry };
        let mut said = 0;
        let r = end_event(&mut auth(port), "ev1", false, &quick(), &now, &mut |why| {
            assert!(matches!(why, Stuck::OtherShow) && changes(&log).is_empty());
            said += 1;
            live.set(false);
            *on.picture.lock_ok() = vec!["active".into(), "active".into(), "inactive".into()];
        });
        assert_eq!((r.unwrap(), said, changes(&log).len()), (Ended::Over, 1, 1));
    }

    /// Stuck on its way to being live: an error to be said, not "it never
    /// started", which would forget it.
    #[test]
    fn an_event_stuck_starting_is_an_error() {
        let (port, log, _) = fake_event(json!({"items": []}), &["liveStarting"]);
        let e = end_event(&mut auth(port), "ev1", false, &quick(), &|| Meanwhile::Carry, &mut |_| {}).unwrap_err();
        assert!(e.to_string().contains("still starting it"), "{e:#}");
        assert!(changes(&log).is_empty());
    }

    fn open(stopped: bool) -> OpenEvent {
        OpenEvent { id: "ev9".into(), title: "Show 12".into(), stopped, watched: !stopped, ..Default::default() }
    }

    /// Another event is open on the stream key: the next show would be on its
    /// page, so nothing is made, and it says why. It isn't ended for it.
    #[test]
    fn an_event_still_open_keeps_the_next_off_its_key() {
        let mine = json!({"items":[{"id":"st-mine","cdn":{"ingestionInfo":{"ingestionAddress":"rtmp://a","streamName":"my-key"}}}]});
        let other = json!({"items":[{"id":"st-other","cdn":{"ingestionInfo":{"ingestionAddress":"rtmp://a","streamName":"my-key"}}}]});
        for (life, streams, made, over, along) in [
            ("live", &mine, false, 0, 0),
            ("liveStarting", &mine, false, 0, 0),
            // On another key: none of this show's business.
            ("live", &other, true, 0, 0),
            ("complete", &mine, true, 1, 0),
            // Waiting: it would start along with this one. Said.
            ("ready", &mine, true, 0, 1),
            ("ready", &other, true, 0, 0),
        ] {
            for stopped in [true, false] {
                let (port, log, _) = fake_channel(streams.clone(), &["ready"], channel(&["inactive"], &[("ev9", life)]));
                match schedule(&mut auth(port), &Plan { open: vec![open(stopped)], ..plan() }) {
                    Ok(s) => assert_eq!((made, over, along), (true, s.ended.len(), s.along.len()), "{life}"),
                    Err(e) => assert!(!made && format!("{e:#}").contains("Show 12"), "{life}: {e:#}"),
                }
                let changes = changes(&log);
                assert_eq!(changes.iter().any(|c| c.contains("/bind")), made, "{life}");
                assert!(!changes.iter().any(|c| c.contains("transition") || c.contains("id=ev9")), "ev9 is left alone: {changes:?}");
                assert_eq!(changes.iter().any(|c| c.starts_with("DELETE") && c.ends_with("id=ev1")), !made, "the half-made one goes");
            }
        }
        // Changing one says so too.
        let (port, _, _) = fake_channel(mine, &["ready"], channel(&["inactive"], &[("ev9", "ready")]));
        let s = schedule(&mut auth(port), &Plan { existing: Some("ev1".into()), open: vec![open(false)], ..plan() }).unwrap();
        assert_eq!(s.along, ["the YouTube event \"Show 12\""]);
    }

    /// A show is on with this stream key: YouTube would start the new event
    /// there and then, so it isn't tied to it.
    #[test]
    fn nothing_is_scheduled_onto_a_picture_thats_arriving() {
        let (port, log, _) = fake_channel(json!({"items": []}), &["ready"], channel(&["active"], &[]));
        let e = schedule(&mut auth(port), &plan()).unwrap_err();
        assert!(e.to_string().contains("a picture is arriving"), "{e:#}");
        assert!(!changes(&log).iter().any(|c| c.contains("/bind")));
    }

    /// Before "Schedule the next one" lets go of an event it's known to be
    /// over, or it says why not. It's never ended by that button.
    #[test]
    fn an_event_is_only_left_behind_once_its_over() {
        for (life, left) in [("live", Err("still open")), ("complete", Ok(false)), ("gone", Ok(true)), ("ready", Err("hasn't been live")), ("liveStarting", Err("still starting")), ("busy", Err("can't tell"))] {
            let (port, log, _) = fake_event(json!({"items": []}), &[life]);
            match (leave_behind(&mut auth(port), "ev1"), left) {
                (Ok(gone), Ok(expected)) => assert_eq!(gone, expected, "{life}"),
                (Err(e), Err(why)) => assert!(format!("{e:#}").contains(why), "{e:#}"),
                (got, _) => panic!("{life}: {got:?}"),
            }
            assert!(changes(&log).is_empty(), "{life}");
        }
        // Offline: refused, not forgotten.
        let nobody = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        assert!(leave_behind(&mut auth(nobody), "ev1").is_err());
    }

    /// An event is deleted only when nothing is on air for it.
    #[test]
    fn an_event_on_air_is_never_deleted() {
        for (life, picture, goes) in [("complete", "inactive", true), ("ready", "inactive", true), ("ready", "active", false), ("ready", "busy", false), ("live", "inactive", false), ("liveStarting", "active", false), ("gone", "inactive", false), ("busy", "inactive", false)] {
            let (port, log, _) = fake_channel(json!({"items": []}), &[life], channel(&[picture], &[]));
            let _ = cancel(&mut auth(port), "ev1");
            assert_eq!(changes(&log), if goes { vec!["DELETE /yt/liveBroadcasts?id=ev1"] } else { vec![] }, "{life} {picture}");
        }
    }

    /// Closing while it waits to try again: it tries once more at once (the
    /// internet may be back) and then waits no longer. It isn't ended on that
    /// one look: the next start makes sure of it.
    #[test]
    fn closing_tries_once_more_without_waiting() {
        let slow = Patience { again: vec![Duration::from_secs(600)], quiet: Duration::from_secs(600), ..quick() };
        for (life, answered) in [(&["busy", "live"][..], true), (&["busy", "complete"], true), (&["busy"], false)] {
            let (port, log, _) = fake_event(json!({"items": []}), life);
            let closing = std::cell::Cell::new(false);
            let now = || if closing.get() { Meanwhile::Closing } else { Meanwhile::Carry };
            let r = end_event(&mut auth(port), "ev1", false, &slow, &now, &mut |_| closing.set(true));
            assert_eq!((r.is_ok(), changes(&log).len()), (answered, 0), "{life:?}");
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
