//! The scheduled YouTube event while its show is live: Cutaway ends it when
//! you stop (YouTube, told to do that by itself, takes a dropped connection
//! for the end of the show). The window keeps this, not the engine, so an
//! event still waiting to be ended isn't lost when the engine starts again
//! (another show, another size).

use super::Waker;
use crate::config::Config;
use crate::net::google::{Auth, Client, Endpoints};
use crate::net::open_events::{OpenEvent, OpenEvents};
use crate::net::youtube_live::{self, Ended, Meanwhile, Patience, Stage, Stuck, IN_STUDIO};
use crate::util::LockExt;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// What became of an event, for the desk.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EventNews {
    pub id: String,
    /// It's over: the page offers the next one.
    pub over: bool,
    /// What to say, and whether it's a problem.
    pub say: Option<(String, bool)>,
    /// Only for the Log.
    pub log: Option<String>,
}

#[derive(Default)]
pub struct YoutubeEvent {
    /// How many times each event has been gone live to: one waiting to be
    /// ended is left alone once it's live again. (Not when something else is:
    /// another event, or a stream that doesn't go to YouTube.)
    uses: Mutex<HashMap<String, u64>>,
    /// The event there was at Go live (another may be scheduled meanwhile).
    at_start: Mutex<AtStart>,
    /// Live on YouTube from here, with an event or without.
    on_youtube: AtomicBool,
    /// Goes up at every Go live and Stop: what was watching the last show ends.
    turn: AtomicU64,
    closing: AtomicBool,
    ending: Mutex<Vec<JoinHandle<()>>>,
    news: Mutex<Vec<EventNews>>,
    /// The ones that may still be open, kept for the next start.
    open: OpenEvents,
    patience: Patience,
    ep: Endpoints,
}

#[derive(Default)]
struct AtStart {
    id: String,
    title: String,
    /// What was known of it before (it may never have ended last time).
    before: Option<OpenEvent>,
}

/// Still open on YouTube, and why.
fn still_open(e: &OpenEvent, why: &str) -> String {
    format!("{} is still open: {why}. {IN_STUDIO}.", capital(&e.name()))
}

fn cant_find(e: &OpenEvent) -> String {
    format!("Cutaway can't find {} on the account it's signed in to. If it's still open, end it in YouTube Studio.", e.name())
}

/// On another account than the one signed in to now. (Which is on the
/// Scheduled stream page: what's said here goes in the Log, and that can go
/// in a problem report.)
const AWAY: &str = "it's on another Google account than the one Cutaway is signed in to";

fn away(e: &OpenEvent) -> String {
    format!("{} may still be open: {AWAY}. Cutaway looks again when it starts with a show signed in to that account. You can also end it in YouTube Studio.", capital(&e.name()))
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

const SIGNED_OUT: &str = "Cutaway is signed out of Google";

impl YoutubeEvent {
    pub fn new(open: OpenEvents) -> YoutubeEvent {
        YoutubeEvent { open, ..Default::default() }
    }

    fn auth(&self, cfg: &Config) -> Option<Auth> {
        let u = &cfg.upload;
        u.signed_in().then(|| Auth::new(Client { id: u.client_id.trim().to_string(), secret: u.client_secret.trim().to_string(), ep: self.ep.clone() }, u.refresh_token.clone()))
    }

    fn tell(&self, waker: &Waker, news: EventNews) {
        self.news.lock_ok().push(news);
        waker();
    }

    /// What there is to say, each once (taken by the desk).
    pub fn take_news(&self) -> Vec<EventNews> {
        std::mem::take(&mut *self.news.lock_ok())
    }

    fn uses(&self, id: &str) -> u64 {
        self.uses.lock_ok().get(id).copied().unwrap_or(0)
    }

    /// Going live: get the event ready for it, and say now if Cutaway won't
    /// be able to end it afterwards. Never holds up the stream.
    pub fn going_live(self: &Arc<Self>, cfg: &Config, waker: &Waker) {
        let s = &cfg.schedule;
        let youtube = cfg.streaming.destinations.iter().any(|d| d.enabled && d.service == crate::config::Service::Youtube);
        let id = if s.youtube_done || !youtube { String::new() } else { s.youtube_id.clone() };
        let title = s.event_title().to_string();
        *self.at_start.lock_ok() = AtStart { id: id.clone(), title: title.clone(), before: self.open.get(&id) };
        self.on_youtube.store(youtube, Ordering::SeqCst);
        self.turn.fetch_add(1, Ordering::SeqCst);
        if id.is_empty() {
            if youtube {
                self.look_along(cfg, waker, None, true);
            }
            return;
        }
        *self.uses.lock_ok().entry(id.clone()).or_default() += 1;
        self.open.live(&id, &title, cfg.upload.account.trim());
        self.look_along(cfg, waker, Some(&id), true);
        let event = self.open.get(&id).unwrap_or_default();
        let elsewhere = event.away(&cfg.upload);
        let (me, auth, waker) = (self.clone(), self.auth(cfg), waker.clone());
        let _ = std::thread::Builder::new().name("youtube event".into()).spawn(move || {
            let cant = |why: &str| Some((format!("When you stop, end this YouTube event in YouTube Studio: Cutaway can't ({why})."), true));
            let Some(mut auth) = auth else {
                return me.tell(&waker, EventNews { id, say: cant("it's signed out of Google: sign in again in Record & stream › Upload"), ..Default::default() });
            };
            if elsewhere {
                return me.tell(&waker, EventNews { id, say: cant(AWAY), ..Default::default() });
            }
            match youtube_live::going_live(&mut auth, &id) {
                Ok(Stage::Over) => {
                    me.open.over(&id);
                    me.tell(&waker, EventNews { id, over: true, log: Some("The scheduled YouTube event was already over".into()), ..Default::default() });
                }
                Ok(Stage::Missing) => me.tell(&waker, EventNews { id, say: Some((cant_find(&event), true)), ..Default::default() }),
                Ok(_) => {}
                // (Out of reach for now: it's asked again at the end.)
                Err(e) if youtube_live::no_answer(&e) => eprintln!("YouTube event {id}: {e:#}"),
                Err(e) => me.tell(&waker, EventNews { id, say: cant(&format!("{e:#}")), ..Default::default() }),
            }
        });
    }

    /// You've stopped the stream, and it had been live on YouTube: end the
    /// event in the background. Only this show's: others that started along
    /// with it are looked for, and said.
    pub fn stopped(self: &Arc<Self>, cfg: &Config, waker: &Waker) {
        // (Held throughout: `busy` never finds it between the two.)
        let mut jobs = self.ending.lock_ok();
        let AtStart { id, title, .. } = self.off_air();
        self.look_along(cfg, waker, (!id.is_empty()).then_some(id.as_str()), false);
        if id.is_empty() {
            return;
        }
        // (Written down first: whatever happens now, it's not forgotten.)
        self.open.stopped(&id, &title, cfg.upload.account.trim());
        if let Some(event) = self.open.get(&id) {
            self.end(event, cfg, waker, false, true, &mut jobs);
        }
    }

    /// You've stopped the stream, and it never reached YouTube. An event that
    /// was still to be ended from before is ended after all; any other is
    /// back to how it was.
    pub fn never_arrived(self: &Arc<Self>, cfg: &Config, waker: &Waker) {
        let mut jobs = self.ending.lock_ok();
        let AtStart { id, title, before } = self.off_air();
        if id.is_empty() {
            return;
        }
        match before {
            Some(was) if !was.watched => {
                self.open.stopped(&id, &title, "");
                if let Some(event) = self.open.get(&id) {
                    self.end(event, cfg, waker, false, false, &mut jobs);
                }
            }
            Some(was) => self.open.put_back(was),
            None => self.open.watch(&id),
        }
    }

    /// The computer is shutting down in the middle of the show: nobody has
    /// stopped it, so it may go on. The event is left as it is, and the next
    /// start says so.
    pub fn cut_short(&self, been_on_youtube: bool) {
        let AtStart { id, before, .. } = self.off_air();
        if !id.is_empty() && !been_on_youtube {
            match before {
                Some(was) => self.open.put_back(was),
                None => self.open.watch(&id),
            }
        }
    }

    fn off_air(&self) -> AtStart {
        self.on_youtube.store(false, Ordering::SeqCst);
        self.turn.fetch_add(1, Ordering::SeqCst);
        std::mem::take(&mut *self.at_start.lock_ok())
    }

    /// YouTube starts every event waiting on a stream key, not only the
    /// show's own. Look for others that started along with it, `live` or once
    /// it has stopped, and say so. They're another show's, so nothing is done
    /// to them. (Nothing is asked of YouTube without any event.)
    fn look_along(self: &Arc<Self>, cfg: &Config, waker: &Waker, own: Option<&str>, live: bool) {
        let watched = || -> Vec<OpenEvent> { self.open.all().into_iter().filter(|e| e.watched && Some(e.id.as_str()) != own && !e.away(&cfg.upload)).collect() };
        if own.is_none() && watched().is_empty() {
            return;
        }
        let keys: Vec<String> = cfg.streaming.destinations.iter().filter(|d| d.enabled && d.service == crate::config::Service::Youtube && !d.key.trim().is_empty()).map(|d| d.key.trim().to_string()).collect();
        let unsure = |watched: &[OpenEvent], why: &str| -> Option<String> {
            let names: Vec<String> = watched.iter().map(|e| e.name()).collect();
            (!names.is_empty()).then(|| format!("Cutaway couldn't check whether {} started along with this show ({why}). Look in YouTube Studio, and end it there if it did.", names.join(" or ")))
        };
        let Some(mut auth) = self.auth(cfg) else {
            if let Some(text) = unsure(&watched(), SIGNED_OUT).filter(|_| !live) {
                self.tell(waker, EventNews { say: Some((text, true)), ..Default::default() });
            }
            return;
        };
        let (me, waker, own) = (self.clone(), waker.clone(), own.map(str::to_string));
        let (upload, turn) = (cfg.upload.clone(), self.turn.load(Ordering::SeqCst));
        let _ = std::thread::Builder::new().name("youtube events".into()).spawn(move || {
            let over = || me.turn.load(Ordering::SeqCst) != turn || me.closing.load(Ordering::SeqCst);
            let mut said: Vec<String> = Vec::new();
            let mut trouble = None;
            for wait in if live { &me.patience.along } else { &me.patience.along_after } {
                let until = Instant::now() + *wait;
                while Instant::now() < until && !over() {
                    std::thread::sleep(Duration::from_millis(50).min(*wait));
                }
                if over() {
                    return;
                }
                // (As they are now: some may have been made or ended since.)
                let all = me.open.all();
                let watched: Vec<OpenEvent> = all.iter().filter(|e| e.watched && Some(&e.id) != own.as_ref() && !e.away(&upload)).cloned().collect();
                let known: Vec<String> = all.iter().map(|e| e.id.clone()).chain(own.clone()).collect();
                let found = match youtube_live::along(&mut auth, &keys, &watched, &known) {
                    Ok(found) => found,
                    Err(e) => {
                        trouble = trouble.or(unsure(&watched, &format!("{e:#}")));
                        continue;
                    }
                };
                if over() {
                    return;
                }
                trouble = None;
                for id in &found.over {
                    if let Some(e) = watched.iter().find(|e| e.id == *id) {
                        me.over(id.clone(), e, &waker, false);
                    }
                }
                for (id, title) in found.on_air {
                    if said.contains(&id) {
                        continue;
                    }
                    // (One made elsewhere is remembered from now on.)
                    me.open.made(&id, &title, upload.account.trim());
                    me.open.told(&id, false);
                    let name = capital(&OpenEvent { title, ..Default::default() }.name());
                    let text = if live {
                        format!("{name} is on air too, with this show's picture: YouTube started both, as they use the same stream key. It isn't this show's, so Cutaway won't end it. When you've stopped, end it in YouTube Studio.")
                    } else {
                        format!("{name} started along with this show, as both use the same stream key, and it's still open. It isn't this show's, so Cutaway won't end it: end it in YouTube Studio, then schedule it again.")
                    };
                    me.tell(&waker, EventNews { id: id.clone(), say: Some((text, true)), ..Default::default() });
                    said.push(id);
                }
            }
            if let Some(text) = trouble.filter(|_| !live) {
                me.tell(&waker, EventNews { say: Some((text, true)), ..Default::default() });
            }
        });
    }

    /// Cutaway has started: the events left open last time. One whose show
    /// was stopped is ended, once it's sure that no other computer has it; one
    /// that was live when Cutaway closed unexpectedly, or that was only
    /// waiting, is looked at and said (the show may go on).
    pub fn left_open(self: &Arc<Self>, cfg: &Config, waker: &Waker) {
        let mut jobs = self.ending.lock_ok();
        for e in self.open.all() {
            self.end(e, cfg, waker, true, false, &mut jobs);
        }
    }

    /// End `event` in the background, or say why it can't be. `at_start`:
    /// Cutaway has just started. `just_now`: its show was on until now.
    fn end(self: &Arc<Self>, event: OpenEvent, cfg: &Config, waker: &Waker, at_start: bool, just_now: bool, jobs: &mut Vec<JoinHandle<()>>) {
        let (me, waker, uses, auth) = (self.clone(), waker.clone(), self.uses(&event.id), self.auth(cfg));
        let away = event.away(&cfg.upload).then(|| away(&event));
        let job = std::thread::Builder::new().name("youtube event".into()).spawn(move || {
            let id = event.id.clone();
            // (Said once at a start, not at every one.)
            let quiet = at_start && event.said_at_start;
            let again = || me.uses(&id) != uses;
            let say = |text: String, quiet: bool| {
                me.tell(&waker, EventNews { id: id.clone(), say: (!quiet).then_some((text, true)), ..Default::default() });
            };
            let trouble = |text: String| {
                if again() {
                    return;
                }
                me.open.told(&id, at_start);
                say(text, quiet);
            };
            // One that's only waiting, as far as anyone knows.
            let waiting = event.watched && !event.trouble;
            // On another account: YouTube isn't even asked.
            if let Some(text) = away {
                if !waiting {
                    me.open.told_away(&id);
                    say(text, at_start && event.said_away);
                }
                return;
            }
            if auth.is_none() && waiting {
                return;
            }
            let Some(mut auth) = auth else {
                return trouble(still_open(&event, SIGNED_OUT));
            };
            let now = || {
                if again() {
                    Meanwhile::LiveAgain
                } else if me.closing.load(Ordering::SeqCst) {
                    Meanwhile::Closing
                } else if me.on_youtube.load(Ordering::SeqCst) {
                    Meanwhile::OtherShow
                } else {
                    Meanwhile::Carry
                }
            };
            if !event.stopped {
                let name = capital(&event.name());
                return match youtube_live::stage_and_picture(&mut auth, &id) {
                    // (Somebody's showing it: nothing's wrong.)
                    Ok((Stage::OnAir, true)) if event.watched => {}
                    Ok((Stage::OnAir | Stage::Starting, _)) if event.watched => trouble(format!("{name} is open on YouTube. Cutaway can't tell whether its show is over, so it left it alone. If it's over, end it in YouTube Studio.")),
                    Ok((Stage::OnAir, true)) => trouble(format!("{name} is still open, and a picture is still arriving. If another computer has carried on with the show, end it there. If not, go live again to carry on with it, or end it in YouTube Studio.")),
                    Ok((Stage::OnAir | Stage::Starting, _)) => trouble(format!("{name} is still open: Cutaway closed while it was live. Go live again to carry on with it, or end it in YouTube Studio.")),
                    // (It never started, so it's still there for next time.)
                    Ok((Stage::Waiting, _)) if !again() => me.open.watch(&id),
                    Ok((Stage::Waiting, _)) => {}
                    Ok((Stage::Over, _)) => me.over(id, &event, &waker, false),
                    Ok((Stage::Missing, _)) => me.missing(id, &event, &waker, quiet || waiting, at_start),
                    Err(e) if waiting => eprintln!("YouTube event {id}: {e:#}"),
                    Err(e) => trouble(format!("{name} may still be open, and Cutaway couldn't check: {e:#}. If it is, end it in YouTube Studio.")),
                };
            }
            let stuck = std::cell::Cell::new(false);
            let r = youtube_live::end_event(&mut auth, &id, !just_now, &me.patience, &now, &mut |why| {
                stuck.set(true);
                let name = capital(&event.name());
                trouble(match why {
                    Stuck::NoAnswer(e) => format!("{name} is still open: {e:#}. Cutaway keeps trying to end it until you quit. You can also end it in YouTube Studio."),
                    Stuck::OtherShow => format!("{name} is still open, and the show that's on now is on its page too: both use the same stream key. Cutaway ends it once you've stopped."),
                });
            });
            match r {
                Ok(Ended::Over) => me.over(id, &event, &waker, stuck.get() || event.trouble),
                // (Another show on the same stream key could still start it.)
                Ok(Ended::NotStarted) if !again() => me.open.watch(&id),
                Ok(Ended::NotStarted | Ended::LeftOpen) => {}
                Ok(Ended::Elsewhere) if again() => {}
                Ok(Ended::Elsewhere) => {
                    me.open.watch(&id);
                    me.open.told(&id, false);
                    say(format!("{} is still open, and a picture is still arriving, maybe from another computer. So Cutaway left it alone. When its show is over, end it there or in YouTube Studio.", capital(&event.name())), false);
                }
                Ok(Ended::Missing) => me.missing(id, &event, &waker, quiet, at_start),
                // (Closing, and still no internet: that's been said.)
                Err(e) if stuck.get() && youtube_live::no_answer(&e) => {}
                Err(e) => trouble(still_open(&event, &format!("{e:#}"))),
            }
        });
        jobs.retain(|j| !j.is_finished());
        jobs.extend(job);
    }

    /// It's over. `said`: they've been told it was still open.
    fn over(&self, id: String, event: &OpenEvent, waker: &Waker, said: bool) {
        self.open.over(&id);
        let text = format!("{} has ended", capital(&event.name()));
        self.tell(waker, EventNews { id, over: true, say: said.then(|| (text.clone(), false)), log: Some(text) });
    }

    /// YouTube doesn't know it: deleted, or on another channel (one Google
    /// account can have several). Said, and kept for a while in case.
    fn missing(&self, id: String, event: &OpenEvent, waker: &Waker, quiet: bool, at_start: bool) {
        if event.given_up() {
            self.open.over(&id);
        } else if !event.watched || event.trouble {
            self.open.told(&id, at_start);
        }
        self.tell(waker, EventNews { id, say: (!quiet).then(|| (cant_find(event), true)), ..Default::default() });
    }

    /// Cutaway is closing: an event is still ended, without waiting long.
    pub fn closing(&self) {
        self.closing.store(true, Ordering::SeqCst);
    }

    /// An event is still to be ended, or will be once the stream stops.
    pub fn busy(&self) -> bool {
        let jobs = self.ending.lock_ok();
        !self.at_start.lock_ok().id.is_empty() || jobs.iter().any(|j| !j.is_finished())
    }

    /// The show that's on has an event.
    pub fn on_show(&self) -> bool {
        !self.at_start.lock_ok().id.is_empty()
    }

    /// Closing: what may still be open on YouTube, of the shows that were on.
    pub fn left_on_air(&self) -> Option<String> {
        let names: Vec<String> = self.open.all().iter().filter(|e| e.stopped || (e.trouble && self.uses(&e.id) > 0)).map(|e| e.name()).collect();
        (!names.is_empty()).then(|| names.join(" and "))
    }

    /// Wait for the event to be ended, up to `most`. Whether that's done.
    pub fn wait_ended(&self, most: Duration) -> bool {
        let until = Instant::now() + most;
        let jobs = std::mem::take(&mut *self.ending.lock_ok());
        while Instant::now() < until && jobs.iter().any(|j| !j.is_finished()) {
            std::thread::sleep(Duration::from_millis(20));
        }
        jobs.iter().all(|j| j.is_finished())
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::config::{Service, StreamDestination};
    use crate::net::youtube_live::tests::{changes, channel, ends, fake_channel, fake_event, quick};

    pub fn show(service: Service) -> Config {
        let mut c = Config::default();
        c.upload.client_id = "id".into();
        c.upload.client_secret = "secret".into();
        c.upload.refresh_token = "r1".into();
        c.schedule.title = "Show 12".into();
        c.schedule.youtube_id = "ev1".into();
        c.streaming.destinations.push(StreamDestination { service, key: "k".into(), ..Default::default() });
        c
    }

    /// Asks the pretend YouTube on `port` (nobody there: a port from `nobody`).
    pub fn event(port: u16, open: OpenEvents, patience: Patience) -> Arc<YoutubeEvent> {
        let base = format!("http://127.0.0.1:{port}");
        let ep = Endpoints { token: format!("{base}/token"), youtube_api: format!("{base}/yt"), ..Default::default() };
        Arc::new(YoutubeEvent { patience, ep, open, ..Default::default() })
    }

    pub fn nobody() -> u16 {
        crate::util::free_tcp_port()
    }

    fn waker() -> Waker {
        Arc::new(|| {})
    }

    /// Until something has been said (a slow machine may take a while).
    fn said(e: &YoutubeEvent) -> String {
        let until = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some((text, _)) = e.take_news().into_iter().find_map(|n| n.say) {
                return text;
            }
            assert!(Instant::now() < until, "nothing said");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Everything said until something has `want` in it.
    fn said_all(e: &YoutubeEvent, want: &str) -> String {
        let until = Instant::now() + Duration::from_secs(60);
        let mut all = String::new();
        loop {
            for (text, _) in e.take_news().into_iter().filter_map(|n| n.say) {
                all += &text;
                all.push('\n');
            }
            if all.contains(want) {
                return all;
            }
            assert!(Instant::now() < until, "nothing said about {want:?}: {all}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    const LONG: Duration = Duration::from_secs(60);

    /// Stop, and the event is ended and known to be over: the page offers the
    /// next one. Another scheduled while live isn't mistaken for it.
    #[test]
    fn stopping_ends_the_event() {
        let (port, log, _) = fake_event(serde_json::json!({"items": []}), &["live"]);
        let open = OpenEvents::default();
        let e = event(port, open.clone(), quick());
        let mut cfg = show(Service::Youtube);
        e.going_live(&cfg, &waker());
        assert_eq!((e.busy(), open.all().len()), (true, 1), "a crash now isn't forgotten");
        // "Schedule the next one", pressed during the show.
        cfg.schedule.forget_event();
        e.stopped(&cfg, &waker());
        e.wait_ended(LONG);
        assert_eq!(ends(&log), 1);
        assert_eq!(e.take_news(), [EventNews { id: "ev1".into(), over: true, say: None, log: Some("The YouTube event \"Show 12\" has ended".into()) }]);
        assert!(!e.busy() && open.all().is_empty());
    }

    /// Quitting: an event that couldn't be ended is named before the window
    /// goes. One that has ended isn't, nor another show's.
    #[test]
    fn what_may_still_be_open_is_known_at_quitting() {
        for (answers, picture, left) in [(false, "inactive", true), (true, "active", true), (true, "inactive", false)] {
            let (port, log, _) = fake_channel(serde_json::json!({"items": []}), &["live"], channel(&[picture], &[]));
            let open = OpenEvents::default();
            open.made("sun", "Sunday", "");
            open.told("sun", false);
            let e = event(if answers { port } else { nobody() }, open, Patience { lag: Duration::from_millis(60), ..quick() });
            let cfg = show(Service::Youtube);
            assert!(!e.on_show() && e.left_on_air().is_none());
            e.going_live(&cfg, &waker());
            assert!(e.on_show());
            e.stopped(&cfg, &waker());
            assert!(!e.on_show());
            e.closing();
            assert!(e.wait_ended(LONG));
            assert_eq!(e.left_on_air(), left.then(|| "the YouTube event \"Show 12\"".into()), "{answers} {picture}");
            assert_eq!(ends(&log), !left as usize);
        }
        // One from last time, with Cutaway closed again before it could be
        // sure nobody else has it: nothing went wrong, and it's still open.
        let (port, log, _) = fake_event(serde_json::json!({"items": []}), &["live"]);
        let open = OpenEvents::default();
        open.stopped("ev1", "Show 12", "");
        let e = event(port, open, Patience { quiet: Duration::from_secs(600), ..quick() });
        e.left_open(&show(Service::Youtube), &waker());
        e.closing();
        assert!(e.wait_ended(LONG));
        assert!(e.left_on_air().is_some() && ends(&log) == 0 && e.take_news().is_empty());
    }

    /// Live again within moments: the event carries on.
    #[test]
    fn going_live_again_keeps_the_event() {
        let (port, log, _) = fake_event(serde_json::json!({"items": []}), &["live"]);
        let open = OpenEvents::default();
        let e = event(port, open.clone(), Patience { first: Duration::from_secs(600), ..quick() });
        let cfg = show(Service::Youtube);
        e.going_live(&cfg, &waker());
        e.stopped(&cfg, &waker());
        e.going_live(&cfg, &waker());
        e.wait_ended(LONG);
        assert_eq!((ends(&log), e.take_news()), (0, vec![]));
        assert!(open.get("ev1").is_some_and(|e| !e.stopped && !e.trouble), "live, as if never stopped");
    }

    /// Live again, but not with this event (to Twitch only, or to another
    /// event): it's still ended, as was promised.
    #[test]
    fn going_live_elsewhere_still_ends_the_last_event() {
        for (service, id) in [(Service::Twitch, "ev1"), (Service::Youtube, "ev2")] {
            let (port, log, _) = fake_event(serde_json::json!({"items": []}), &["busy", "live"]);
            let e = event(port, OpenEvents::default(), Patience { first: Duration::ZERO, again: vec![Duration::from_millis(300)], ..quick() });
            let mut cfg = show(Service::Youtube);
            *e.at_start.lock_ok() = AtStart { id: "ev1".into(), title: "Show 12".into(), before: None };
            e.stopped(&cfg, &waker());
            assert!(said(&e).contains("keeps trying"));
            cfg.streaming.destinations[0].service = service;
            cfg.schedule.youtube_id = id.into();
            e.going_live(&cfg, &waker());
            e.wait_ended(LONG);
            assert_eq!(ends(&log), 1, "{service:?} {id}");
        }
    }

    /// Signed out, Cutaway can't end it: said when going live, while there's
    /// time to do something about it, and again at the end. A stream that
    /// doesn't go to YouTube says nothing.
    #[test]
    fn says_when_it_cant_end_the_event() {
        let open = OpenEvents::default();
        let e = event(1, open.clone(), quick());
        let mut cfg = show(Service::Twitch);
        cfg.upload.refresh_token.clear();
        e.going_live(&cfg, &waker());
        assert!(!e.busy() && open.all().is_empty());
        cfg.streaming.destinations[0].service = Service::Youtube;
        e.going_live(&cfg, &waker());
        let first = said(&e);
        e.stopped(&cfg, &waker());
        for text in [first, said(&e)] {
            assert!(text.contains("YouTube Studio") && text.contains("signed out"), "{text}");
        }
        e.wait_ended(LONG);
        assert!(open.all()[0].trouble, "kept");
    }

    /// Signed in to another account, YouTube shows no such event: that's not
    /// "it has ended", and the event isn't marked finished.
    #[test]
    fn an_event_on_another_account_hasnt_ended() {
        let (port, _, _) = fake_event(serde_json::json!({"items": []}), &["gone"]);
        let e = event(port, OpenEvents::default(), quick());
        let cfg = show(Service::Youtube);
        let studio = |text: String| assert!(text.contains("can't find") && text.contains("YouTube Studio"), "{text}");
        e.going_live(&cfg, &waker());
        studio(said(&e));
        e.stopped(&cfg, &waker());
        e.wait_ended(LONG);
        let news = e.take_news();
        assert!(news.iter().all(|n| !n.over && n.log.is_none()), "{news:?}");
        studio(news[0].say.clone().unwrap().0);
        assert!(e.open.get("ev1").is_some_and(|e| e.stopped), "and it isn't forgotten");
    }

    /// Cutaway closed offline with an event still open: the next start ends
    /// it, or says it's still open, once.
    #[test]
    fn an_event_left_open_is_dealt_with_at_the_next_start() {
        let dir = std::env::temp_dir().join(format!("cutaway-left-open-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("youtube-events.json");
        let cfg = show(Service::Youtube);
        // Stopped offline, and closed: nobody waits for the internet, and
        // nobody sees what's said.
        let e = event(nobody(), OpenEvents::load(file.clone()), Patience { again: vec![Duration::from_secs(600)], ..quick() });
        e.going_live(&cfg, &waker());
        e.stopped(&cfg, &waker());
        e.closing();
        e.wait_ended(LONG);
        assert!(!e.busy());
        // Still offline at the next start: said, and what to do.
        for says in [true, false] {
            let e = event(nobody(), OpenEvents::load(file.clone()), quick());
            e.left_open(&cfg, &waker());
            if says {
                let text = said(&e);
                assert!(text.contains("Show 12") && text.contains("still open") && text.contains("YouTube Studio"), "{text}");
            }
            e.closing();
            e.wait_ended(LONG);
            assert!(e.take_news().iter().all(|n| n.say.is_none()), "said once, not at every start");
        }
        // Back on the internet: ended, and said.
        let (port, log, _) = fake_event(serde_json::json!({"items": []}), &["live"]);
        let e = event(port, OpenEvents::load(file.clone()), quick());
        e.left_open(&cfg, &waker());
        e.wait_ended(LONG);
        assert_eq!(ends(&log), 1);
        assert_eq!(e.take_news()[0].say, Some(("The YouTube event \"Show 12\" has ended".into(), false)));
        assert!(!file.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Cutaway closed unexpectedly while live: the show may go on, so the
    /// next start only says the event is open. One that's over is let go.
    #[test]
    fn after_a_crash_the_event_is_said_not_ended() {
        for (life, picture, says, kept) in [("live", "inactive", "Cutaway closed while it was live", true), ("live", "active", "another computer", true), ("complete", "inactive", "", false), ("ready", "inactive", "", true), ("gone", "inactive", "can't find", true)] {
            let (port, log, _) = fake_channel(serde_json::json!({"items": []}), &[life], channel(&[picture], &[]));
            let open = OpenEvents::default();
            open.live("ev1", "Show 12", "");
            let e = event(port, open.clone(), quick());
            e.left_open(&show(Service::Youtube), &waker());
            e.wait_ended(LONG);
            assert_eq!((changes(&log).len(), open.all().len()), (0, kept as usize), "{life}");
            let said: Vec<(String, bool)> = e.take_news().into_iter().filter_map(|n| n.say).collect();
            assert_eq!(said.len(), !says.is_empty() as usize, "{life}: {said:?}");
            assert!(said.iter().all(|(t, problem)| *problem && t.contains(says) && t.contains("YouTube Studio")), "{life}: {said:?}");
        }
    }

    /// Until `what` is so (a slow machine may take a while).
    fn until(what: &str, so: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(60);
        while !so() {
            assert!(Instant::now() < end, "never: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Friday's and Sunday's events share a stream key, so YouTube starts
    /// both. Friday's is ended at Stop. Sunday's isn't touched, and it's said
    /// in red, by name: during the show, after it, and at the next start.
    #[test]
    fn another_event_that_starts_along_is_named_and_left_alone() {
        let on = channel(&["active"], &[("sun", "live")]);
        let (port, log, _) = fake_channel(serde_json::json!({"items": []}), &["live"], on.clone());
        let open = OpenEvents::default();
        open.made("sun", "Sunday", "");
        let e = event(port, open.clone(), quick());
        let cfg = show(Service::Youtube);
        e.going_live(&cfg, &waker());
        let text = said(&e);
        assert!(text.contains("\"Sunday\" is on air too") && text.contains("YouTube Studio"), "{text}");
        *on.picture.lock_ok() = vec!["inactive".into()];
        e.stopped(&cfg, &waker());
        let text = said(&e);
        assert!(text.contains("\"Sunday\" started along with this show") && text.contains("YouTube Studio"), "{text}");
        e.wait_ended(LONG);
        assert_eq!(changes(&log).iter().filter(|c| c.contains("transition")).collect::<Vec<_>>(), ["POST /yt/liveBroadcasts/transition?broadcastStatus=complete&id=ev1&part=id,status"]);
        assert!(!changes(&log).iter().any(|c| c.contains("sun")));
        let left = open.get("sun").unwrap();
        assert!(left.trouble && left.watched && !left.stopped, "the page goes on saying it");
        // The next start says it too, and still leaves it alone.
        let e = event(port, open.clone(), quick());
        e.left_open(&cfg, &waker());
        assert!(said(&e).contains("\"Sunday\" is open on YouTube"));
        e.wait_ended(LONG);
        assert!(!changes(&log).iter().any(|c| c.contains("sun")));
        // Ended in YouTube Studio: off the list.
        on.others.lock_ok()[0].1 = "complete".into();
        e.left_open(&cfg, &waker());
        e.wait_ended(LONG);
        assert!(open.all().is_empty() && e.take_news().iter().all(|n| n.say.is_none()));
    }

    /// The same for a show with no event of its own, and for an event made
    /// somewhere else (YouTube Studio, another computer).
    #[test]
    fn events_from_anywhere_are_noticed() {
        for own in [true, false] {
            let on = channel(&["inactive"], &[("sun", "live")]);
            let (port, log, _) = fake_channel(serde_json::json!({"items": []}), &["complete"], on);
            let open = OpenEvents::default();
            let mut cfg = show(Service::Youtube);
            if !own {
                cfg.schedule.youtube_id.clear();
                open.made("sun", "Title of sun", "");
            }
            let e = event(port, open.clone(), quick());
            e.on_youtube.store(true, Ordering::SeqCst);
            e.at_start.lock_ok().id = cfg.schedule.youtube_id.clone();
            e.stopped(&cfg, &waker());
            assert!(said(&e).contains("\"Title of sun\" started along"), "{own}");
            e.wait_ended(LONG);
            assert!(changes(&log).is_empty(), "{:?}", changes(&log));
            assert!(open.get("sun").is_some_and(|e| e.trouble && e.watched));
        }
    }

    /// Another event on another stream key, or still waiting, is nobody's
    /// trouble. If YouTube can't be asked, that's said once it's over.
    #[test]
    fn only_events_on_the_same_key_are_named() {
        for (key, life, port_is, says) in [("other", "live", true, None), ("k", "ready", true, None), ("k", "live", false, Some("couldn't check whether the YouTube event \"Sunday\""))] {
            let (port, log, _) = fake_channel(serde_json::json!({"items": []}), &["complete"], channel(&["inactive"], &[("sun", life)]));
            let open = OpenEvents::default();
            open.made("sun", "Sunday", "");
            let e = event(if port_is { port } else { nobody() }, open.clone(), quick());
            let mut cfg = show(Service::Youtube);
            cfg.schedule.youtube_id.clear();
            cfg.streaming.destinations[0].key = key.into();
            e.stopped(&cfg, &waker());
            match says {
                Some(says) => assert!(said(&e).contains(says)),
                None => {
                    until("three looks", || log.lock_ok().iter().filter(|r| r.1.contains("broadcastStatus=active")).count() == 3);
                    assert!(e.take_news().is_empty(), "{key} {life}");
                }
            }
            assert!(changes(&log).is_empty() && open.get("sun").is_some_and(|e| !e.stopped));
        }
    }

    /// Without scheduled events, going live and stopping ask nothing of
    /// YouTube, signed in or not, and quitting waits for nothing.
    #[test]
    fn without_an_event_youtube_is_never_asked() {
        let (port, log, _) = fake_event(serde_json::json!({"items": []}), &["live"]);
        for (token, arrived) in [("r1", true), ("", true), ("r1", false)] {
            let mut cfg = show(Service::Youtube);
            cfg.schedule = Default::default();
            cfg.upload.refresh_token = token.into();
            let open = OpenEvents::default();
            let e = event(port, open.clone(), quick());
            e.left_open(&cfg, &waker());
            e.going_live(&cfg, &waker());
            assert!(!e.busy() && !e.on_show());
            if arrived {
                e.stopped(&cfg, &waker());
            } else {
                e.never_arrived(&cfg, &waker());
            }
            assert!(!e.busy() && e.ending.lock_ok().is_empty() && open.all().is_empty() && e.take_news().is_empty() && e.left_on_air().is_none());
            // (Nothing else holds on to it: no thread was started.)
            assert_eq!(Arc::strong_count(&e), 1);
        }
        assert!(log.lock_ok().is_empty());
    }

    /// Stopped offline, live again without ever getting through, stopped: the
    /// event from before is still ended once the internet is back.
    #[test]
    fn going_live_again_in_vain_doesnt_lose_the_event() {
        let cfg = show(Service::Youtube);
        let open = OpenEvents::default();
        let e = event(nobody(), open.clone(), quick());
        e.going_live(&cfg, &waker());
        e.stopped(&cfg, &waker());
        assert!(said(&e).contains("keeps trying"));
        e.going_live(&cfg, &waker());
        e.wait_ended(LONG);
        assert!(open.get("ev1").is_some_and(|e| !e.stopped));
        e.never_arrived(&cfg, &waker());
        assert!(e.busy() && open.get("ev1").is_some_and(|e| e.stopped));
        e.closing();
        e.wait_ended(LONG);
        // Another run of Cutaway, with the internet back.
        let (port, log, _) = fake_event(serde_json::json!({"items": []}), &["live"]);
        let e = event(port, open.clone(), quick());
        e.going_live(&cfg, &waker());
        e.never_arrived(&cfg, &waker());
        e.wait_ended(LONG);
        assert_eq!((ends(&log), open.all().len()), (1, 0));
    }

    /// Never through, and it hadn't been live before: this computer never put
    /// it on air, so it isn't called open.
    #[test]
    fn an_event_that_never_went_live_isnt_called_open() {
        let (port, log, _) = fake_event(serde_json::json!({"items": []}), &["ready"]);
        let cfg = show(Service::Youtube);
        for made in [true, false] {
            let open = OpenEvents::default();
            if made {
                open.made("ev1", "Show 12", "");
            }
            let e = event(port, open.clone(), quick());
            e.going_live(&cfg, &waker());
            assert!(open.get("ev1").is_some_and(|e| !e.watched));
            e.never_arrived(&cfg, &waker());
            assert!(!e.busy() && open.get("ev1").is_some_and(|e| e.watched && !e.stopped && !e.trouble));
            // Offline at the next start: nothing to say.
            let e = event(nobody(), open, quick());
            e.left_open(&cfg, &waker());
            e.wait_ended(LONG);
            assert!(e.take_news().is_empty());
        }
        assert_eq!(ends(&log), 0);
    }

    /// The show is on from another computer: a retry here, or the next start
    /// here, leaves it on air and says so.
    #[test]
    fn a_show_carried_on_elsewhere_is_left_on_air() {
        for next_start in [true, false] {
            let (port, log, _) = fake_channel(serde_json::json!({"items": []}), if next_start { &["live"] } else { &["busy", "live"] }, channel(&["active"], &[]));
            let open = OpenEvents::default();
            let e = event(port, open.clone(), Patience { lag: Duration::ZERO, ..quick() });
            let cfg = show(Service::Youtube);
            if next_start {
                open.stopped("ev1", "Show 12", "");
                e.left_open(&cfg, &waker());
            } else {
                e.at_start.lock_ok().id = "ev1".into();
                e.stopped(&cfg, &waker());
            }
            // (On a slow machine both things said can come in one look: all of it, then.)
            let text = said_all(&e, "left it alone");
            assert!(next_start || text.contains("keeps trying"), "{text}");
            assert!(text.contains("left it alone") && text.contains("another computer"), "{text}");
            e.wait_ended(LONG);
            assert!(open.get("ev1").is_some_and(|e| e.watched && !e.stopped));
            assert!(changes(&log).is_empty());
        }
    }

    /// Windows restarts in the middle of the show: nobody stopped it, so the
    /// next start only says it's still open.
    #[test]
    fn a_shutdown_mid_show_isnt_a_stop() {
        let (port, log, _) = fake_event(serde_json::json!({"items": []}), &["live"]);
        let cfg = show(Service::Youtube);
        let open = OpenEvents::default();
        let e = event(port, open.clone(), quick());
        e.going_live(&cfg, &waker());
        e.cut_short(true);
        assert!(!e.busy() && open.get("ev1").is_some_and(|e| !e.stopped && !e.watched));
        let e = event(port, open.clone(), quick());
        e.left_open(&cfg, &waker());
        assert!(said(&e).contains("Go live again to carry on"));
        e.wait_ended(LONG);
        assert_eq!((ends(&log), open.all().len()), (0, 1));
        // Stopped before, live again in vain, then the shutdown: still to be
        // ended, as before.
        open.stopped("ev1", "", "");
        e.going_live(&cfg, &waker());
        e.cut_short(false);
        assert!(open.get("ev1").is_some_and(|e| e.stopped));
    }

    /// Another show is open, signed in to another channel: the event is kept
    /// for its own, YouTube isn't asked, and a start with the right one ends it.
    #[test]
    fn an_event_waits_for_its_own_account() {
        let (port, log, _) = fake_event(serde_json::json!({"items": []}), &["live"]);
        let mut club = show(Service::Youtube);
        club.upload.account = "club@example.com".into();
        let mut mine = club.clone();
        mine.upload.account = "me@example.com".into();
        let open = OpenEvents::default();
        open.live("ev1", "Show 12", "club@example.com");
        open.stopped("ev1", "", "");
        for says in [true, false] {
            let e = event(port, open.clone(), quick());
            e.left_open(&mine, &waker());
            e.wait_ended(LONG);
            let said: Vec<String> = e.take_news().into_iter().filter_map(|n| n.say).map(|(t, _)| t).collect();
            assert_eq!(said.len(), says as usize, "once");
            assert!(said.iter().all(|t| t.contains("another Google account") && t.contains("YouTube Studio") && !t.contains("@")), "{said:?}");
        }
        // Live to it, and stopped, signed in to the wrong one: the same.
        let e = event(port, open.clone(), quick());
        e.going_live(&mine, &waker());
        assert!(said(&e).contains("another Google account"));
        e.stopped(&mine, &waker());
        assert!(said(&e).contains("another Google account"));
        e.wait_ended(LONG);
        assert!(!log.lock_ok().iter().any(|r| r.1.contains("id=ev1")), "YouTube wasn't asked about it: {:?}", log.lock_ok());
        let e = event(port, open.clone(), quick());
        e.left_open(&club, &waker());
        e.wait_ended(LONG);
        assert_eq!((ends(&log), open.all().len()), (1, 0));
    }

    /// Stuck on its way to being live: said, and kept for the next start.
    #[test]
    fn an_event_stuck_starting_is_said() {
        let (port, log, _) = fake_event(serde_json::json!({"items": []}), &["liveStarting"]);
        let open = OpenEvents::default();
        let e = event(port, open.clone(), quick());
        let cfg = show(Service::Youtube);
        e.at_start.lock_ok().id = "ev1".into();
        e.stopped(&cfg, &waker());
        let text = said(&e);
        assert!(text.contains("still starting it") && text.contains("YouTube Studio"), "{text}");
        e.wait_ended(LONG);
        assert!(changes(&log).is_empty() && open.get("ev1").is_some_and(|e| e.stopped));
    }
}
