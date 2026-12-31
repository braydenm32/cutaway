//! Quitting while YouTube still has to be told something: the scheduled
//! event is to be ended, or one is just being made. The recording and the
//! settings are saved first; then the window stays, saying so, rather than
//! hanging. What can't be done in time is said before it closes, and kept for
//! the next start (`net::open_events`).

use super::*;
use crate::platform::quit::SESSION;

/// How long the window stays for YouTube, once everything's saved. (Longer
/// than YouTube may take to notice the picture has stopped: `Patience::lag`.)
const PATIENCE: Duration = Duration::from_secs(200);
/// The same with no window to say it in (a Mac logging out).
const AT_EXIT: Duration = Duration::from_secs(8);
/// How long cameras, sound devices and controllers get to close, last of all.
pub(super) const LET_GO: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(super) struct Leaving {
    /// Since when the recording is finished (and the settings are saved).
    safe: Option<Instant>,
    /// Nothing more to wait for: Cutaway is closing.
    done: bool,
    /// It couldn't be ended: what may still be open. The window stays to say so.
    still_open: Option<String>,
}

/// What it's doing, for the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Saving,
    /// Only the stream is ending: there's no recording.
    Stopping,
    Ending,
    Making,
}

impl Step {
    fn words(self) -> (&'static str, &'static str) {
        match self {
            Step::Saving => ("Saving your recording…", "Then the YouTube event is ended, and Cutaway closes."),
            Step::Stopping => ("Ending your live stream…", "Then the YouTube event is ended, and Cutaway closes."),
            Step::Ending => ("Ending the YouTube event…", "Everything's saved. YouTube can take a few minutes to notice that your show has stopped. Quit now leaves the event open until Cutaway next starts."),
            Step::Making => ("Finishing with YouTube…", "Everything's saved. Cutaway closes by itself when your scheduled stream is done."),
        }
    }
}

impl Leaving {
    /// One look: whether to close now. `saving`: a recording or the stream
    /// is still being finished. `youtube`: something's still to be done there.
    fn look(&mut self, saving: bool, youtube: bool, now: Instant) -> bool {
        if saving {
            self.safe = None;
        } else {
            let safe = *self.safe.get_or_insert(now);
            self.done |= !youtube || now - safe >= PATIENCE;
        }
        self.done
    }
}

/// Let go of `what` on a thread of its own, and wait `most` for that. False:
/// it's stuck (a driver, say), and goes when Cutaway does.
pub(super) fn let_go<T: Send + 'static>(what: T, most: Duration) -> bool {
    let Ok(closing) = std::thread::Builder::new().name("closing".into()).spawn(move || drop(what)) else { return true };
    let until = Instant::now() + most;
    while !closing.is_finished() {
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

impl App {
    /// There's something YouTube still has to be told.
    pub(super) fn youtube_waits(&self) -> bool {
        self.youtube.busy() || self.google_jobs.borrow().scheduling()
    }

    /// Quitting should come through the window: it stays for YouTube.
    pub(super) fn wants_the_window(&self) -> bool {
        self.leaving.as_ref().map_or_else(|| self.youtube_waits(), |l| !l.done)
    }

    /// Asked to close: whether the window stays a moment for YouTube. Never
    /// when Windows is shutting down.
    pub(super) fn stays_for_youtube(&mut self) -> bool {
        if SESSION.is_ending() || crate::forget::wanted() {
            return false;
        }
        if let Some(l) = &self.leaving {
            return !l.done;
        }
        if !self.youtube_waits() {
            return false;
        }
        self.leaving = Some(Leaving::default());
        self.quit_ok = true;
        if let Some(e) = &self.engine {
            // (As at any quit: a podcast copy under way stops, and Record
            // pressed while saving starts nothing.)
            if !e.is_recording() {
                e.stop_podcast();
            }
            e.status.lock_ok().rec_next = false;
        }
        // (The same while the cameras are being opened again.)
        self.stop_old_podcast();
        self.rec_waits = false;
        true
    }

    /// Every pass while it's closing: stop, save, then close once YouTube
    /// knows. If it couldn't be told, the card says so first.
    pub(super) fn tick_leaving(&mut self, ctx: &egui::Context) {
        let Some(mut l) = self.leaving.take() else { return };
        if !l.done {
            let mut saving = self.saving();
            if let Some(e) = &self.engine {
                if e.is_streaming() {
                    e.stop_stream();
                }
                if e.is_recording() {
                    e.stop_recording();
                    saving = true;
                }
            }
            saving |= self.show_status().is_some_and(|st| st.lock_ok().stream.stopping);
            // (In case it never gets to the end of this.)
            if self.cfg_dirty || self.scenes_dirty {
                self.save_config();
            }
            if !saving && l.safe.is_none() {
                self.youtube.closing();
            }
            if l.look(saving, self.youtube_waits(), Instant::now()) || SESSION.is_ending() {
                l.done = true;
                l.still_open = self.youtube.left_on_air();
                if l.still_open.is_none() || SESSION.is_ending() {
                    ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
                } else {
                    // (Quit from the Dock, minimised: it has to be seen.)
                    ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Focus);
                }
            }
            ctx.request_repaint_after(Duration::from_millis(100));
        } else if l.still_open.is_some() && SESSION.is_ending() {
            // (Windows shutting down never waits for the card.)
            ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
        }
        self.leaving = Some(l);
    }

    fn leaving_step(&self, l: &Leaving) -> Step {
        match l.safe {
            None if self.saving() || self.engine.as_ref().is_some_and(|e| e.is_recording()) => Step::Saving,
            None => Step::Stopping,
            Some(_) if self.google_jobs.borrow().scheduling() && !self.youtube.busy() => Step::Making,
            Some(_) => Step::Ending,
        }
    }

    #[cfg(test)]
    pub(super) fn leaving_words(&self, l: &Leaving) -> &'static str {
        self.leaving_step(l).words().0
    }

    /// What it's waiting for, over the window.
    pub(super) fn leaving_card(&mut self, ctx: &egui::Context) {
        let Some(l) = &self.leaving else { return };
        if let Some(names) = l.still_open.clone() {
            let mut quit = false;
            egui::Modal::new(egui::Id::unique("leaving")).show(ctx, |ui| {
                ui.set_width(360.0);
                ui.heading("Check YouTube Studio");
                ui.label(format!("Cutaway couldn't make sure that {names} has ended, so viewers may still see it as live. End it in YouTube Studio. Cutaway looks again the next time it starts. Your recording and settings are saved."));
                ui.add_space(10.0);
                quit = ui.button("Quit").clicked();
            });
            if quit {
                ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
            }
            return;
        }
        let step = self.leaving_step(l);
        // (Not at once: it comes up where Quit was, for a second click.)
        let can_quit = l.safe.is_some_and(|t| t.elapsed() > Duration::from_secs(1));
        let (title, body) = step.words();
        // (How far it has got, when a slow drive holds it up.)
        let slow = self.show_status().and_then(|st| match &st.lock_ok().rec {
            rec @ RecState::Finalizing { left_mb: 1.., .. } => rec.saving_line(None),
            _ => None,
        });
        let mut quit = false;
        egui::Modal::new(egui::Id::unique("leaving")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(20.0));
                ui.heading(title);
            });
            ui.label(body);
            if let Some(slow) = slow {
                ui.label(RichText::new(slow).color(TEXT_DIM()));
            }
            if !matches!(step, Step::Saving | Step::Stopping) {
                ui.add_space(10.0);
                let hint = if step == Step::Ending { "The event stays open on YouTube for now. Cutaway ends it the next time it starts, or end it in YouTube Studio" } else { "The event may still be made on YouTube: look in YouTube Studio" };
                quit = ui.add_enabled(can_quit, egui::Button::new("Quit now")).on_hover_text(hint).clicked();
            }
        });
        if quit {
            if let Some(l) = &mut self.leaving {
                l.done = true;
            }
            ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
        }
    }

    /// The window has gone, and the recording and the settings are safe: the
    /// last of what YouTube has to be told, and what came of it kept.
    pub(super) fn leave_youtube(&mut self) {
        // (With the window it has had its time already, unless a Mac logging
        // out cut that short; Windows shutting down doesn't wait for the
        // internet.)
        if !self.leaving.as_ref().is_some_and(|l| l.done) && !SESSION.is_ending() && !crate::forget::wanted() {
            self.youtube.closing();
            let until = Instant::now() + AT_EXIT;
            while self.youtube_waits() && !SESSION.is_ending() && Instant::now() < until {
                self.last_answers();
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        self.last_answers();
        self.youtube_news();
        if self.cfg_dirty && !crate::forget::wanted() {
            self.save_config();
            // (On disk before Cutaway closes; a save that failed is tried again.)
            self.saver.finish();
            if let Some((e, _)) = self.saver.take_failure() {
                eprintln!("Couldn't save settings: {e}");
            }
        }
    }

    /// What YouTube has answered, with no page left to show it.
    fn last_answers(&mut self) {
        let answers = self.google_jobs.borrow_mut().answers();
        for a in answers {
            eprintln!("{}", a.put_in(&mut self.cfg).0);
            self.cfg_dirty = true;
        }
    }

    /// What became of the scheduled YouTube event (engine/youtube_event.rs).
    pub(super) fn youtube_news(&mut self) {
        let on = self.youtube.on_show();
        if std::mem::replace(&mut self.event_on, on) && !on && self.leaving.is_none() && self.youtube.busy() {
            self.toast("Keep Cutaway open until the YouTube event has ended. YouTube can take a few minutes to notice that you've stopped.".into(), false);
        }
        for n in self.youtube.take_news() {
            let mine = n.over && self.cfg.schedule.youtube_id == n.id && !self.cfg.schedule.youtube_done;
            if mine {
                self.cfg.schedule.youtube_done = true;
                self.cfg_dirty = true;
            }
            if let Some(text) = n.log {
                if mine && n.say.is_none() && self.leaving.is_none() {
                    self.toast(text.clone(), false);
                }
                match &self.engine {
                    Some(e) => e.status.lock_ok().push(LogLevel::Info, text),
                    None => eprintln!("{text}"),
                }
            }
            if let Some((text, problem)) = n.say {
                self.toast(text, problem);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Quitting waits for YouTube only once the recording is safe, and never
    /// for long.
    #[test]
    fn closing_saves_first_and_waits_for_youtube_only_so_long() {
        let t = Instant::now();
        let s = |n| t + Duration::from_secs(n);
        let mut l = Leaving::default();
        assert!(!l.look(true, true, s(0)) && !l.look(true, false, s(500)), "however long the recording takes");
        // (YouTube may take its three minutes to notice the picture has gone.)
        let lag = crate::net::youtube_live::Patience::default().lag.as_secs();
        assert!(!l.look(false, true, s(501)) && !l.look(false, true, s(501 + lag + 10)));
        assert!(l.look(false, true, s(702)), "YouTube has had long enough");
        let mut l = Leaving::default();
        assert!(!l.look(false, true, s(0)));
        assert!(l.look(false, false, s(1)), "done: closes at once");
    }
}
