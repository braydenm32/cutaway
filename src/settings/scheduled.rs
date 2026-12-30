//! Record & stream › Streaming, the Scheduled stream fold: the next show set up ahead,
//! with its YouTube event (a page to share before you go live) and going
//! live by itself at the start time.

use super::upload::{client_of, google_line, google_missing, google_ready, GoogleFor};
use super::*;
use crate::config::{Service, StreamDestination, YoutubePrivacy};
use crate::net::google::{Auth, Client};
use crate::net::youtube_live::{self, Plan, Scheduled};
use crate::util::LockExt;

/// Talking to YouTube in the background.
pub struct ScheduleJob {
    pub result: Arc<Mutex<Option<JobDone>>>,
}

pub enum JobDone {
    Scheduled(Result<Scheduled, String>),
    Cancelled(Result<(), String>),
    /// Before the next one: the last event is over (true: this account has no
    /// such event), or why it can't be left yet.
    LeftBehind(Result<bool, String>),
}

impl ScheduleJob {
    /// (There's always an answer in the end, even if the job goes wrong:
    /// other things wait for it, like opening another show.)
    fn run<T: 'static>(ctx: &egui::Context, done: fn(Result<T, String>) -> JobDone, job: impl FnOnce() -> anyhow::Result<T> + Send + 'static) -> ScheduleJob {
        let result = Arc::new(Mutex::new(None));
        let (r2, ctx2) = (result.clone(), ctx.clone());
        let spawned = std::thread::Builder::new().name("youtube live".into()).spawn(move || {
            let r = crate::util::guard("talking to YouTube", job);
            *r2.lock_ok() = Some(done(r.map_err(|e| format!("{e:#}"))));
            ctx2.request_repaint();
        });
        if let Err(e) = spawned {
            *result.lock_ok() = Some(done(Err(format!("couldn't start ({e})"))));
        }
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
    /// `live`: streaming now.
    pub(super) fn scheduled(&mut self, ui: &mut egui::Ui, live: bool) {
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
        let open_events = self.jobs.borrow().open.clone();
        let now = chrono::Local::now();
        let past = self.draft.schedule.event_past(now);
        // (Not while it's on: the next one would share its stream key.)
        let next_offered = !live && (past || self.draft.schedule.event_due(now) || self.jobs.borrow().missing.as_ref().is_some_and(|id| *id == self.draft.schedule.youtube_id));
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
                    // (Last time's can't be changed any more, only followed by another.)
                    if (!past || (live && !s.youtube_done)) && ui.add_enabled(ready, egui::Button::new(text)).on_disabled_hover_text("Give it a title and a start time first").clicked() {
                        schedule = true;
                    }
                    if next_offered && ui.button("Schedule the next one").on_hover_text("Keeps this event and its video on YouTube, and lets you set up another here").clicked() {
                        next_one = true;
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
            if past && !live {
                hint(ui, "This event's time has passed. For your next show, press Schedule the next one: this event and its video stay on YouTube.");
            } else if next_offered && self.draft.schedule.event_due(now) {
                hint(ui, "This event's start time has passed. Go live to start it now. Once the show is over, press Schedule the next one: this event and its video stay on YouTube.");
            } else if !self.draft.schedule.youtube_id.is_empty() {
                hint(ui, "When you go live, YouTube starts this event. Cutaway ends it when you stop, so a dropped connection doesn't. Twitch, Facebook and the others go live at the same moment; their titles are set on their own sites.");
            }
            for e in open_events.all().iter().filter(|e| e.trouble) {
                let on = if e.away(&self.draft.upload) { format!(" (on {})", e.account.trim()) } else { String::new() };
                ui.label(RichText::new(format!("⚠ May still be open on YouTube: {}{on}. When its show is over, end it in YouTube Studio.", e.name())).color(AMBER()));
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
                // (Another account's can't be on the same stream key.)
                open: open_events.all().into_iter().filter(|e| e.id != s.youtube_id && !e.away(&self.draft.upload)).collect(),
            };
            let away = self.event_away();
            let account = self.draft.upload.account.trim().to_string();
            let (title, start) = (plan.title.clone(), s.start.trim().to_string());
            let mut auth = self.youtube_auth();
            self.jobs.borrow_mut().schedule = Some(ScheduleJob::run(ui.ctx(), JobDone::Scheduled, move || {
                if let Some(id) = plan.existing.clone().filter(|_| away) {
                    return Ok(Scheduled { id, missing: true, ..Default::default() });
                }
                let s = youtube_live::schedule(&mut auth, &plan)?;
                if !s.over && !s.missing {
                    // (On this computer's list: another show could start it.)
                    open_events.made(&s.id, &title, &account);
                }
                s.ended.iter().chain(s.over.then_some(&s.id)).for_each(|id| open_events.over(id));
                Ok(Scheduled { title, start, ..s })
            }));
        }
        if next_one && self.draft.schedule.youtube_done {
            self.message = Some(JobDone::LeftBehind(Ok(false)).put_in(&mut self.draft));
        } else if next_one {
            // Not known to be over: it's made sure of first. (Both would use
            // the same stream key, and the next show would be on its page too.
            // On another account they don't, and YouTube isn't asked: it's
            // remembered for that account.)
            let id = self.draft.schedule.youtube_id.clone();
            let mut auth = self.youtube_auth();
            let open = self.jobs.borrow().open.clone();
            let away = self.event_away();
            self.jobs.borrow_mut().schedule = Some(ScheduleJob::run(ui.ctx(), JobDone::LeftBehind, move || {
                let missing = away || youtube_live::leave_behind(&mut auth, &id)?;
                if !missing {
                    open.over(&id);
                }
                Ok(missing)
            }));
        }
        if self.jobs.borrow().scheduling() || self.jobs.borrow().signing_in() {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(300));
        }
    }

    /// The show's event is on another account than the one signed in to now.
    /// Nothing is done to it then.
    fn event_away(&self) -> bool {
        self.jobs.borrow().open.get(&self.draft.schedule.youtube_id).is_some_and(|e| e.away(&self.draft.upload))
    }

    fn youtube_auth(&self) -> Auth {
        let u = &self.draft.upload;
        Auth::new(Client { ep: self.jobs.borrow().ep.clone(), ..client_of(u) }, u.refresh_token.clone())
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
            let s = &self.draft.schedule;
            let title = if s.event_title().is_empty() { "No title" } else { s.event_title() };
            ui.add(egui::Label::new(RichText::new(title).strong()).wrap());
            if let Some(t) = s.event_start() {
                ui.label(format!("{}, {}", t.format("%A %-d %B %Y"), t.format(crate::engine::timers::time_format(self.draft.ui.clock_12h, false))));
            }
            ui.label(RichText::new(youtube_live::watch_url(&s.youtube_id)).color(TEXT_DIM()));
            ui.add_space(4.0);
            ui.label(if streamed {
                "Its page goes, and the video of the show is deleted with it. To set up another show, choose Schedule the next one instead: that leaves this one on YouTube."
            } else {
                "Its page goes, and the link stops working for anyone you've sent it to. If it has been live, the video of the show is deleted too."
            });
            ui.label(RichText::new("This can't be undone.").color(TEXT_DIM()));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let delete = ui.button(RichText::new("Delete from YouTube").color(ERROR()));
                if delete.clicked() {
                    (yes, done) = (true, true);
                }
                let keep = ui.button("Keep it");
                // (Enter keeps it, unless Delete was picked with Tab.)
                if !delete.has_focus() && !keep.has_focus() {
                    keep.request_focus();
                }
                done |= keep.clicked();
            });
        });
        if done || r.should_close() {
            self.confirm_event_delete = false;
        }
        if yes && !self.jobs.borrow().scheduling() {
            let id = self.draft.schedule.youtube_id.clone();
            let mut auth = self.youtube_auth();
            let open = self.jobs.borrow().open.clone();
            let away = self.event_away();
            self.jobs.borrow_mut().schedule = Some(ScheduleJob::run(ctx, JobDone::Cancelled, move || {
                if away {
                    anyhow::bail!("it's on another Google account than the one Cutaway is signed in to. Sign in to that one in Record & stream › Upload first");
                }
                youtube_live::cancel(&mut auth, &id)?;
                open.over(&id);
                Ok(())
            }));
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
                ("That event has finished, so it can't be changed. Press Schedule the next one to make another.".into(), true)
            }
            JobDone::Scheduled(Ok(s)) if s.missing => {
                ("Cutaway can't find this event on the YouTube account it's signed in to. If you're signed in to another account, sign in to the right one in Record & stream › Upload. If the event was deleted, press Schedule the next one.".into(), true)
            }
            JobDone::Scheduled(Ok(s)) => {
                let new = cfg.schedule.youtube_id != s.id;
                cfg.schedule.youtube_id = s.id.clone();
                cfg.schedule.youtube_done = false;
                (cfg.schedule.youtube_title, cfg.schedule.youtube_start) = (s.title, s.start);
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
                if s.along.is_empty() {
                    return (format!("{said}."), false);
                }
                let (them, they) = if s.along.len() == 1 { ("it", "It uses") } else { ("them", "They use") };
                (format!("{said}. But YouTube will also start {} when you go live, and Cutaway won't end {them}. {they} the same stream key. Before the show, take one of the events off YouTube, or give one show a stream key of its own (the guide says how, under Scheduling a stream).", s.along.join(" and ")), true)
            }
            JobDone::Scheduled(Err(e)) => (format!("Not scheduled: {e}"), true),
            JobDone::Cancelled(Ok(())) => {
                cfg.schedule.forget_event();
                ("Taken off YouTube.".into(), false)
            }
            JobDone::Cancelled(Err(e)) => (format!("Couldn't take it off YouTube: {e}"), true),
            JobDone::LeftBehind(Ok(missing)) => {
                cfg.schedule.forget_event();
                let next = "Ready for the next one: set its title and start time, then press Schedule on YouTube.";
                (if missing { format!("{next} (Cutaway can't find the last event on this YouTube account. If it's still open, end it in YouTube Studio.)") } else { next.into() }, false)
            }
            JobDone::LeftBehind(Err(e)) => (format!("Not ready for the next one: {e}."), true),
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
        page_while(ctx, win, click, false, &[])
    }

    /// The same, live or not, and pressing `keys` in the end.
    fn page_while(ctx: &egui::Context, win: &mut SettingsUi, click: Option<&str>, live: bool, keys: &[egui::Key]) -> Vec<String> {
        let mut words: Vec<(String, egui::Pos2)> = Vec::new();
        let mut pass = |win: &mut SettingsUi, events: Vec<egui::Event>| {
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1000.0, 1600.0))), events, ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                win.scheduled(ui, live);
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
        for &key in keys {
            for pressed in [true, false] {
                pass(win, vec![egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Default::default() }]);
            }
        }
        words.into_iter().map(|(t, _)| t).collect()
    }

    /// The pretend YouTube, for a page.
    fn at(win: &SettingsUi, port: u16) {
        let base = format!("http://127.0.0.1:{port}");
        win.jobs.borrow_mut().ep = crate::net::google::Endpoints { token: format!("{base}/token"), youtube_api: format!("{base}/yt"), ..Default::default() };
    }

    /// Draws the page until YouTube has answered; the words there are then.
    fn answered(ctx: &egui::Context, win: &mut SettingsUi) -> Vec<String> {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while win.jobs.borrow().scheduling() {
            assert!(std::time::Instant::now() < until, "no answer");
            std::thread::sleep(std::time::Duration::from_millis(5));
            page(ctx, win, None);
        }
        page(ctx, win, None)
    }

    /// An event that isn't known to be over is never just forgotten: it's
    /// known to be over, or it stays and the page says why. The button never
    /// ends it.
    #[test]
    fn the_next_show_never_forgets_an_event_that_may_be_live() {
        use crate::net::youtube_live::tests::{changes, fake_event};
        for (life, left, kept) in [("live", false, true), ("complete", true, false), ("gone", true, true), ("ready", false, true), ("busy", false, true), ("no", false, true)] {
            let (port, log, _) = fake_event(serde_json::json!({"items": []}), &[life]);
            let ctx = egui::Context::default();
            let mut cfg = scheduled_show("2020-01-01 19:30");
            cfg.schedule.youtube_id = "ev1".into();
            let mut win = SettingsUi::new(cfg.clone()).open_at(Section::Streaming);
            at(&win, port);
            let open = win.jobs.borrow().open.clone();
            open.stopped("ev1", "Show 12", "");
            page(&ctx, &mut win, Some("Schedule the next one"));
            answered(&ctx, &mut win);
            assert_eq!((changes(&log).len(), win.draft.schedule.youtube_id.is_empty(), open.all().len()), (0, left, kept as usize), "{life}");
            let (said, problem) = win.message.clone().unwrap();
            assert_eq!((said.contains("Ready for the next one"), problem), (left, !left), "{life}: {said}");
        }
    }

    /// Running late, the title can still be put right. While it's on there's
    /// no next one to press by mistake; half a day later there's only that.
    #[test]
    fn a_show_running_late_can_still_be_changed() {
        let has = |words: &[String], t: &str| words.iter().any(|w| w == t);
        let ago = |h: i64| (chrono::Local::now() - chrono::Duration::hours(h)).format("%Y-%m-%d %H:%M").to_string();
        for (start, live, done, update, next) in [(ago(1), false, false, true, true), (ago(1), true, false, true, false), (ago(20), true, false, true, false), (ago(20), false, false, false, true), (ago(1), false, true, false, true), (ago(1), true, true, false, false), ("2099-01-01 19:30".into(), false, false, true, false)] {
            let ctx = egui::Context::default();
            let mut cfg = scheduled_show(&start);
            cfg.schedule.youtube_done = done;
            let mut win = SettingsUi::new(cfg).open_at(Section::Streaming);
            let words = page_while(&ctx, &mut win, None, live, &[]);
            assert_eq!((has(&words, "Update on YouTube"), has(&words, "Schedule the next one")), (update, next), "{start} live {live} done {done}");
            assert_eq!(words.iter().any(|w| w.contains("time has passed")), next, "{words:?}");
        }
    }

    /// The question names the show as YouTube has it (not the next one's
    /// title, typed already), and Enter never deletes anything.
    #[test]
    fn the_delete_question_names_the_show_and_enter_keeps_it() {
        use crate::net::youtube_live::tests::fake_event;
        use egui::Key;
        let (port, log, _) = fake_event(serde_json::json!({"items": []}), &["complete"]);
        let mut cfg = scheduled_show("2026-10-30 19:30");
        (cfg.schedule.youtube_title, cfg.schedule.youtube_start) = ("Show 12, the finale".into(), "2026-10-23 19:30".into());
        cfg.schedule.title = "Show 13".into();
        for keys in [&[Key::Enter][..], &[Key::Space], &[Key::Escape]] {
            let ctx = egui::Context::default();
            let mut win = SettingsUi::new(cfg.clone()).open_at(Section::Streaming);
            at(&win, port);
            let words = page(&ctx, &mut win, Some("Take it off YouTube…"));
            assert!(words.iter().any(|w| w == "Show 12, the finale") && words.iter().any(|w| w.starts_with("Friday 23 October 2026")) && words.iter().any(|w| w.contains("video of the show is deleted")), "{words:?}");
            let words = page_while(&ctx, &mut win, None, false, keys);
            assert!(words.iter().all(|w| w != "Delete this event from YouTube?") && !win.jobs.borrow().scheduling(), "{keys:?}: kept");
        }
        assert!(log.lock_ok().is_empty(), "YouTube was never asked");
    }

    /// Signed in to another account, the event isn't called finished; if it
    /// was deleted, the next one can be made.
    #[test]
    fn an_event_this_account_doesnt_have_isnt_called_finished() {
        use crate::net::youtube_live::tests::fake_event;
        let (port, _, _) = fake_event(serde_json::json!({"items": []}), &["gone"]);
        let ctx = egui::Context::default();
        let cfg = scheduled_show("2099-01-01 19:30");
        let mut win = SettingsUi::new(cfg.clone()).open_at(Section::Streaming);
        at(&win, port);
        page(&ctx, &mut win, Some("Update on YouTube"));
        let words = answered(&ctx, &mut win);
        assert!(win.message.clone().unwrap().0.contains("can't find this event"));
        assert_eq!(win.draft.schedule, cfg.schedule);
        assert!(words.iter().any(|w| w == "Schedule the next one"), "{words:?}");
    }

    /// Two shows on one stream key: said in red when the second is scheduled,
    /// and by name. Both are on this computer's list from then on.
    #[test]
    fn scheduling_a_second_event_on_the_key_is_warned_about() {
        use crate::net::youtube_live::tests::{channel, fake_channel};
        let (port, _, _) = fake_channel(serde_json::json!({"items": [{"id": "st-mine", "cdn": {"ingestionInfo": {"ingestionAddress": "rtmp://a", "streamName": "k"}}}]}), &["ready"], channel(&["inactive"], &[("sun", "ready")]));
        for other in [false, true] {
            let ctx = egui::Context::default();
            let mut cfg = scheduled_show("2099-01-01 19:30");
            cfg.schedule.forget_event();
            cfg.streaming.destinations[0].key = "k".into();
            cfg.schedule.go_live = true;
            let mut win = SettingsUi::new(cfg).open_at(Section::Streaming);
            at(&win, port);
            let open = win.jobs.borrow().open.clone();
            if other {
                open.made("sun", "Sunday", "");
            }
            page(&ctx, &mut win, Some("Schedule on YouTube"));
            answered(&ctx, &mut win);
            let (said, problem) = win.message.clone().unwrap();
            assert!(said.starts_with("Scheduled on YouTube."), "{said}");
            assert_eq!((problem, said.contains("\"Sunday\"")), (other, other), "{said}");
            assert!(open.get("ev1").is_some_and(|e| e.watched && e.title == "Show 12"));
        }
    }

    /// Signed in to another account than the event's: YouTube isn't asked to
    /// change, end or delete it, and it's remembered for its own account.
    #[test]
    fn another_accounts_event_is_never_touched() {
        use crate::net::youtube_live::tests::fake_event;
        for (start, click) in [("2099-01-01 19:30", "Update on YouTube"), ("2020-01-01 19:30", "Schedule the next one"), ("2099-01-01 19:30", "Take it off YouTube…")] {
            let (port, log, _) = fake_event(serde_json::json!({"items": []}), &["live"]);
            let ctx = egui::Context::default();
            let mut cfg = scheduled_show(start);
            cfg.upload.account = "me@example.com".into();
            let mut win = SettingsUi::new(cfg).open_at(Section::Streaming);
            at(&win, port);
            let open = win.jobs.borrow().open.clone();
            open.live("event1", "Show 12", "club@example.com");
            page(&ctx, &mut win, Some(click));
            if win.confirm_event_delete {
                page(&ctx, &mut win, Some("Delete from YouTube"));
            }
            answered(&ctx, &mut win);
            assert!(log.lock_ok().is_empty(), "{click}: {:?}", log.lock_ok());
            assert!(win.message.is_some() && open.get("event1").is_some(), "{click}");
        }
    }

    /// Whatever happens to the job there's an answer, so nothing waits for it
    /// for ever (switching shows, importing, resetting).
    #[test]
    fn a_job_that_goes_wrong_still_answers() {
        let mut jobs = GoogleJobs { schedule: Some(ScheduleJob::run(&egui::Context::default(), JobDone::Scheduled, || panic!("boom"))), ..Default::default() };
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !jobs.answered() {
            assert!(std::time::Instant::now() < until, "never answered");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let (text, problem) = jobs.answers().remove(0).put_in(&mut Config::default());
        assert!(problem && text.contains("Not scheduled") && text.contains("boom"), "{text}");
        assert!(!jobs.scheduling());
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

        *result.lock_ok() = Some(JobDone::Scheduled(Ok(Scheduled { id: "event2".into(), url: String::new(), ingest: Some(("rtmps://a".into(), "key2".into())), ..Default::default() })));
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
