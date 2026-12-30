//! Starting the engine without the window waiting: cameras are opened (and
//! the old engine stopped) in the background, while the monitors show a
//! "starting" screen with a line from the studio floor.

use crate::util::LockExt;
use super::theme::*;
use super::App;
use crate::engine::{Engine, Status};
use crossbeam_channel::{bounded, Receiver};
use eframe::egui::{self, vec2, Color32, Stroke};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What a floor manager might say while the cameras come up.
pub const LINES: &[(&str, &str)] = &[
    ("Quiet on set!", "The cameras are warming up."),
    ("Places, everyone.", "Cameras coming up."),
    ("Stand by, studio.", "Opening the cameras."),
    ("Hold for picture…", "The cameras are on their way."),
    ("Scene one, take one.", "Just as soon as the cameras are ready."),
    ("Still in make-up.", "The cameras will be out in a moment."),
    ("Rolling… speed…", "Waiting on the cameras."),
    ("Lights, camera…", "Camera, singular, for now. The rest are coming."),
    ("Checking the gate.", "Cameras up in a second."),
    ("Back in five, four, three…", "Cameras coming up."),
];

/// A pick from the lines, different each time.
fn pick() -> usize {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos() as usize ^ d.as_secs() as usize).unwrap_or(0);
    n % LINES.len()
}

/// An engine on its way.
pub(super) struct Starting {
    rx: Receiver<Result<Engine, String>>,
    since: Instant,
    line: usize,
    /// How many cameras and inputs it's opening (for the message).
    sources: usize,
    /// Turn the virtual camera on once it's running.
    pub vcam: bool,
    /// The one before it.
    old: Option<Old>,
}

/// The engine before, which may still be saving its recording.
struct Old {
    status: Arc<Mutex<Status>>,
    podcast_stop: Arc<AtomicBool>,
    /// Its recording is saved and its stream has ended: only its cameras are
    /// still to close.
    saved: Arc<AtomicBool>,
}

impl Starting {
    /// The last recording is still being saved, or its stream ended.
    fn old_still_saving(&self) -> bool {
        self.old.as_ref().is_some_and(|o| !o.saved.load(Ordering::SeqCst))
    }

    /// The engine, once it has started. Waits for the last recording to be
    /// saved, however long that takes, and then `most` for the cameras.
    fn wait(&self, most: Duration) -> Option<Engine> {
        let mut until = Instant::now() + most;
        loop {
            match self.rx.recv_timeout(Duration::from_millis(50)) {
                Ok(started) => return started.ok(),
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return None,
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            }
            if self.old_still_saving() {
                until = Instant::now() + most;
            } else if Instant::now() >= until {
                return None;
            }
        }
    }
}

impl App {
    /// How the recording and the stream are doing: from the engine or, while
    /// the cameras are being opened again, from the one before for as long as
    /// it's still saving.
    pub(super) fn show_status(&self) -> Option<&Arc<Mutex<Status>>> {
        let old = || self.starting.as_ref().filter(|s| s.old_still_saving())?.old.as_ref();
        self.engine.as_ref().map(|e| &e.status).or_else(|| old().map(|o| &o.status))
    }

    /// Quitting: a podcast copy the engine before is making stops.
    pub(super) fn stop_old_podcast(&self) {
        if let Some(o) = self.starting.as_ref().and_then(|s| s.old.as_ref()) {
            o.podcast_stop.store(true, Ordering::Relaxed);
        }
    }

    /// (Re)start the engine in the background. The window carries on; the
    /// monitors say what's happening until it's ready.
    pub(super) fn start_engine(&mut self) {
        #[cfg(test)]
        if super::showtests::NO_CAMERAS.get() {
            return;
        }
        if let Some(s) = &mut self.starting {
            // Already starting: start again with these settings once it's up.
            self.restart_again = true;
            s.vcam |= self.engine.as_ref().is_some_and(|e| e.virtual_camera_on());
            return;
        }
        let old = self.engine.take();
        // (Record is still waiting for the last one to be saved: kept here
        // meanwhile, where it can be called off, and then by the new engine.)
        self.rec_waits |= old.as_ref().is_some_and(|e| std::mem::take(&mut e.status.lock_ok().rec_next));
        let saved = self.uploads.saved.clone();
        let vcam = old.as_ref().is_some_and(|e| e.virtual_camera_on()) || self.vcam_wanted;
        self.vcam_wanted = false;
        self.textures.clear();
        self.peak_hold.clear();
        self.engine_error = None;
        let (cfg, waker) = (self.cfg.clone(), self.waker.clone());
        let (tx, rx) = bounded(1);
        let before = old.as_ref().map(|e| Old { status: e.status.clone(), podcast_stop: e.podcast_stop.clone(), saved: Default::default() });
        let old_saved = before.as_ref().map(|o| o.saved.clone());
        let spawned = std::thread::Builder::new().name("starting".into()).spawn(move || {
            // The old one lets go of the cameras first.
            if let Some(mut e) = old {
                e.stop_and_save();
                saved.lock_ok().append(&mut e.status.lock_ok().saved_takes);
                // (Quitting waits for this, but not for a camera that hangs.)
                if let Some(s) = old_saved {
                    s.store(true, Ordering::SeqCst);
                }
                e.shutdown();
            }
            // (Screenshots of this screen: hold it a moment.)
            if let Some(secs) = std::env::var("CUTAWAY_UI_TEST_SLOW_START").ok().and_then(|v| v.parse::<f64>().ok()) {
                std::thread::sleep(Duration::from_secs_f64(secs.clamp(0.0, 30.0)));
            }
            let r = Engine::start(&cfg, waker.clone()).map_err(|e| format!("{e:#}"));
            if let Err(crossbeam_channel::SendError(Ok(mut e))) = tx.send(r) {
                // Nobody waiting (closing): don't leave it running.
                e.shutdown();
            }
            waker();
        });
        match spawned {
            Ok(_) => self.starting = Some(Starting { rx, since: Instant::now(), line: pick(), sources: self.cfg.sources.len(), vcam, old: before }),
            Err(e) => self.engine_error = Some(format!("couldn't start ({e})")),
        }
    }

    /// The engine arrived (or couldn't start).
    pub(super) fn tick_starting(&mut self, ctx: &egui::Context) {
        let Some(s) = &self.starting else { return };
        let got = match s.rx.try_recv() {
            Ok(r) => r,
            Err(crossbeam_channel::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(100));
                return;
            }
            Err(crossbeam_channel::TryRecvError::Disconnected) => Err("starting stopped unexpectedly".into()),
        };
        let vcam = s.vcam;
        self.starting = None;
        match got {
            Ok(mut e) => {
                e.youtube_event = self.youtube.clone();
                *self.remote_shared.program.lock_ok() = Some(e.program_preview.clone());
                self.engine = Some(e);
                self.engine_error = None;
                self.dropped = None;
                if self.restart_again {
                    // Settings changed again while it started.
                    self.restart_again = false;
                    self.vcam_wanted = vcam;
                    self.start_engine();
                    return;
                }
                if vcam {
                    self.set_virtual_camera(true);
                }
                if let Some(e) = self.engine.as_ref().filter(|_| std::mem::take(&mut self.rec_waits)) {
                    e.status.lock_ok().rec_next = true;
                    ctx.request_repaint();
                }
            }
            Err(e) => {
                if self.restart_again {
                    // The settings changed since: those might work.
                    self.restart_again = false;
                    self.vcam_wanted = vcam;
                    self.start_engine();
                    return;
                }
                self.engine_error = Some(e);
                // (Not whenever it does start: nobody would expect it then.)
                self.call_off_record();
            }
        }
    }

    /// Quitting: wait (a while) for an engine that's starting, so closing the
    /// app stops it properly. The last recording is always saved first.
    pub(super) fn finish_starting(&mut self) {
        self.stop_old_podcast();
        if let Some(mut e) = self.starting.take().and_then(|s| s.wait(Duration::from_secs(15))) {
            e.youtube_event = self.youtube.clone();
            self.engine = Some(e);
        }
    }

    pub(super) fn is_starting(&self) -> bool {
        self.starting.is_some()
    }

    /// The monitors while the engine starts: a slate with a line from the floor.
    pub(super) fn starting_screen(&self, ui: &mut egui::Ui) {
        let Some(s) = &self.starting else { return };
        let (title, sub) = LINES[s.line % LINES.len()];
        let area = ui.available_rect_before_wrap();
        let painter = ui.painter_at(area);
        // A clapperboard: striped top, slate below. The slate is black in
        // every look, so its writing keeps the dark look's colours.
        let slate = &super::theme::DARK;
        let w = (area.width() * 0.42).clamp(330.0, 460.0).min(area.width());
        let h = w * 0.62;
        let top = area.center().y - h * 0.62;
        let board = egui::Rect::from_min_size(egui::pos2(area.center().x - w / 2.0, top + h * 0.22), vec2(w, h * 0.78));
        let sticks = egui::Rect::from_min_size(egui::pos2(board.left(), top), vec2(w, h * 0.17));
        // The top stick claps open and shut.
        let t = s.since.elapsed().as_secs_f32();
        let open = (((t * 1.4).sin() + 1.0) * 0.5).powf(3.0) * 0.32;
        // (Artwork, the same in every look.)
        painter.rect_filled(board, CORNER, Color32::from_rgb(28, 31, 38));
        painter.rect_stroke(board, CORNER, Stroke::new(1.5, slate.line), egui::StrokeKind::Inside);
        let stripes = |r: egui::Rect, angle: f32| {
            let pivot = r.left_bottom();
            let rot = egui::emath::Rot2::from_angle(-angle);
            let map = |p: egui::Pos2| pivot + rot * (p - pivot);
            let n = 7;
            let sw = r.width() / n as f32;
            for k in 0..n {
                let x0 = r.left() + k as f32 * sw;
                let skew = r.height() * 0.6;
                let pts = vec![map(egui::pos2(x0, r.bottom())), map(egui::pos2(x0 + skew, r.top())), map(egui::pos2(x0 + skew + sw, r.top())), map(egui::pos2(x0 + sw, r.bottom()))];
                // (Black and white in every look.)
                let c = if k % 2 == 0 { Color32::from_gray(235) } else { Color32::from_gray(25) };
                painter.add(egui::Shape::convex_polygon(pts, c, Stroke::NONE));
            }
        };
        let base = egui::Rect::from_min_size(egui::pos2(board.left(), board.top() - h * 0.12), vec2(w, h * 0.12));
        stripes(base, 0.0);
        stripes(sticks.translate(vec2(0.0, base.top() - sticks.bottom())), open);
        // The slate's writing.
        let inner = board.shrink(18.0);
        painter.text(egui::pos2(inner.left(), inner.top()), egui::Align2::LEFT_TOP, "CUTAWAY", egui::FontId::monospace(TEXT_BODY), slate.text_dim);
        // The take that's next: restarting the cameras isn't a take (numbers audit #23).
        let take = format!("TAKE {}", self.takes_made + 1);
        painter.text(egui::pos2(inner.right(), inner.top()), egui::Align2::RIGHT_TOP, take, egui::FontId::monospace(TEXT_BODY), slate.text_dim);
        painter.text(egui::pos2(inner.center().x, inner.center().y - 6.0), egui::Align2::CENTER_CENTER, title, egui::FontId::proportional((w / 13.0).clamp(20.0, 32.0)), Color32::WHITE);
        painter.text(egui::pos2(inner.center().x, inner.center().y + 26.0), egui::Align2::CENTER_CENTER, sub, egui::FontId::proportional(TEXT_STATE), slate.text_dim);
        let what = match s.sources {
            0 => "Getting the studio ready".to_string(),
            1 => "Starting 1 camera".to_string(),
            n => format!("Starting {n} cameras"),
        };
        let dots = ".".repeat(1 + (t * 2.0) as usize % 3);
        painter.text(egui::pos2(inner.center().x, inner.bottom()), egui::Align2::CENTER_BOTTOM, format!("{what}{dots}"), egui::FontId::monospace(TEXT_BODY), slate.accent);
        ui.allocate_rect(area, egui::Sense::hover());
        ui.ctx().request_repaint_after(Duration::from_millis(33));
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use crate::engine::{compositor, guests, recorder::TakeReport};

    /// The app without its window, as when it's minimised: only `logic`
    /// runs. None where nothing can start (no graphics at all).
    struct Desk {
        app: App,
        ctx: egui::Context,
        frame: eframe::Frame,
    }

    impl Desk {
        fn new(cfg: Config) -> Option<Desk> {
            let ctx = egui::Context::default();
            let app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), cfg, None, None);
            let mut d = Desk { app, ctx, frame: eframe::Frame::_new_kittest() };
            d.until("the cameras are open", |a| a.engine.is_some() || a.engine_error.is_some());
            if let Some(e) = &d.app.engine_error {
                eprintln!("skipping: the engine can't start here ({e})");
                return None;
            }
            Some(d)
        }

        fn logic(&mut self) {
            eframe::App::logic(&mut self.app, &self.ctx, &mut self.frame);
        }

        fn until(&mut self, what: &str, f: impl Fn(&App) -> bool) {
            let t0 = Instant::now();
            while !f(&self.app) {
                assert!(t0.elapsed() < Duration::from_secs(90), "{what}: never");
                self.logic();
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        fn rec_next(&self) -> bool {
            self.app.engine.as_ref().is_some_and(|e| e.status.lock_ok().rec_next)
        }

        /// Record was pressed while the last recording is being saved.
        fn wait_to_record(&mut self) {
            let e = self.app.engine.as_ref().unwrap();
            let mut st = e.status.lock_ok();
            st.rec = RecState::Finalizing { folder: PathBuf::new(), step: "Saving".into(), done: 0.5, left_mb: 0 };
            st.rec_next = true;
        }

        fn said(&self, text: &str) -> bool {
            self.app.toasts.iter().any(|t| t.text.contains(text))
        }
    }

    fn a_show() -> Config {
        let mut cfg = Config::default();
        (cfg.program.width, cfg.program.height, cfg.program.fps) = (320, 180, 15);
        cfg.sources = vec![crate::config::SourceConfig { name: "Bars".into(), device: "test:smpte".into(), width: 320, height: 180, fps: 15, ..Default::default() }];
        cfg.output.folder = std::env::temp_dir().join(format!("cutaway-desk-{}", std::process::id()));
        cfg.ui.check_updates = false;
        cfg.ui.profile = "Friday".into();
        cfg
    }

    const CALLED_OFF: &str = "The next recording won't start by itself now";

    /// Record, pressed while the last recording is saved, waits through the
    /// cameras being opened again (a setting was changed), can be called off
    /// meanwhile, and never follows into another show.
    #[test]
    fn a_waiting_record_can_be_called_off_and_stays_with_its_show() {
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let Some(mut d) = Desk::new(a_show()) else { return };
        let up = |a: &App| a.engine.is_some();

        // Carried over: nobody called it off.
        d.wait_to_record();
        d.app.start_engine();
        assert!(d.app.engine.is_none() && d.app.record_waits(), "still waiting, with the cameras closed");
        assert_eq!(d.app.change_waiting_record(&Toggle::On), Some(true));
        d.until("the cameras are open again", up);
        assert!(d.rec_next() && !d.app.rec_waits, "the new one has it now");

        // Called off while they open: Record or Stop, from anywhere.
        d.wait_to_record();
        d.app.start_engine();
        assert_eq!(d.app.run_action(Action::Record(Toggle::Off)), Ok("Recording won't start".into()));
        assert!(d.said(CALLED_OFF) && !d.app.record_waits());
        assert_eq!(d.app.change_waiting_record(&Toggle::Off), None);
        d.until("the cameras are open again", up);
        assert!(!d.rec_next() && !d.app.record_waits());

        // Another show, which has other pictures: it's called off, and said.
        for restarts in [false, true] {
            d.app.toasts.clear();
            d.wait_to_record();
            let mut other = d.app.cfg.clone();
            other.ui.profile = format!("{} again", other.ui.profile);
            other.program.fps += restarts as u32 * 10;
            let ctx = d.ctx.clone();
            d.app.apply_settings_as(other, &ctx, true).unwrap();
            assert_eq!(d.app.engine.is_none(), restarts);
            d.app.toast("Switched to \"Saturday\"".into(), false);
            assert!(!d.app.record_waits() && d.said(CALLED_OFF) && d.said("Switched to"), "restarts: {restarts}");
            d.until("the cameras are open again", up);
            assert!(!d.rec_next());
        }
        // The same show changed keeps it.
        d.wait_to_record();
        let (same, ctx) = (d.app.cfg.clone(), d.ctx.clone());
        d.app.apply_settings_as(same, &ctx, true).unwrap();
        assert!(d.rec_next());
        d.app.engine.take().unwrap().shutdown();
    }

    /// A camera that never closes, until the test is over. (A minute at most,
    /// so a test that fails doesn't hang.)
    fn stuck(over: crossbeam_channel::Receiver<()>) {
        let _ = over.recv_timeout(Duration::from_secs(60));
    }

    /// Quit while the cameras are being opened again and the last recording is
    /// still being saved: it asks first, and however long the saving takes,
    /// it's waited for. A camera that hangs isn't, and nor is a podcast copy.
    #[test]
    fn quitting_waits_for_a_recording_saved_while_the_cameras_reopen() {
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let Some(mut d) = Desk::new(a_show()) else { return };
        let (save, saving) = crossbeam_channel::bounded(1);
        let (over, hangs) = crossbeam_channel::bounded(0);
        let (closed, closes) = crossbeam_channel::bounded(1);
        let (status, stops) = {
            let e = d.app.engine.as_ref().unwrap();
            e.save_until(saving, TakeReport { folder: "Take_1".into(), ..Default::default() });
            e.sources[0].input.on_close(move || {
                stuck(hangs);
                let _ = closed.send(());
            });
            (e.status.clone(), e.podcast_stop.clone())
        };
        d.app.start_engine();
        assert!(d.app.engine.is_none() && d.app.saving());
        assert_eq!(d.app.busy().as_deref(), Some("saving the last recording (50%)"));

        // The window's close button asks.
        let mut closing = egui::RawInput::default();
        closing.viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
        let ctx = d.ctx.clone();
        ctx.begin_pass(closing);
        d.app.close_guard(&ctx);
        let _ = ctx.end_pass();
        // (Windows' own tests may have a shutdown under way: that never asks.)
        assert!(d.app.confirm == Some(Confirm::Quit) || cfg!(windows));

        // Quit, with YouTube still to be told something.
        d.app.google_jobs.borrow_mut().ask_nothing();
        d.app.rec_waits = true;
        assert!(d.app.stays_for_youtube() || cfg!(windows));
        assert!((stops.load(std::sync::atomic::Ordering::Relaxed) && !d.app.rec_waits) || cfg!(windows), "no podcast copy, and no new recording");
        d.app.leaving = None;
        assert_eq!(d.app.leaving_words(&Default::default()), "Saving your recording…");

        // With no patience at all for the cameras, it still waits.
        let slow = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            save.send(()).unwrap();
        });
        assert!(d.app.starting.as_ref().unwrap().wait(Duration::ZERO).is_none());
        assert!(closes.is_empty(), "the camera is still stuck, and isn't waited for");
        assert!(matches!(status.lock_ok().rec, RecState::Idle), "saved before Cutaway goes on");
        assert_eq!(d.app.uploads.saved.lock_ok().len(), 1, "and what was to go up is known, whatever the camera does");
        assert!(!d.app.saving() && d.app.busy().is_none());
        slow.join().unwrap();
        drop(over);
        d.until("the cameras are open again", |a| a.engine.is_some());
        d.app.engine.take().unwrap().shutdown();
    }

    /// A take of one file in `dir`.
    #[cfg(not(windows))]
    fn a_take(dir: &std::path::Path) -> TakeReport {
        let _ = std::fs::remove_dir_all(dir);
        let folder = dir.join("Take_2026-12-30_19-00-00");
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("Program.mp4");
        std::fs::write(&file, "x").unwrap();
        TakeReport { folder, files: vec![(file, 1)], ..Default::default() }
    }

    #[cfg(not(windows))]
    fn uploading() -> crate::config::UploadConfig {
        crate::config::UploadConfig { refresh_token: "r1".into(), granted: vec!["drive".into()], drive: true, automatic: true, ..Default::default() }
    }

    #[cfg(not(windows))]
    fn has(file: &std::path::Path, text: &str) -> bool {
        std::fs::read_to_string(file).is_ok_and(|t| t.contains(text))
    }

    /// The whole way out, while the cameras are being opened again: the
    /// settings are written while the last recording is still being saved, and
    /// its upload is kept though the cameras never start.
    #[cfg(not(windows))]
    #[test]
    fn quitting_while_the_cameras_reopen_keeps_the_settings_and_the_upload() {
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let mut cfg = a_show();
        cfg.upload = uploading();
        let Some(mut d) = Desk::new(cfg) else { return };
        let dir = std::env::temp_dir().join(format!("cutaway-reopen-{}", std::process::id()));
        let take = a_take(&dir);
        let (settings, queue) = (dir.join("cutaway.toml"), dir.join("uploads.json"));
        d.app.save_path = Some(settings.clone());
        d.app.uploads.load(queue.clone());
        let (save, saving) = crossbeam_channel::bounded(1);
        let stops = {
            let e = d.app.engine.as_ref().unwrap();
            e.save_until(saving, take);
            e.podcast_stop.clone()
        };
        // (Too small to start.)
        let width = std::mem::replace(&mut d.app.cfg.program.width, 0);
        d.app.start_engine();
        d.app.cfg.program.width = width;
        d.app.cfg.schedule.title = "Changed just before quitting".into();
        d.app.cfg_dirty = true;
        // A slow drive: done only once the settings are on disk.
        let slow = std::thread::spawn(move || {
            let t0 = Instant::now();
            while !has(&settings, "Changed just before quitting") && t0.elapsed() < Duration::from_secs(60) {
                std::thread::sleep(Duration::from_millis(10));
            }
            save.send(()).unwrap();
            has(&settings, "Changed just before quitting")
        });
        eframe::App::on_exit(&mut d.app);
        assert!(slow.join().unwrap(), "the settings don't wait for the recording");
        assert!(has(&queue, "Program.mp4") && stops.load(std::sync::atomic::Ordering::Relaxed));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Quit with a camera whose driver never lets go: by then the settings and
    /// the uploads still to go are on disk, Windows may carry on, and Cutaway
    /// closes all the same. (Not on Windows: its own test of a shutdown shares
    /// `SESSION` with this one.)
    #[cfg(not(windows))]
    #[test]
    fn a_stuck_camera_loses_nothing_and_never_keeps_cutaway_open() {
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let mut cfg = a_show();
        cfg.upload = uploading();
        let Some(mut d) = Desk::new(cfg) else { return };
        let dir = std::env::temp_dir().join(format!("cutaway-stuck-{}", std::process::id()));
        let take = a_take(&dir);
        let (settings, queue) = (dir.join("cutaway.toml"), dir.join("uploads.json"));
        d.app.save_path = Some(settings.clone());
        d.app.uploads.load(queue.clone());
        d.app.cfg.schedule.title = "Changed just before quitting".into();
        d.app.cfg_dirty = true;

        let (over, hangs) = crossbeam_channel::bounded(0);
        let (tell, told) = crossbeam_channel::bounded(1);
        let camera = {
            let e = d.app.engine.as_ref().unwrap();
            e.status.lock_ok().saved_takes.push(take);
            e.sources[0].input.on_close(move || {
                let _ = tell.send((has(&settings, "Changed just before quitting"), has(&queue, "Program.mp4"), crate::platform::quit::SESSION.is_saved()));
                stuck(hangs);
            });
            Arc::downgrade(&e.sources[0].input)
        };
        crate::platform::quit::SESSION.begin_again();
        eframe::App::on_exit(&mut d.app);
        assert_eq!(told.try_recv(), Ok((true, true, true)), "settings, uploads and Windows, all before the camera closes");
        assert!(camera.strong_count() > 0, "closed, with the camera still stuck");
        drop(over);
        let t0 = Instant::now();
        while camera.strong_count() > 0 {
            assert!(t0.elapsed() < Duration::from_secs(60), "the engine never went");
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Quit while live and not recording: the window doesn't say it's saving
    /// a recording there isn't.
    #[test]
    fn quitting_while_only_live_never_says_its_saving_a_recording() {
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let mut cfg = a_show();
        cfg.streaming.destinations = vec![crate::config::StreamDestination { name: "Nowhere".into(), service: crate::config::Service::CustomRtmp, server: format!("rtmp://127.0.0.1:{}/live", crate::util::free_tcp_port()), key: "k".into(), enabled: true, ..Default::default() }];
        cfg.streaming.record_when_live = false;
        let Some(mut d) = Desk::new(cfg) else { return };
        d.app.run_action(Action::Live(Toggle::On)).unwrap();
        let l = leaving::Leaving::default();
        assert_eq!(d.app.leaving_words(&l), "Ending your live stream…");
        let (save, saving) = crossbeam_channel::bounded(1);
        d.app.engine.as_ref().unwrap().save_until(saving, Default::default());
        assert_eq!(d.app.leaving_words(&l), "Saving your recording…", "one from before that isn't saved yet");
        save.send(()).unwrap();
        d.app.engine.take().unwrap().shutdown();
    }

    /// The Mac logs out while the window is up for YouTube: the event still
    /// gets its few seconds to end. (Not on Windows, which never waits for it:
    /// its own test of a shutdown shares `SESSION` with this one.)
    #[cfg(not(windows))]
    #[test]
    fn logging_out_while_youtube_is_told_still_ends_the_event() {
        use crate::engine::youtube_event::tests::{event, show};
        use crate::net::youtube_live::{tests::{ends, fake_event, quick}, Patience};
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let Some(mut d) = Desk::new(a_show()) else { return };
        let (port, log, _) = fake_event(serde_json::json!({"items": []}), &["live"]);
        d.app.youtube = event(port, Default::default(), Patience { first: Duration::from_millis(500), ..quick() });
        let cfg = show(crate::config::Service::Youtube);
        d.app.youtube.going_live(&cfg, &d.app.waker);
        d.app.youtube.stopped(&cfg, &d.app.waker);
        d.app.leaving = Some(Default::default());
        d.app.leave_youtube();
        assert_eq!((ends(&log), d.app.youtube.busy()), (1, false));
        d.app.engine.take().unwrap().shutdown();
    }

    /// One pass of closing, drawn: what it says, and whether the window closes.
    #[cfg(not(windows))]
    fn closing_pass(d: &mut Desk) -> (String, bool) {
        fn words(s: &egui::Shape, all: &mut String) {
            match s {
                egui::Shape::Text(t) => *all += &format!("{} ", t.galley.text()),
                egui::Shape::Vec(v) => v.iter().for_each(|s| words(s, all)),
                _ => {}
            }
        }
        let (ctx, app) = (d.ctx.clone(), &mut d.app);
        let out = ctx.run_ui(egui::RawInput::default(), |ui| {
            app.tick_leaving(ui.ctx());
            app.leaving_card(ui.ctx());
        });
        let mut all = String::new();
        out.shapes.iter().for_each(|s| words(&s.shape, &mut all));
        (all, out.viewport_output[&egui::ViewportId::ROOT].commands.contains(&egui::ViewportCommand::Close))
    }

    /// Quitting straight after a show with an event: once it has ended, the
    /// window closes by itself. Offline, it stays to say that the event may
    /// still be on air, until Quit is pressed or Windows shuts down. (Not on
    /// Windows: its own test of a shutdown shares `SESSION` with this one.)
    #[cfg(not(windows))]
    #[test]
    fn quitting_never_leaves_an_event_on_air_without_saying_so() {
        use crate::engine::youtube_event::tests::{event, nobody, show};
        use crate::net::youtube_live::tests::{ends, fake_event, quick};
        use crate::platform::quit::SESSION;
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let Some(mut d) = Desk::new(a_show()) else { return };
        SESSION.begin_again();
        assert!(!d.app.stays_for_youtube(), "no event: closes at once");
        let (port, log, _) = fake_event(serde_json::json!({"items": []}), &["live"]);
        let cfg = show(crate::config::Service::Youtube);
        for online in [true, false] {
            d.app.youtube = event(if online { port } else { nobody() }, Default::default(), quick());
            d.app.youtube.going_live(&cfg, &d.app.waker);
            d.app.youtube.stopped(&cfg, &d.app.waker);
            (d.app.leaving, d.app.quit_ok) = (None, false);
            assert!(d.app.stays_for_youtube());
            let t0 = Instant::now();
            let closes = loop {
                let (_, closes) = closing_pass(&mut d);
                if !d.app.wants_the_window() {
                    break closes;
                }
                assert!(t0.elapsed() < Duration::from_secs(60), "never done");
                std::thread::sleep(Duration::from_millis(10));
            };
            assert_eq!(closes, online);
        }
        assert_eq!(ends(&log), 1);
        // (Twice: a window's first pass only measures.)
        closing_pass(&mut d);
        let (says, closes) = closing_pass(&mut d);
        assert!(says.contains("Check YouTube Studio") && says.contains("the YouTube event \"Show 12\" has ended"), "{says}");
        assert!(!closes && !d.app.stays_for_youtube(), "it stays, and the window's own button still closes it");
        // Windows shuts down with the card up: it isn't held.
        let windows = std::thread::spawn(|| SESSION.end(Duration::from_secs(60)));
        let t0 = Instant::now();
        while !closing_pass(&mut d).1 {
            assert!(t0.elapsed() < Duration::from_secs(60), "Windows waits for the card");
            std::thread::sleep(Duration::from_millis(10));
        }
        SESSION.saved();
        assert!(windows.join().unwrap());
        SESSION.begin_again();
        d.app.engine.take().unwrap().shutdown();
    }

    /// After Stop, the desk says that the event isn't over yet, and then that
    /// it is. A show without an event says neither.
    #[test]
    fn after_stop_its_said_that_the_event_isnt_over_yet() {
        use crate::engine::youtube_event::tests::{event, show};
        use crate::net::youtube_live::tests::{channel, fake_channel, quick};
        const KEEP: &str = "Keep Cutaway open until the YouTube event has ended";
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let Some(mut d) = Desk::new(a_show()) else { return };
        let on = channel(&["active"], &[]);
        let (port, _, _) = fake_channel(serde_json::json!({"items": []}), &["live"], on.clone());
        d.app.youtube = event(port, Default::default(), quick());
        for with_event in [false, true] {
            d.app.toasts.clear();
            let mut cfg = show(crate::config::Service::Youtube);
            if !with_event {
                cfg.schedule = Default::default();
            }
            d.app.cfg.schedule = cfg.schedule.clone();
            d.app.youtube.going_live(&cfg, &d.app.waker);
            d.app.youtube_news();
            assert!(!d.said("YouTube"));
            d.app.youtube.stopped(&cfg, &d.app.waker);
            d.app.youtube_news();
            assert_eq!(d.said(KEEP), with_event);
        }
        d.app.toasts.clear();
        d.app.youtube_news();
        assert!(!d.said("YouTube"), "once");
        *on.picture.lock_ok() = vec!["inactive".into()];
        d.until("it's said to be over", |a| a.toasts.iter().any(|t| t.text == "The YouTube event \"Show 12\" has ended" && !t.error));
        assert!(d.app.cfg.schedule.youtube_done);
        d.app.engine.take().unwrap().shutdown();
    }

    /// The Mac restarts in the middle of a show: nobody stopped it, so the
    /// event is left open to carry on with. Stop is still Stop.
    #[test]
    fn a_mac_restarting_mid_show_leaves_the_event_open() {
        use crate::engine::youtube_event::tests::{event, show};
        use crate::net::{open_events::OpenEvents, youtube_live::tests::{ends, fake_event, quick}};
        use crate::platform::quit::LOGGING_OUT;
        use std::sync::atomic::Ordering::SeqCst;
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let mut cfg = a_show();
        cfg.streaming.destinations = vec![crate::config::StreamDestination { name: "Nowhere".into(), service: crate::config::Service::CustomRtmp, server: format!("rtmp://127.0.0.1:{}/live", crate::util::free_tcp_port()), key: "k".into(), enabled: true, ..Default::default() }];
        cfg.streaming.record_when_live = false;
        cfg.upload = show(crate::config::Service::Youtube).upload;
        let Some(mut d) = Desk::new(cfg) else { return };
        let (port, log, _) = fake_event(serde_json::json!({"items": []}), &["live"]);
        for restarting in [true, false] {
            let open = OpenEvents::default();
            let yt = event(port, open.clone(), quick());
            let e = d.app.engine.as_mut().unwrap();
            e.youtube_event = yt.clone();
            e.start_stream().unwrap();
            // (As if it had been to YouTube, with its event.)
            yt.going_live(&show(crate::config::Service::Youtube), &d.app.waker);
            e.status.lock_ok().stream.been_on_youtube = true;
            LOGGING_OUT.store(restarting, SeqCst);
            e.stop_stream();
            LOGGING_OUT.store(false, SeqCst);
            d.until("the stream has ended", |a| !a.engine.as_ref().unwrap().status.lock_ok().stream.stopping);
            assert!(yt.wait_ended(Duration::from_secs(60)));
            assert_eq!((ends(&log), open.get("ev1").is_some_and(|e| !e.stopped)), (!restarting as usize, restarting));
        }
        d.app.engine.take().unwrap().shutdown();
    }

    /// Undoing "Switch to…" while YouTube is still being asked about this
    /// show's event waits too, as switching does: the answer would go in the
    /// other show.
    #[test]
    fn undoing_a_show_switch_waits_for_youtube() {
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let Some(mut d) = Desk::new(a_show()) else { return };
        let ctx = d.ctx.clone();
        let mut before = d.app.snapshot(undo::Kind::Show, "Switch to \"Friday\"");
        before.cfg.ui.profile = "Thursday".into();
        d.app.history.record(before);
        d.app.google_jobs.borrow_mut().ask_nothing();
        d.app.undo(&ctx);
        assert!(d.said("still talking to YouTube") && d.app.cfg.ui.profile == "Friday");
        assert!(d.app.history.can_undo().is_some(), "it can be undone in a moment");
        d.app.engine.take().unwrap().shutdown();
    }

    /// Going live from the phone, or on time, with the window minimised:
    /// uploads wait from then on, and carry on when it ends.
    #[test]
    fn uploads_wait_while_live_though_the_window_is_minimised() {
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let mut cfg = a_show();
        // (Nobody answers there: it's live all the same, and keeps trying.)
        cfg.streaming.destinations = vec![crate::config::StreamDestination { name: "Nowhere".into(), service: crate::config::Service::CustomRtmp, server: format!("rtmp://127.0.0.1:{}/live", crate::util::free_tcp_port()), key: "k".into(), enabled: true, ..Default::default() }];
        cfg.streaming.record_when_live = false;
        let Some(mut d) = Desk::new(cfg) else { return };
        let paused = |a: &App| a.uploads.paused.load(std::sync::atomic::Ordering::Relaxed);
        d.logic();
        assert!(!paused(&d.app));
        d.app.run_action(Action::Live(Toggle::On)).unwrap();
        assert!(d.app.engine.as_ref().unwrap().is_streaming());
        d.logic();
        assert!(paused(&d.app), "the stream has the connection");
        d.app.run_action(Action::Live(Toggle::Off)).unwrap();
        d.until("they carry on", |a| !paused(a));
        d.app.engine.take().unwrap().shutdown();
    }
}
