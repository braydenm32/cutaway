//! Record & stream › Upload: sending takes to YouTube and Google Drive after the
//! show, and the card with your own Google sign-in, which scheduled streams
//! and viewer comments use too.

use crate::util::LockExt;
use super::*;
use crate::config::{DriveFiles, UploadConfig, YoutubePrivacy};
use crate::net::google::{self, Client, Endpoints};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

impl SettingsUi {
    /// Keep what Google and YouTube are asked with the app's own list, so
    /// answers still count once this is closed.
    pub fn with_jobs(mut self, jobs: Rc<RefCell<GoogleJobs>>) -> Self {
        self.jobs = jobs;
        self
    }

    /// What Google and YouTube have answered (whatever page is open).
    pub fn google_answered(&mut self) {
        let answers = self.jobs.borrow_mut().answers();
        for a in answers {
            self.forget_derived();
            self.message = Some(a.put_in(&mut self.draft));
        }
    }

    /// The one place for YouTube and Google details, at the top of Record &
    /// stream › Upload: the Google app, signing in and what that allows, and
    /// the key for YouTube's chat. Scheduled stream, Viewer comments and the
    /// uploads below only say how it stands (`google_line`) and link here.
    fn google_card(&mut self, ui: &mut egui::Ui) {
        let signing_in = self.jobs.borrow().signing_in();
        // Some(live): sign in, also asking to schedule live streams or not.
        let mut sign_in: Option<bool> = None;
        let mut cancel = false;
        egui::Frame::new().fill(PANEL()).stroke(egui::Stroke::new(1.0, if palette().dark { RAISED() } else { LINE() })).corner_radius(CORNER).inner_margin(CARD).show(ui, |ui| {
            ui.set_width(ui.available_width() - 10.0);
            ui.label(RichText::new("YouTube and Google sign-in").size(TEXT_HEADING).color(TEXT_STRONG()));
            hint(ui, "Set up once, here. Uploads, Scheduled stream and Viewer comments all use it. (A stream key stays with its destination, on Streaming.)");
            ui.add_space(6.0);
            egui::CollapsingHeader::new(RichText::new("Setting up your Google sign-in (once)").strong()).default_open(self.draft.upload.client_id.trim().is_empty()).show(ui, |ui| {
                for (i, step) in [
                    "In the Google Cloud console (console.cloud.google.com), make a project.",
                    "APIs & Services → Library: turn on YouTube Data API v3 and/or Google Drive API.",
                    "OAuth consent screen: choose External and add your Google account as a test user. While the app is \"Testing\", Google signs Cutaway out after 7 days; publishing it (no review is needed to use it yourself) stops that, with an \"unverified app\" note when you sign in.",
                    "Credentials → Create credentials → OAuth client ID → Desktop app. Copy its client ID and secret below.",
                ]
                .iter()
                .enumerate()
                {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(format!("{}.", i + 1)).strong());
                        ui.label(RichText::new(*step).size(TEXT_STATE));
                    });
                }
                hint(ui, "YouTube keeps videos uploaded through a project Google hasn't audited private; make them public yourself in YouTube Studio (or apply for Google's audit). Drive uploads have no such limit. Cutaway only sees the Drive files it makes.");
            });
            ui.add_space(8.0);
            let u = &mut self.draft.upload;
            egui::Grid::new("upload").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
                label(ui, "Google app ID");
                ui.add(egui::TextEdit::singleline(&mut u.client_id).desired_width(420.0).hint_text("….apps.googleusercontent.com"));
                ui.end_row();
                label(ui, "Client secret");
                ui.add(egui::TextEdit::singleline(&mut u.client_secret).password(true).desired_width(260.0));
                ui.end_row();
                let app = has_app(u);
                label(ui, "Google account");
                ui.horizontal(|ui| {
                    if signing_in {
                        ui.add(egui::Spinner::new().size(20.0));
                        ui.label(RichText::new("Finish signing in in your browser…").color(TEXT_DIM()));
                        if ui.small_button("Cancel").clicked() {
                            cancel = true;
                        }
                    } else {
                        if u.signed_in() {
                            ui.label(RichText::new(format!("✓ {}", if u.account.is_empty() { "signed in" } else { &u.account })).color(GREEN()));
                        }
                        let text = if u.signed_in() { "Sign in again" } else { "Sign in with Google" };
                        if ui.add_enabled(app && (u.youtube || u.drive), egui::Button::new(text)).on_disabled_hover_text("Enter the Google app ID and client secret, and tick YouTube and/or Google Drive below").clicked() {
                            sign_in = Some(false);
                        }
                        if u.signed_in() && ui.small_button("Sign out").clicked() {
                            (u.refresh_token, u.account) = (String::new(), String::new());
                            u.granted.clear();
                        }
                    }
                });
                ui.end_row();
                label(ui, "Signing in allows");
                ui.vertical(|ui| {
                    for need in GoogleFor::ALL {
                        let (color, text) = match allowed(u, need) {
                            Allowed::Yes => (GREEN(), format!("✓ {}", need.name())),
                            Allowed::SignInAgain => (AMBER(), format!("⚠ Sign in again to allow {}", need.what())),
                            Allowed::SignIn => (TEXT_DIM(), format!("– {}: allowed once you sign in", need.name())),
                            Allowed::TickFirst if u.signed_in() => (TEXT_DIM(), format!("– {}: tick {} below, then sign in again to allow it", need.name(), need.tick())),
                            Allowed::TickFirst => (TEXT_DIM(), format!("– {}: tick {} below, then sign in", need.name(), need.tick())),
                            // Nothing to tick for it: a button of its own.
                            Allowed::Ask => {
                                let text = if u.signed_in() { "Sign in again to allow scheduling YouTube streams" } else { "Sign in to allow scheduling YouTube streams" };
                                let b = ui.add_enabled(app && !signing_in, egui::Button::new(text));
                                if b.on_hover_text("Asks Google to let Cutaway manage your YouTube live streams, for Scheduled stream on Record & stream › Streaming").on_disabled_hover_text(if app { "Finish signing in first" } else { "Enter the Google app ID and client secret first" }).clicked() {
                                    sign_in = Some(true);
                                }
                                continue;
                            }
                        };
                        ui.label(RichText::new(text).color(color));
                    }
                });
                ui.end_row();
                label(ui, "YouTube API key");
                ui.vertical(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.draft.comments.youtube_api_key).password(true).desired_width(360.0).hint_text("only for reading YouTube chat (free)"));
                    hint(ui, "For Viewer comments. It's separate from signing in.");
                });
                ui.end_row();
            });
        });

        if cancel {
            if let Some(g) = self.jobs.borrow_mut().sign_in.take() {
                g.cancel.store(true, Ordering::Relaxed);
            }
        }
        if let Some(live) = sign_in {
            match GoogleSignIn::start(ui.ctx(), &self.draft.upload, live) {
                Ok(g) => self.jobs.borrow_mut().sign_in = Some(g),
                Err(e) => self.message = Some((format!("Can't sign in: {e}"), true)),
            }
        }
        if self.jobs.borrow().signing_in() {
            ui.ctx().request_repaint_after(Duration::from_millis(300));
        }
    }

    /// Go to the card, with the name of what to fill in there lit up.
    pub(super) fn show_google_card(&mut self, setting: &str) {
        help::find_target(Section::Upload, setting);
        if self.section != Section::Upload {
            self.pending = Some(SettingsAction::Go("record/upload/upload"));
        }
    }

    pub(super) fn upload(&mut self, ui: &mut egui::Ui) {
        self.google_answered();
        self.google_card(ui);
        ui.add_space(16.0);
        subtitle(ui, "Upload after the show");
        title(ui, "Upload after the show", "Send each recording to YouTube and Google Drive once it's saved. Uploads run in the background and resume if the connection drops.");
        let signing_in = self.jobs.borrow().signing_in();
        let u = &mut self.draft.upload;
        let mut to_card = false;

        egui::Grid::new("upload_yt").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
            label(ui, "YouTube");
            ui.tick_box(&mut u.youtube, "upload the program");
            ui.end_row();
            if u.youtube {
                label(ui, "Who can watch");
                ui.horizontal(|ui| {
                    for p in YoutubePrivacy::ALL {
                        ui.round_value(&mut u.youtube_privacy, p, p.label());
                    }
                });
                ui.end_row();
                label(ui, "Title");
                ui.add(egui::TextEdit::singleline(&mut u.youtube_title).desired_width(380.0).hint_text("the show's name and the date"));
                ui.end_row();
                label(ui, "Description");
                ui.add(egui::TextEdit::multiline(&mut u.youtube_description).desired_width(380.0).desired_rows(3));
                ui.end_row();
                label(ui, "Chapters");
                ui.tick_box(&mut u.youtube_chapters, "the markers, in the description");
                ui.end_row();
            }
        });
        if u.youtube {
            to_card |= google_line(ui, u, GoogleFor::Youtube, signing_in, Some("Set up at the top of this page"));
        }

        ui.add_space(12.0);
        egui::Grid::new("upload_drive").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
            label(ui, "Google Drive");
            ui.tick_box(&mut u.drive, "upload files from the recording");
            ui.end_row();
            if u.drive {
                label(ui, "What");
                ui.vertical(|ui| {
                    for d in DriveFiles::ALL {
                        ui.round_value(&mut u.drive_files, d, d.label());
                    }
                });
                ui.end_row();
                label(ui, "Folder");
                ui.add(egui::TextEdit::singleline(&mut u.drive_folder).desired_width(200.0).hint_text("in My Drive"));
                ui.end_row();
            }
        });
        if u.drive {
            to_card |= google_line(ui, u, GoogleFor::Drive, signing_in, Some("Set up at the top of this page"));
        }

        ui.add_space(12.0);
        egui::Grid::new("upload_when").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
            label(ui, "When");
            ui.vertical(|ui| {
                ui.round_value(&mut u.automatic, false, "when I press Upload (it appears as a recording is saved)");
                ui.round_value(&mut u.automatic, true, "by themselves, as each recording is saved (after the show if you're still streaming)");
            });
            ui.end_row();
        });

        if to_card {
            let setting = google_missing(&self.draft.upload, GoogleFor::Youtube);
            self.show_google_card(setting);
        }
    }
}

/// What a Google sign-in can be for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum GoogleFor {
    Youtube,
    Drive,
    /// Scheduling live streams on YouTube.
    Live,
}

impl GoogleFor {
    const ALL: [GoogleFor; 3] = [GoogleFor::Youtube, GoogleFor::Drive, GoogleFor::Live];

    /// Its name in `UploadConfig::granted`.
    fn granted(self) -> &'static str {
        match self {
            GoogleFor::Youtube => "youtube",
            GoogleFor::Drive => "drive",
            GoogleFor::Live => "live",
        }
    }

    /// Its name in the card's list.
    fn name(self) -> &'static str {
        match self {
            GoogleFor::Youtube => "Uploading to YouTube",
            GoogleFor::Drive => "Uploading to Google Drive",
            GoogleFor::Live => "Scheduling YouTube streams",
        }
    }

    /// The same inside a sentence.
    fn what(self) -> &'static str {
        match self {
            GoogleFor::Youtube => "uploading to YouTube",
            GoogleFor::Drive => "uploading to Google Drive",
            GoogleFor::Live => "scheduling YouTube streams",
        }
    }

    /// The tick on Upload that makes signing in ask for it.
    fn tick(self) -> &'static str {
        if self == GoogleFor::Drive { "Google Drive" } else { "YouTube" }
    }
}

/// How one of those stands, for its line in the card.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Allowed {
    Yes,
    /// Signed in, but for less than what's ticked now.
    SignInAgain,
    /// Signed out: signing in will ask for it.
    SignIn,
    /// Signing in only asks for it once it's ticked below.
    TickFirst,
    /// Has a sign-in button of its own.
    Ask,
}

fn allowed(u: &UploadConfig, need: GoogleFor) -> Allowed {
    let ticked = match need {
        GoogleFor::Youtube => u.youtube,
        GoogleFor::Drive => u.drive,
        GoogleFor::Live => false,
    };
    if google_ready(u, need) {
        Allowed::Yes
    } else if need == GoogleFor::Live {
        Allowed::Ask
    } else if !ticked {
        Allowed::TickFirst
    } else if u.signed_in() {
        Allowed::SignInAgain
    } else {
        Allowed::SignIn
    }
}

/// Your Google app's ID and secret are both there.
fn has_app(u: &UploadConfig) -> bool {
    !u.client_id.trim().is_empty() && !u.client_secret.trim().is_empty()
}

/// Signed in, and that allows this.
pub(super) fn google_ready(u: &UploadConfig, need: GoogleFor) -> bool {
    has_app(u) && u.signed_in() && u.granted.iter().any(|g| g == need.granted())
}

/// How the sign-in stands for this, in a line: "Connected as sam@…", or
/// what's missing.
fn google_state(u: &UploadConfig, need: GoogleFor) -> String {
    if !has_app(u) {
        "Your Google sign-in isn't set up yet.".into()
    } else if !u.signed_in() {
        "Not signed in to Google yet.".into()
    } else if google_ready(u, need) {
        format!("Connected as {}", if u.account.is_empty() { "your Google account" } else { &u.account })
    } else {
        format!("Sign in to Google again to allow {}.", need.what())
    }
}

/// The setting in the card to go to: the first that's missing, or where to
/// sign in for this.
pub(super) fn google_missing(u: &UploadConfig, need: GoogleFor) -> &'static str {
    if u.client_id.trim().is_empty() {
        "Google app ID"
    } else if u.client_secret.trim().is_empty() {
        "Client secret"
    } else if need == GoogleFor::Live {
        // (Its button is there.)
        "Signing in allows"
    } else {
        "Google account"
    }
}

/// One line about the sign-in, wherever it's needed: connected and as whom,
/// or what's missing with a link to the card (true: clicked). `here`: the
/// link's words on the card's own page, where what needs it is turned on (so
/// what's missing is a warning).
pub(super) fn google_line(ui: &mut egui::Ui, u: &UploadConfig, need: GoogleFor, signing_in: bool, here: Option<&str>) -> bool {
    let mut go = false;
    ui.horizontal_wrapped(|ui| {
        let ready = google_ready(u, need);
        if signing_in {
            ui.add(egui::Spinner::new().size(20.0));
            ui.label(RichText::new("Finish signing in in your browser…").color(TEXT_DIM()));
        } else if ready {
            ui.label(RichText::new(format!("✓ {}", google_state(u, need))).color(GREEN()));
        } else if here.is_some() {
            ui.label(RichText::new(format!("⚠ {}", google_state(u, need))).color(AMBER()));
        } else {
            ui.label(RichText::new(google_state(u, need)).color(TEXT_DIM()));
        }
        go = match here {
            Some(_) if ready => false,
            Some(text) => ui.link(text).clicked(),
            None => ui.link(if ready { "Change in Record & stream › Upload ›" } else { "Set up in Record & stream › Upload ›" }).clicked(),
        };
    });
    go
}

/// What Google and YouTube have been asked and haven't answered yet. The app
/// keeps it: an answer that comes once its page is closed still counts (a
/// scheduled event would be on YouTube with Cutaway knowing nothing of it).
#[derive(Default)]
pub struct GoogleJobs {
    pub(super) sign_in: Option<GoogleSignIn>,
    pub(super) schedule: Option<super::scheduled::ScheduleJob>,
    /// The events that may still be open on YouTube (the app's own list).
    pub open: crate::net::open_events::OpenEvents,
    /// The event YouTube said it doesn't know, on this account.
    pub(super) missing: Option<String>,
    /// Where YouTube is (the tests have a pretend one).
    pub(super) ep: Endpoints,
}

/// An answer to one of them.
pub enum GoogleAnswer {
    /// (refresh token, account, granted) or why not.
    SignedIn(Result<(String, String, Vec<String>), String>),
    Schedule(super::scheduled::JobDone),
}

impl GoogleJobs {
    pub fn new(open: crate::net::open_events::OpenEvents) -> GoogleJobs {
        GoogleJobs { open, ..Default::default() }
    }

    pub fn signing_in(&self) -> bool {
        self.sign_in.is_some()
    }

    /// Talking to YouTube about the scheduled event.
    pub fn scheduling(&self) -> bool {
        self.schedule.is_some()
    }

    /// As if YouTube had been asked something and hadn't answered.
    #[cfg(test)]
    pub fn ask_nothing(&mut self) {
        self.schedule = Some(super::scheduled::ScheduleJob { result: Default::default() });
    }

    /// YouTube has answered, and that's still to be put in the settings.
    #[cfg(test)]
    pub fn answered(&self) -> bool {
        self.schedule.as_ref().is_some_and(|j| j.result.lock_ok().is_some())
    }

    /// The answers there are now, each once.
    pub fn answers(&mut self) -> Vec<GoogleAnswer> {
        let mut out = Vec::new();
        if let Some(r) = self.sign_in.as_ref().and_then(|g| g.result.lock_ok().take()) {
            self.sign_in = None;
            out.push(GoogleAnswer::SignedIn(r));
        }
        if let Some(done) = self.schedule.as_ref().and_then(|j| j.result.lock_ok().take()) {
            self.schedule = None;
            if let super::scheduled::JobDone::Scheduled(Ok(s)) = &done {
                self.missing = s.missing.then(|| s.id.clone());
            }
            out.push(GoogleAnswer::Schedule(done));
        }
        out
    }
}

impl GoogleAnswer {
    /// Put it in the settings. What to say, and whether it's a problem.
    pub fn put_in(self, cfg: &mut Config) -> (String, bool) {
        match self {
            GoogleAnswer::SignedIn(Ok((refresh, account, granted))) => {
                let u = &mut cfg.upload;
                (u.refresh_token, u.account, u.granted) = (refresh, account.clone(), granted);
                (format!("Signed in as {account}."), false)
            }
            GoogleAnswer::SignedIn(Err(e)) => (format!("Not signed in: {e}"), true),
            GoogleAnswer::Schedule(done) => done.put_in(cfg),
        }
    }
}

/// Signing in to Google from Record & stream › Upload.
pub(super) struct GoogleSignIn {
    pub cancel: Arc<AtomicBool>,
    /// (refresh token, account, granted) or why not.
    pub result: Arc<Mutex<Option<Result<(String, String, Vec<String>), String>>>>,
}

impl GoogleSignIn {
    /// Start: opens Google's page in the browser.
    /// `live`: also allow scheduling live streams on YouTube.
    pub fn start(ctx: &egui::Context, u: &UploadConfig, live: bool) -> Result<GoogleSignIn, String> {
        let client = client_of(u);
        // Keep what was allowed before.
        let had = |g: &str| u.granted.iter().any(|x| x == g);
        let s = google::SignIn::begin(&client, &google::scopes(u.youtube, u.drive, live || had("live"))).map_err(|e| format!("{e:#}"))?;
        ctx.open_url(egui::OpenUrl::new_tab(&s.url));
        let cancel = Arc::new(AtomicBool::new(false));
        let result = Arc::new(Mutex::new(None));
        let (c2, r2, ctx2) = (cancel.clone(), result.clone(), ctx.clone());
        let _ = std::thread::Builder::new().name("google sign-in".into()).spawn(move || {
            let r = s.finish(&client, Duration::from_secs(300), &c2).and_then(|t| {
                let account = google::account(&client.ep, &t.access).unwrap_or_else(|_| "your Google account".into());
                Ok((t.refresh, account, google::granted(&t.scope)))
            });
            *r2.lock_ok() = Some(r.map_err(|e| format!("{e:#}")));
            ctx2.request_repaint();
        });
        Ok(GoogleSignIn { cancel, result })
    }
}

pub(super) fn client_of(u: &UploadConfig) -> Client {
    Client { id: u.client_id.trim().to_string(), secret: u.client_secret.trim().to_string(), ep: Endpoints::default() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed_in(granted: &[&str]) -> UploadConfig {
        UploadConfig {
            client_id: "id".into(),
            client_secret: "secret".into(),
            refresh_token: "token".into(),
            account: "sam@example.com".into(),
            granted: granted.iter().map(|g| g.to_string()).collect(),
            ..Default::default()
        }
    }

    /// Everywhere that needs the sign-in says what's missing, and its link
    /// goes to that setting.
    #[test]
    fn the_line_says_whats_missing() {
        let mut u = UploadConfig::default();
        assert_eq!((google_state(&u, GoogleFor::Live).as_str(), google_missing(&u, GoogleFor::Live)), ("Your Google sign-in isn't set up yet.", "Google app ID"));
        u.client_id = "id".into();
        assert_eq!((google_state(&u, GoogleFor::Live).as_str(), google_missing(&u, GoogleFor::Live)), ("Your Google sign-in isn't set up yet.", "Client secret"));
        u.client_secret = "secret".into();
        assert_eq!((google_state(&u, GoogleFor::Live).as_str(), google_missing(&u, GoogleFor::Live)), ("Not signed in to Google yet.", "Signing in allows"));
        assert_eq!(google_missing(&u, GoogleFor::Drive), "Google account");
        let u = signed_in(&["youtube"]);
        assert_eq!(google_state(&u, GoogleFor::Live), "Sign in to Google again to allow scheduling YouTube streams.");
        assert_eq!(google_state(&u, GoogleFor::Drive), "Sign in to Google again to allow uploading to Google Drive.");
        assert_eq!(google_state(&u, GoogleFor::Youtube), "Connected as sam@example.com");
        assert!(google_ready(&u, GoogleFor::Youtube) && !google_ready(&u, GoogleFor::Live));
        for setting in ["Google app ID", "Client secret", "Google account", "Signing in allows", "YouTube API key"] {
            assert!(help::for_page(Section::Upload, setting).is_some(), "{setting} isn't in the card");
        }
    }

    /// The card's list: a tick for what the sign-in allows, and for the rest
    /// what to do about it.
    #[test]
    fn the_card_lists_what_signing_in_allows() {
        let list = |u: &UploadConfig| GoogleFor::ALL.map(|n| allowed(u, n));
        assert_eq!(list(&UploadConfig::default()), [Allowed::TickFirst, Allowed::TickFirst, Allowed::Ask]);
        assert_eq!(list(&UploadConfig { youtube: true, ..Default::default() }), [Allowed::SignIn, Allowed::TickFirst, Allowed::Ask]);
        assert_eq!(list(&UploadConfig { drive: true, ..signed_in(&["youtube"]) }), [Allowed::Yes, Allowed::SignInAgain, Allowed::Ask]);
        assert_eq!(list(&signed_in(&["youtube", "drive", "live"])), [Allowed::Yes; 3]);
        // Signed out: what it allowed before doesn't count.
        assert_eq!(list(&UploadConfig { refresh_token: String::new(), youtube: true, ..signed_in(&["youtube", "live"]) }), [Allowed::SignIn, Allowed::TickFirst, Allowed::Ask]);
    }

    /// The YouTube API key is edited on Upload now: "Undo changes on this
    /// page" there takes it back too, and the Undo step says what it was.
    #[test]
    fn the_api_key_is_undone_with_the_upload_page() {
        let mut win = SettingsUi::new(Config::default()).open_at(Section::Upload);
        win.undo_page();
        win.edit_draft(|c| {
            c.comments.youtube_api_key = "key".into();
            c.comments.twitch_channel = "elsewhere".into();
        });
        win.undo_page();
        assert_eq!(win.draft.comments.youtube_api_key, "");
        assert_eq!(win.draft.comments.twitch_channel, "elsewhere");
    }
}
