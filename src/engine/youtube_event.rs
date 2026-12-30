//! The scheduled YouTube event while its show is live: Cutaway ends it when
//! you stop (YouTube, told to do that by itself, takes a dropped connection
//! for the end of the show). The window keeps this, not the engine, so an
//! event still waiting to be ended isn't lost when the engine starts again
//! (another show, another size).

use super::Waker;
use crate::config::Config;
use crate::net::google::{Auth, Client, Endpoints};
use crate::net::open_events::{OpenEvent, OpenEvents};
use crate::net::youtube_live::{self, Ended, Meanwhile, Patience, Stage, IN_STUDIO};
use crate::util::LockExt;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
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
    /// The event there was at Go live (another may be scheduled meanwhile),
    /// and what it's called.
    at_start: Mutex<(String, String)>,
    closing: AtomicBool,
    ending: Mutex<Vec<JoinHandle<()>>>,
    news: Mutex<Vec<EventNews>>,
    /// The ones that may still be open, kept for the next start.
    open: OpenEvents,
    patience: Patience,
    ep: Endpoints,
}

/// Still open on YouTube, and why.
fn still_open(e: &OpenEvent, why: &str) -> String {
    format!("{} is still open: {why}. {IN_STUDIO}.", capital(&e.name()))
}

fn cant_find(e: &OpenEvent) -> String {
    format!("Cutaway can't find {} on the account it's signed in to. If it's still open, end it in YouTube Studio.", e.name())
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
        *self.at_start.lock_ok() = (id.clone(), s.event_title().to_string());
        if id.is_empty() {
            return;
        }
        *self.uses.lock_ok().entry(id.clone()).or_default() += 1;
        self.open.live(&id, s.event_title());
        let (me, auth, waker) = (self.clone(), self.auth(cfg), waker.clone());
        let event = OpenEvent { id: id.clone(), title: s.event_title().into(), ..Default::default() };
        let _ = std::thread::Builder::new().name("youtube event".into()).spawn(move || {
            let cant = |why: &str| Some((format!("When you stop, end this YouTube event in YouTube Studio: Cutaway can't ({why})."), true));
            let Some(mut auth) = auth else {
                return me.tell(&waker, EventNews { id, say: cant("it's signed out of Google: sign in again in Record & stream › Upload"), ..Default::default() });
            };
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

    /// The stream has stopped, and it had been live on YouTube: end the event
    /// in the background.
    pub fn stopped(self: &Arc<Self>, cfg: &Config, waker: &Waker) {
        // (Held throughout: `busy` never finds it between the two.)
        let mut jobs = self.ending.lock_ok();
        let mut ids = vec![std::mem::take(&mut *self.at_start.lock_ok())];
        let s = &cfg.schedule;
        if !s.youtube_done && ids[0].0 != s.youtube_id {
            ids.push((s.youtube_id.clone(), s.event_title().to_string()));
        }
        for (id, title) in ids.into_iter().filter(|(id, _)| !id.is_empty()) {
            // (Written down first: whatever happens now, it's not forgotten.)
            self.open.stopped(&id, &title);
            self.end(OpenEvent { id, title, stopped: true, ..Default::default() }, self.auth(cfg), waker, false, &mut jobs);
        }
    }

    /// The stream has stopped without ever reaching YouTube: nothing to end.
    pub fn never_arrived(&self) {
        *self.at_start.lock_ok() = Default::default();
    }

    /// Cutaway has started: the events left open last time. One whose show
    /// was stopped is ended now; one that was live when Cutaway closed
    /// unexpectedly is only said (the show may go on).
    pub fn left_open(self: &Arc<Self>, cfg: &Config, waker: &Waker) {
        let mut jobs = self.ending.lock_ok();
        for e in self.open.all() {
            self.end(e, self.auth(cfg), waker, true, &mut jobs);
        }
    }

    /// End `event` in the background, or say why it can't be. `at_start`:
    /// it's from last time.
    fn end(self: &Arc<Self>, event: OpenEvent, auth: Option<Auth>, waker: &Waker, at_start: bool, jobs: &mut Vec<JoinHandle<()>>) {
        let (me, waker, uses) = (self.clone(), waker.clone(), self.uses(&event.id));
        let job = std::thread::Builder::new().name("youtube event".into()).spawn(move || {
            let id = event.id.clone();
            // (Said once at a start, not at every one.)
            let quiet = at_start && event.said_at_start;
            let again = || me.uses(&id) != uses;
            let trouble = |text: String| {
                if again() {
                    return;
                }
                me.open.told(&id, at_start);
                me.tell(&waker, EventNews { id: id.clone(), say: (!quiet).then_some((text, true)), ..Default::default() });
            };
            let Some(mut auth) = auth else {
                return trouble(still_open(&event, SIGNED_OUT));
            };
            let now = || {
                if again() {
                    Meanwhile::LiveAgain
                } else if me.closing.load(Ordering::SeqCst) {
                    Meanwhile::Closing
                } else {
                    Meanwhile::Carry
                }
            };
            if !event.stopped {
                return match youtube_live::stage_of(&mut auth, &id) {
                    Ok(Stage::OnAir | Stage::Starting) => trouble(format!("{} is still open: Cutaway closed while it was live. Go live again to carry on with it, or end it in YouTube Studio.", capital(&event.name()))),
                    // (It never started, so it's still there for next time.)
                    Ok(Stage::Waiting) if !again() => me.open.over(&id),
                    Ok(Stage::Over) => me.over(id, &event, &waker, false),
                    Ok(Stage::Missing) => me.missing(id, &event, &waker),
                    Ok(Stage::Waiting) => {}
                    Err(e) => trouble(format!("{} may still be open, and Cutaway couldn't check: {e:#}. If it is, end it in YouTube Studio.", capital(&event.name()))),
                };
            }
            let stuck = std::cell::Cell::new(false);
            let r = youtube_live::end_event(&mut auth, &id, &me.patience, &now, &mut |e| {
                stuck.set(true);
                trouble(format!("{} is still open: {e:#}. Cutaway keeps trying to end it until you quit. You can also end it in YouTube Studio.", capital(&event.name())));
            });
            match r {
                Ok(Ended::Over) => me.over(id, &event, &waker, stuck.get() || event.trouble),
                Ok(Ended::NotStarted) => me.open.over(&id),
                Ok(Ended::LeftOpen) => {}
                Ok(Ended::Missing) => me.missing(id, &event, &waker),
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

    /// Not on this account: nothing more Cutaway can do, once that's been
    /// said. (Closing, nobody sees it: said at the next start.)
    fn missing(&self, id: String, event: &OpenEvent, waker: &Waker) {
        if !self.closing.load(Ordering::SeqCst) {
            self.open.over(&id);
        }
        self.tell(waker, EventNews { id, say: Some((cant_find(event), true)), ..Default::default() });
    }

    /// Cutaway is closing: an event is still ended, without waiting long.
    pub fn closing(&self) {
        self.closing.store(true, Ordering::SeqCst);
    }

    /// An event is still to be ended, or will be once the stream stops.
    pub fn busy(&self) -> bool {
        let jobs = self.ending.lock_ok();
        !self.at_start.lock_ok().0.is_empty() || jobs.iter().any(|j| !j.is_finished())
    }

    /// Wait for the event to be ended, up to `most`.
    pub fn wait_ended(&self, most: Duration) {
        let until = Instant::now() + most;
        let jobs = std::mem::take(&mut *self.ending.lock_ok());
        while Instant::now() < until && jobs.iter().any(|j| !j.is_finished()) {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::config::{Service, StreamDestination};
    use crate::net::youtube_live::tests::{ends, fake_event, quick};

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
        assert_eq!(open.all(), [OpenEvent { id: "ev1".into(), title: "Show 12".into(), ..Default::default() }]);
    }

    /// Live again, but not with this event (to Twitch only, or to another
    /// event): it's still ended, as was promised.
    #[test]
    fn going_live_elsewhere_still_ends_the_last_event() {
        for (service, id) in [(Service::Twitch, "ev1"), (Service::Youtube, "ev2")] {
            let (port, log, _) = fake_event(serde_json::json!({"items": []}), &["busy", "live"]);
            let e = event(port, OpenEvents::default(), Patience { first: Duration::ZERO, again: vec![Duration::from_millis(300)], ..quick() });
            let mut cfg = show(Service::Youtube);
            *e.at_start.lock_ok() = ("ev1".into(), "Show 12".into());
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
        for (life, says, kept) in [("live", true, true), ("complete", false, false), ("ready", false, false), ("gone", true, false)] {
            let (port, log, _) = fake_event(serde_json::json!({"items": []}), &[life]);
            let open = OpenEvents::default();
            open.live("ev1", "Show 12");
            let e = event(port, open.clone(), quick());
            e.left_open(&show(Service::Youtube), &waker());
            e.wait_ended(LONG);
            assert_eq!((ends(&log), open.all().len()), (0, kept as usize), "{life}");
            let news = e.take_news();
            assert_eq!(news.iter().any(|n| n.say.as_ref().is_some_and(|(t, p)| *p && t.contains("YouTube Studio"))), says, "{life}: {news:?}");
        }
    }
}
