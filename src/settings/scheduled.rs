//! Record & stream › Streaming, the Scheduled stream fold: the next show set up ahead,
//! with its YouTube event (a page to share before you go live) and going
//! live by itself at the start time.

use super::upload::{client_of, google_line, google_missing, google_ready, GoogleFor};
use super::*;
use crate::config::{Service, StreamDestination, YoutubePrivacy};
use crate::net::google::Auth;
use crate::net::youtube_live::{self, Plan, Scheduled};
use crate::util::LockExt;

/// Talking to YouTube in the background.
pub struct ScheduleJob {
    pub result: Arc<Mutex<Option<JobDone>>>,
}

pub enum JobDone {
    Scheduled(Result<Scheduled, String>),
    Cancelled(Result<(), String>),
}

impl ScheduleJob {
    fn run(ctx: &egui::Context, job: impl FnOnce() -> JobDone + Send + 'static) -> ScheduleJob {
        let result = Arc::new(Mutex::new(None));
        let (r2, ctx2) = (result.clone(), ctx.clone());
        let _ = std::thread::Builder::new().name("youtube live".into()).spawn(move || {
            let done = job();
            *r2.lock_ok() = Some(done);
            ctx2.request_repaint();
        });
        ScheduleJob { result }
    }
}

/// "Friday 30 October, 7:30 PM (in 2 days)", in the show's clock format.
pub(crate) fn describe_start(at: chrono::DateTime<chrono::Local>, twelve: bool) -> String {
    let now = chrono::Local::now();
    let left = at - now;
    let when = if left.num_seconds() < 0 {
        "already past".to_string()
    } else if left.num_minutes() < 60 {
        format!("in {} min", left.num_minutes().max(1))
    } else if left.num_hours() < 48 {
        format!("in {} h {} min", left.num_hours(), left.num_minutes() % 60)
    } else {
        format!("in {} days", left.num_days())
    };
    let day = match (at.date_naive() - now.date_naive()).num_days() {
        0 => "Today".to_string(),
        1 => "Tomorrow".to_string(),
        _ => at.format("%A %-d %B").to_string(),
    };
    format!("{day}, {} ({when})", at.format(crate::engine::timers::time_format(twelve, false)))
}

impl SettingsUi {
    pub(super) fn scheduled(&mut self, ui: &mut egui::Ui) {
        self.google_answered();
        let start = self.draft.schedule.start_time();
        let on_youtube = if self.draft.schedule.youtube_done { "finished on YouTube" } else { "on YouTube" };
        let state = match (&start, self.draft.schedule.youtube_id.is_empty(), self.draft.schedule.go_live) {
            (None, true, _) => "none".to_string(),
            (Some(t), yt, go) => {
                let mut parts = vec![format!("{} {}", t.format("%a %-d %b"), t.format(crate::engine::timers::time_format(self.draft.ui.clock_12h, false)))];
                if !yt {
                    parts.push(on_youtube.into());
                }
                if go {
                    parts.push("goes live by itself".into());
                }
                parts.join(", ")
            }
            (None, false, _) => on_youtube.to_string(),
        };
        let open = !self.draft.schedule.youtube_id.is_empty() || self.draft.schedule.go_live;
        let mut schedule = false;
        let mut next_one = false;
        let mut to_card = false;
        let busy = self.jobs.borrow().scheduling();
        let signing_in = self.jobs.borrow().signing_in();
        part(ui, "scheduled", "Scheduled stream", &state, open, |ui| {
            hint(ui, "Set the next show up ahead: its YouTube page (to share before you go live) with the title, description and picture, and Cutaway can go live by itself when it's time.");
            let s = &mut self.draft.schedule;
            egui::Grid::new("schedule_grid").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
                label(ui, "Title");
                ui.add(egui::TextEdit::singleline(&mut s.title).desired_width(380.0).hint_text("what the stream is called"));
                ui.end_row();
                label(ui, "Description");
                ui.add(egui::TextEdit::multiline(&mut s.description).desired_width(380.0).desired_rows(3));
                ui.end_row();
                label(ui, "Starts");
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut s.start).desired_width(160.0).hint_text("2026-10-30 19:30"));
                        if s.start.trim().is_empty() && ui.small_button("Tomorrow at this time").clicked() {
                            s.start = (chrono::Local::now() + chrono::Duration::days(1)).format("%Y-%m-%d %H:%M").to_string();
                        }
                    });
                    match s.start_time() {
                        Some(t) => hint(ui, &describe_start(t, self.draft.ui.clock_12h)),
                        None if s.start.trim().is_empty() => hint(ui, "Year-month-day and the time, on this computer's clock."),
                        None => {
                            ui.label(RichText::new("⚠ Write it like 2026-10-30 19:30").color(AMBER()));
                        }
                    }
                });
                ui.end_row();
                label(ui, "Picture");
                ui.horizontal(|ui| {
                    let shown = s.thumbnail.as_ref().and_then(|p| p.file_name()).map(|f| f.to_string_lossy().to_string()).unwrap_or_else(|| "none".into());
                    file_text(ui, shown);
                    if ui.button("Choose…").on_hover_text("JPEG or PNG, 1280×720 is best, up to 2 MB").clicked() {
                        super::picks::start(ui.ctx(), "scheduled-picture", super::picks::What::File, Some(("Pictures", &["jpg", "jpeg", "png"])));
                    }
                    if let Some(f) = super::picks::take_one("scheduled-picture") {
                        s.thumbnail = Some(f);
                    }
                    if s.thumbnail.is_some() && ui.button("Clear").clicked() {
                        s.thumbnail = None;
                    }
                });
                ui.end_row();
                label(ui, "Who can watch");
                ui.horizontal(|ui| {
                    for p in YoutubePrivacy::ALL {
                        ui.round_value(&mut s.privacy, p, p.label());
                    }
                });
                ui.end_row();
                label(ui, "At the start time");
                ui.tick_box(&mut s.go_live, "go live by itself (if Cutaway is open)");
                ui.end_row();
            });

            ui.add_space(6.0);
            let u = &self.draft.upload;
            to_card = google_line(ui, u, GoogleFor::Live, signing_in, None);
            ui.horizontal_wrapped(|ui| {
                if busy {
                    ui.add(egui::Spinner::new().size(20.0));
                    ui.label(RichText::new("Talking to YouTube…").color(TEXT_DIM()));
                } else if google_ready(u, GoogleFor::Live) && !signing_in {
                    let s = &self.draft.schedule;
                    let ready = !s.title.trim().is_empty() && s.start_time().is_some();
                    let text = if s.youtube_id.is_empty() { "Schedule on YouTube" } else { "Update on YouTube" };
                    if s.event_past(chrono::Local::now()) {
                        // (It can't be changed any more, only followed by another.)
                        if ui.button("Schedule the next one").on_hover_text("Keeps this event and its video on YouTube, and lets you set up another here").clicked() {
                            next_one = true;
                        }
                    } else if ui.add_enabled(ready, egui::Button::new(text)).on_disabled_hover_text("Give it a title and a start time first").clicked() {
                        schedule = true;
                    }
                    if !s.youtube_id.is_empty() {
                        let url = youtube_live::watch_url(&s.youtube_id);
                        ui.hyperlink_to(&url, &url);
                        if ui.small_button("Copy link").clicked() {
                            ui.ctx().copy_text(url);
                        }
                        if ui.small_button("Take it off YouTube…").on_hover_text("Deletes the event from YouTube, after asking").clicked() {
                            self.confirm_event_delete = true;
                        }
                    }
                }
            });
            if self.draft.schedule.event_past(chrono::Local::now()) {
                hint(ui, "This event's time has passed. For your next show, press Schedule the next one: this event and its video stay on YouTube.");
            } else if !self.draft.schedule.youtube_id.is_empty() {
                hint(ui, "When you go live, YouTube starts this event. Cutaway ends it when you stop, so a dropped connection doesn't. Twitch, Facebook and the others go live at the same moment; their titles are set on their own sites.");
            }
        });

        if to_card {
            let setting = google_missing(&self.draft.upload, GoogleFor::Live);
            self.show_google_card(setting);
        }
        if schedule {
            let s = &self.draft.schedule;
            let yt_key = self.draft.streaming.destinations.iter().find(|d| d.service == Service::Youtube && d.enabled).map(|d| d.key.clone());
            let plan = Plan {
                title: s.title.trim().to_string(),
                description: s.description.clone(),
                start: youtube_live::to_utc(&s.start).unwrap_or_default(),
                privacy: s.privacy.api().to_string(),
                thumbnail: s.thumbnail.clone(),
                stream_key: yt_key,
                existing: (!s.youtube_id.is_empty()).then(|| s.youtube_id.clone()),
            };
            let mut auth = Auth::new(client_of(&self.draft.upload), self.draft.upload.refresh_token.clone());
            self.jobs.borrow_mut().schedule = Some(ScheduleJob::run(ui.ctx(), move || JobDone::Scheduled(youtube_live::schedule(&mut auth, &plan).map_err(|e| format!("{e:#}")))));
        }
        if next_one {
            self.draft.schedule.forget_event();
            self.message = Some(("Ready for the next one: set its title and start time, then press Schedule on YouTube.".into(), false));
        }
        if self.jobs.borrow().scheduling() || self.jobs.borrow().signing_in() {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(300));
        }
    }

    /// "Take it off YouTube…": asks first, as it can't be put back.
    pub(super) fn confirm_event_delete_window(&mut self, ctx: &egui::Context) {
        if !self.confirm_event_delete {
            return;
        }
        let streamed = self.draft.schedule.event_past(chrono::Local::now());
        let (mut yes, mut done) = (false, false);
        let r = egui::Modal::new(egui::Id::unique("delete_event")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading("Delete this event from YouTube?");
            ui.label(youtube_live::watch_url(&self.draft.schedule.youtube_id));
            ui.add_space(4.0);
            ui.label(if streamed {
                "Its page goes, and the video of the show with it. To set up another show, choose Schedule the next one instead: that leaves this one on YouTube."
            } else {
                "Its page goes, and the link stops working for anyone you've sent it to. If it has been live, the video of the show goes too."
            });
            ui.label(RichText::new("This can't be undone.").color(TEXT_DIM()));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button(RichText::new("Delete from YouTube").color(ERROR())).clicked() {
                    (yes, done) = (true, true);
                }
                if ui.button("Keep it").clicked() {
                    done = true;
                }
            });
        });
        if done || r.should_close() {
            self.confirm_event_delete = false;
        }
        if yes && !self.jobs.borrow().scheduling() {
            let id = self.draft.schedule.youtube_id.clone();
            let mut auth = Auth::new(client_of(&self.draft.upload), self.draft.upload.refresh_token.clone());
            self.jobs.borrow_mut().schedule = Some(ScheduleJob::run(ctx, move || JobDone::Cancelled(youtube_live::cancel(&mut auth, &id).map_err(|e| format!("{e:#}")))));
        }
    }
}

impl JobDone {
    /// YouTube has answered: put it in the settings. What to say, and whether
    /// it's a problem.
    pub fn put_in(self, cfg: &mut Config) -> (String, bool) {
        match self {
            JobDone::Scheduled(Ok(s)) if s.over => {
                cfg.schedule.youtube_done = true;
                ("That event has finished, or isn't on YouTube any more, so it can't be changed. Press Schedule the next one to make another.".into(), true)
            }
            JobDone::Scheduled(Ok(s)) => {
                let new = cfg.schedule.youtube_id != s.id;
                cfg.schedule.youtube_id = s.id.clone();
                cfg.schedule.youtube_done = false;
                let mut said = if new { "Scheduled on YouTube".to_string() } else { "Updated on YouTube".to_string() };
                if let Some((server, key)) = s.ingest {
                    let dests = &mut cfg.streaming.destinations;
                    let at = dests.iter().position(|d| d.service == Service::Youtube && d.enabled).or_else(|| dests.iter().position(|d| d.service == Service::Youtube));
                    match at.map(|i| &mut dests[i]) {
                        Some(d) if d.key == key => {}
                        Some(d) => {
                            (d.server, d.key, d.enabled) = (server, key, true);
                            said.push_str(&format!("; {}'s stream key is now the event's", d.name));
                        }
                        None => {
                            dests.push(StreamDestination { name: "YouTube".into(), service: Service::Youtube, server, key, enabled: true, vertical: false });
                            said.push_str("; a YouTube destination was added for it");
                        }
                    }
                }
                if let Some(n) = s.note {
                    said.push_str(&format!(" ({n})"));
                }
                (format!("{said}."), false)
            }
            JobDone::Scheduled(Err(e)) => (format!("Not scheduled: {e}"), true),
            JobDone::Cancelled(Ok(())) => {
                cfg.schedule.forget_event();
                ("Taken off YouTube.".into(), false)
            }
            JobDone::Cancelled(Err(e)) => (format!("Couldn't take it off YouTube: {e}"), true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::upload::{GoogleAnswer, GoogleJobs};
    use super::*;

    fn scheduled_show(start: &str) -> Config {
        let mut cfg = Config::default();
        let u = &mut cfg.upload;
        (u.client_id, u.client_secret, u.refresh_token) = ("id".into(), "secret".into(), "token".into());
        u.granted = vec!["live".into()];
        cfg.streaming.destinations.push(crate::config::StreamDestination { service: Service::Youtube, ..Default::default() });
        cfg.schedule = crate::config::ScheduleConfig { title: "Show 12".into(), start: start.into(), youtube_id: "event1".into(), ..Default::default() };
        cfg
    }

    /// Draws the part (and its question), clicking `click` first if given;
    /// the words there are then.
    fn page(ctx: &egui::Context, win: &mut SettingsUi, click: Option<&str>) -> Vec<String> {
        let mut words: Vec<(String, egui::Pos2)> = Vec::new();
        let mut pass = |win: &mut SettingsUi, events: Vec<egui::Event>| {
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1000.0, 1600.0))), events, ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                win.scheduled(ui);
                win.confirm_event_delete_window(&ui.ctx().clone());
            });
            out.textures_delta.clear();
            words = out.shapes.iter().filter_map(|s| if let egui::Shape::Text(t) = &s.shape { Some((t.galley.text().to_string(), t.visual_bounding_rect().center())) } else { None }).collect();
            words.clone()
        };
        for _ in 0..3 {
            pass(win, vec![]);
        }
        if let Some(text) = click {
            let at = pass(win, vec![]).iter().find(|(t, _)| t == text).unwrap_or_else(|| panic!("no {text:?} on the page")).1;
            let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            pass(win, vec![egui::Event::PointerMoved(at)]);
            pass(win, vec![button(true)]);
            pass(win, vec![button(false)]);
            for _ in 0..3 {
                pass(win, vec![]);
            }
        }
        words.into_iter().map(|(t, _)| t).collect()
    }

    /// After the show the next one can be scheduled without touching the
    /// finished event, and taking one off YouTube asks first (E5).
    #[test]
    fn the_next_show_leaves_the_last_event_alone_and_deleting_asks() {
        let has = |words: &[String], t: &str| words.iter().any(|w| w == t);
        for past in [true, false] {
            let ctx = egui::Context::default();
            let mut cfg = scheduled_show(if past { "2020-01-01 19:30" } else { "2099-01-01 19:30" });
            let mut win = SettingsUi::new(cfg.clone()).open_at(Section::Streaming);
            let words = page(&ctx, &mut win, None);
            assert_eq!((has(&words, "Schedule the next one"), has(&words, "Update on YouTube")), (past, !past), "{words:?}");

            let words = page(&ctx, &mut win, Some("Take it off YouTube…"));
            assert!(has(&words, "Delete this event from YouTube?") && !win.jobs.borrow().scheduling(), "asked, and nothing done yet: {words:?}");
            let words = page(&ctx, &mut win, Some("Keep it"));
            assert!(!has(&words, "Delete this event from YouTube?") && !win.jobs.borrow().scheduling());
            assert_eq!(win.draft.schedule, cfg.schedule);

            // Streamed early: over, whatever its time says.
            cfg.schedule.youtube_done = true;
            let mut win = SettingsUi::new(cfg.clone()).open_at(Section::Streaming);
            let words = page(&ctx, &mut win, Some("Schedule the next one"));
            assert!(!win.jobs.borrow().scheduling(), "nothing is asked of YouTube");
            assert_eq!((win.draft.schedule.youtube_id.as_str(), win.draft.schedule.youtube_done, win.draft.schedule.title.as_str()), ("", false, "Show 12"));
            assert!(has(&words, "Schedule on YouTube"), "{words:?}");
        }
    }

    /// Leaving the page while YouTube is being asked loses nothing: the event
    /// and its stream key go in the settings when the answer comes (E9).
    #[test]
    fn an_answer_after_the_page_is_closed_still_counts() {
        let jobs: std::rc::Rc<std::cell::RefCell<GoogleJobs>> = Default::default();
        let mut cfg = scheduled_show("2099-01-01 19:30");
        cfg.schedule.forget_event();
        let win = SettingsUi::new(cfg.clone()).with_jobs(jobs.clone());
        let result: Arc<Mutex<Option<JobDone>>> = Default::default();
        win.jobs.borrow_mut().schedule = Some(ScheduleJob { result: result.clone() });
        drop(win);
        assert!(jobs.borrow().scheduling() && jobs.borrow_mut().answers().is_empty());

        *result.lock_ok() = Some(JobDone::Scheduled(Ok(Scheduled { id: "event2".into(), url: String::new(), ingest: Some(("rtmps://a".into(), "key2".into())), note: None, over: false })));
        // Settings opened again meanwhile sees it as well.
        assert!(SettingsUi::new(cfg.clone()).with_jobs(jobs.clone()).jobs.borrow().scheduling());
        let answers: Vec<GoogleAnswer> = jobs.borrow_mut().answers();
        assert_eq!(answers.len(), 1);
        for a in answers {
            assert!(!a.put_in(&mut cfg).1);
        }
        assert_eq!((cfg.schedule.youtube_id.as_str(), cfg.streaming.destinations[0].key.as_str()), ("event2", "key2"));
        assert!(!jobs.borrow().scheduling() && jobs.borrow_mut().answers().is_empty(), "each once");
    }
}
