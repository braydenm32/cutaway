//! The scheduled YouTube event while its show is live: Cutaway ends it when
//! you stop (YouTube, told to do that by itself, takes a dropped connection
//! for the end of the show).

use super::{LogLevel, Status, Waker};
use crate::config::Config;
use crate::net::google::{Auth, Client, Endpoints};
use crate::net::youtube_live::{self, Ended, Meanwhile, Patience};
use crate::util::LockExt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// What became of an event, for the desk.
#[derive(Debug, Clone, PartialEq)]
pub struct EventNews {
    pub id: String,
    /// It's over: the page offers the next one.
    pub over: bool,
    /// What to say, and whether it's a problem.
    pub say: Option<(String, bool)>,
}

pub struct YoutubeEvent {
    /// How many times this has gone live (an event waiting to be ended is
    /// left alone when there's a new one).
    lives: AtomicU64,
    /// The event there was at Go live (another may be scheduled meanwhile).
    at_start: Mutex<String>,
    closing: AtomicBool,
    ending: Mutex<Vec<JoinHandle<()>>>,
    patience: Patience,
    ep: Endpoints,
}

impl Default for YoutubeEvent {
    fn default() -> Self {
        YoutubeEvent { lives: AtomicU64::new(0), at_start: Default::default(), closing: AtomicBool::new(false), ending: Default::default(), patience: Default::default(), ep: Default::default() }
    }
}

/// Still open on YouTube, and why.
fn still_open(why: &str) -> String {
    format!("The YouTube event is still open: {why}. End it in YouTube Studio.")
}

impl YoutubeEvent {
    fn auth(&self, cfg: &Config) -> Option<Auth> {
        let u = &cfg.upload;
        u.signed_in().then(|| Auth::new(Client { id: u.client_id.trim().to_string(), secret: u.client_secret.trim().to_string(), ep: self.ep.clone() }, u.refresh_token.clone()))
    }

    fn tell(status: &Mutex<Status>, waker: &Waker, news: EventNews, log: Option<String>) {
        let mut st = status.lock_ok();
        if let Some(text) = log {
            st.push(LogLevel::Info, text);
        }
        st.event_news.push(news);
        drop(st);
        waker();
    }

    /// Going live: get the event ready for it, and say now if Cutaway won't
    /// be able to end it afterwards. Never holds up the stream.
    pub fn going_live(self: &Arc<Self>, cfg: &Config, status: &Arc<Mutex<Status>>, waker: &Waker) {
        self.lives.fetch_add(1, Ordering::SeqCst);
        let s = &cfg.schedule;
        let youtube = cfg.streaming.destinations.iter().any(|d| d.enabled && d.service == crate::config::Service::Youtube);
        let id = if s.youtube_done || !youtube { String::new() } else { s.youtube_id.clone() };
        *self.at_start.lock_ok() = id.clone();
        if id.is_empty() {
            return;
        }
        let (auth, status, waker) = (self.auth(cfg), status.clone(), waker.clone());
        let _ = std::thread::Builder::new().name("youtube event".into()).spawn(move || {
            let cant = |why: &str| (format!("When you stop, end this YouTube event in YouTube Studio: Cutaway can't ({why})."), true);
            let Some(mut auth) = auth else {
                return Self::tell(&status, &waker, EventNews { id, over: false, say: Some(cant("it's signed out of Google: sign in again in Record & stream › Upload")) }, None);
            };
            match youtube_live::going_live(&mut auth, &id) {
                Ok(false) => {}
                Ok(true) => Self::tell(&status, &waker, EventNews { id, over: true, say: None }, Some("The scheduled YouTube event was already over".into())),
                // (Out of reach for now: it's asked again at the end.)
                Err(e) if youtube_live::no_answer(&e) => eprintln!("YouTube event {id}: {e:#}"),
                Err(e) => Self::tell(&status, &waker, EventNews { id, over: false, say: Some(cant(&format!("{e:#}"))) }, None),
            }
        });
    }

    /// The stream has stopped, and it had been live on YouTube: end the event
    /// in the background.
    pub fn stopped(self: &Arc<Self>, cfg: &Config, status: &Arc<Mutex<Status>>, waker: &Waker) {
        let mut ids = vec![std::mem::take(&mut *self.at_start.lock_ok())];
        if !cfg.schedule.youtube_done && !ids.contains(&cfg.schedule.youtube_id) {
            ids.push(cfg.schedule.youtube_id.clone());
        }
        let lives = self.lives.load(Ordering::SeqCst);
        for id in ids.into_iter().filter(|id| !id.is_empty()) {
            let (me, auth, status, waker) = (self.clone(), self.auth(cfg), status.clone(), waker.clone());
            let job = std::thread::Builder::new().name("youtube event".into()).spawn(move || {
                let Some(mut auth) = auth else {
                    let say = still_open("Cutaway is signed out of Google");
                    return Self::tell(&status, &waker, EventNews { id, over: false, say: Some((say, true)) }, None);
                };
                let now = || {
                    if me.lives.load(Ordering::SeqCst) != lives {
                        Meanwhile::LiveAgain
                    } else if me.closing.load(Ordering::SeqCst) {
                        Meanwhile::Closing
                    } else {
                        Meanwhile::Carry
                    }
                };
                let stuck = std::cell::Cell::new(false);
                let r = youtube_live::end_event(&mut auth, &id, &me.patience, &now, &mut |e| {
                    stuck.set(true);
                    let say = format!("The YouTube event is still open: {e:#}. Cutaway keeps trying to end it while it's open, or end it in YouTube Studio.");
                    Self::tell(&status, &waker, EventNews { id: id.clone(), over: false, say: Some((say, true)) }, None);
                });
                match r {
                    Ok(Ended::Over) => {
                        let text = "The YouTube event has ended".to_string();
                        Self::tell(&status, &waker, EventNews { id, over: true, say: stuck.get().then(|| (text.clone(), false)) }, Some(text));
                    }
                    Ok(Ended::NotStarted | Ended::LeftOpen) => {}
                    Err(e) => Self::tell(&status, &waker, EventNews { id, over: false, say: Some((still_open(&format!("{e:#}")), true)) }, None),
                }
            });
            if let Ok(job) = job {
                self.ending.lock_ok().push(job);
            }
        }
    }

    /// Cutaway is closing: an event is still ended, without waiting long.
    pub fn closing(&self) {
        self.closing.store(true, Ordering::SeqCst);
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
mod tests {
    use super::*;
    use crate::config::{Service, StreamDestination};
    use crate::net::youtube_live::tests::{ends, fake_event, quick};

    fn show(service: Service) -> Config {
        let mut c = Config::default();
        c.upload.client_id = "id".into();
        c.upload.client_secret = "secret".into();
        c.upload.refresh_token = "r1".into();
        c.schedule.youtube_id = "ev1".into();
        c.streaming.destinations.push(StreamDestination { service, key: "k".into(), ..Default::default() });
        c
    }

    fn event(port: u16) -> Arc<YoutubeEvent> {
        let base = format!("http://127.0.0.1:{port}");
        let ep = Endpoints { token: format!("{base}/token"), youtube_api: format!("{base}/yt"), ..Default::default() };
        Arc::new(YoutubeEvent { patience: quick(), ep, ..Default::default() })
    }

    fn news(status: &Mutex<Status>) -> Vec<EventNews> {
        std::mem::take(&mut status.lock_ok().event_news)
    }

    /// Stop, and the event is ended and known to be over: the page offers the
    /// next one. Another scheduled while live isn't mistaken for it.
    #[test]
    fn stopping_ends_the_event() {
        let status = Arc::new(Mutex::new(Status::default()));
        let waker: Waker = Arc::new(|| {});
        let (port, log, _) = fake_event(serde_json::json!({"items": []}), &["live"]);
        let e = event(port);
        let mut cfg = show(Service::Youtube);
        e.going_live(&cfg, &status, &waker);
        // "Schedule the next one", pressed during the show.
        cfg.schedule.youtube_id.clear();
        e.stopped(&cfg, &status, &waker);
        e.wait_ended(Duration::from_secs(30));
        assert_eq!(ends(&log), 1);
        assert_eq!(news(&status), [EventNews { id: "ev1".into(), over: true, say: None }]);
    }

    /// Live again within moments: the event carries on.
    #[test]
    fn going_live_again_keeps_the_event() {
        let status = Arc::new(Mutex::new(Status::default()));
        let waker: Waker = Arc::new(|| {});
        let (port, log, _) = fake_event(serde_json::json!({"items": []}), &["live"]);
        let mut e = event(port);
        Arc::get_mut(&mut e).unwrap().patience.first = Duration::from_secs(600);
        let cfg = show(Service::Youtube);
        e.going_live(&cfg, &status, &waker);
        e.stopped(&cfg, &status, &waker);
        e.going_live(&cfg, &status, &waker);
        e.wait_ended(Duration::from_secs(30));
        assert_eq!((ends(&log), news(&status)), (0, vec![]));
    }

    /// Signed out, Cutaway can't end it: said when going live, while there's
    /// time to do something about it, and again at the end. A stream that
    /// doesn't go to YouTube says nothing.
    #[test]
    fn says_when_it_cant_end_the_event() {
        let status = Arc::new(Mutex::new(Status::default()));
        let waker: Waker = Arc::new(|| {});
        let e = event(1);
        let mut cfg = show(Service::Twitch);
        cfg.upload.refresh_token.clear();
        e.going_live(&cfg, &status, &waker);
        assert_eq!(*e.at_start.lock_ok(), "");
        cfg.streaming.destinations[0].service = Service::Youtube;
        e.going_live(&cfg, &status, &waker);
        e.stopped(&cfg, &status, &waker);
        let until = Instant::now() + Duration::from_secs(30);
        let mut all = Vec::new();
        while all.len() < 2 && Instant::now() < until {
            all.extend(news(&status));
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(all.len(), 2);
        for n in all {
            let (text, problem) = n.say.unwrap();
            assert!(problem && !n.over && text.contains("YouTube Studio") && text.contains("signed out"), "{text}");
        }
    }
}
