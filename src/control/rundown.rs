//! The rundown: the show's running order, one segment at a time. Going to
//! a segment takes its scene and runs its cues; the producer sees how long
//! it has left and whether the show is running over or under.

use crate::config::Segment;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub enum RundownCmd {
    /// The first segment (starts the show clock).
    Start,
    Next,
    Previous,
    /// A segment by number (from 0) or name.
    Go(super::Target),
    Stop,
}

impl RundownCmd {
    pub fn parse(s: &str) -> RundownCmd {
        match s.trim().to_lowercase().as_str() {
            "" | "next" => RundownCmd::Next,
            "start" | "first" | "top" => RundownCmd::Start,
            "previous" | "prev" | "back" => RundownCmd::Previous,
            "stop" | "end" | "off" => RundownCmd::Stop,
            _ => RundownCmd::Go(super::Target::parse(s)),
        }
    }
}

/// Where the show is, for the window, the remote and the Stream Deck.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RundownStatus {
    pub index: Option<usize>,
    /// The one running was taken out of the list: `index` is where it was
    /// (the next one's place, or the end).
    pub removed: bool,
    pub name: String,
    pub notes: String,
    pub next: Option<String>,
    /// Seconds into this segment.
    pub elapsed: f64,
    /// Seconds planned for it (0: open-ended).
    pub planned: f64,
    /// Seconds over (+) or under (-) the plan for the show so far.
    pub drift: f64,
    /// Seconds since the show (the first segment) started.
    pub show: f64,
    pub count: usize,
}

#[derive(Default)]
pub struct Rundown {
    current: Option<usize>,
    started: Option<Instant>,
    show_started: Option<Instant>,
    /// Finished segments and how long they really ran.
    done: Vec<(usize, Duration)>,
    /// The segment running, once it's been taken out of the list: the show
    /// is still in it until the next one. `current` is then where it was.
    removed: Option<Segment>,
    /// Finished ones taken out of the list, and how long they ran.
    done_removed: Vec<(Segment, Duration)>,
}

impl Rundown {
    /// Where a command goes: Some(Some(i)) to segment i, Some(None) to
    /// stop, None for nowhere (the end, or no such segment).
    pub fn target(&self, cmd: &RundownCmd, segments: &[Segment]) -> Option<Option<usize>> {
        let n = segments.len();
        if n == 0 {
            return None;
        }
        match cmd {
            RundownCmd::Start => Some(Some(0)),
            RundownCmd::Next => match self.current {
                None => Some(Some(0)),
                // (Taken out of the list: on to the one that came after it.)
                Some(i) if self.removed.is_some() => (i < n).then_some(Some(i)),
                Some(i) if i + 1 < n => Some(Some(i + 1)),
                Some(_) => None,
            },
            // (Segments may have been removed since: stay inside the list.)
            RundownCmd::Previous => match self.current {
                Some(i) if i > 0 => Some(Some((i - 1).min(n - 1))),
                _ => None,
            },
            RundownCmd::Go(t) => {
                let names: Vec<String> = segments.iter().map(|s| s.name.clone()).collect();
                t.find(&names).map(Some)
            }
            RundownCmd::Stop => self.current.map(|_| None),
        }
    }

    /// Move to segment `to` (None: stop) now.
    pub fn go(&mut self, to: Option<usize>) {
        let now = Instant::now();
        if let (Some(i), Some(s)) = (self.current, self.started) {
            match self.removed.take() {
                Some(seg) => self.done_removed.push((seg, now - s)),
                None => self.done.push((i, now - s)),
            }
        }
        match to {
            Some(i) => {
                if self.current.is_none() {
                    // Not running: a fresh show.
                    self.show_started = Some(now);
                    self.done.clear();
                    self.done_removed.clear();
                }
                self.current = Some(i);
                self.started = Some(now);
            }
            None => {
                self.current = None;
                self.started = None;
            }
        }
    }

    /// The list was edited (`old` into `new`: added to, removed from, moved,
    /// undone…): the segment running, and those finished, stay the same ones
    /// wherever they are now. One taken out while it runs stays "now" until
    /// the next; put back (Undo), it's in the list again.
    pub fn follow(&mut self, old: &[Segment], new: &[Segment]) {
        let find = |uid: u64| new.iter().position(|s| s.uid == uid && uid != 0);
        if let Some(i) = self.current {
            let running = self.removed.take().or_else(|| old.get(i).cloned());
            match running.as_ref().and_then(|s| find(s.uid)) {
                Some(at) => self.current = Some(at),
                None => {
                    // Where it was: after the nearest one before it that's still
                    // there, so that one put in its place comes next (or before
                    // the first after it, if they've changed about).
                    let after = old.iter().take(i).rev().find_map(|s| find(s.uid)).map_or(0, |at| at + 1);
                    let before = old.iter().skip(i).find_map(|s| find(s.uid)).unwrap_or(new.len());
                    self.current = Some(after.min(before));
                    self.removed = running;
                }
            }
        }
        for (i, d) in std::mem::take(&mut self.done) {
            if let Some(s) = old.get(i) {
                self.done_removed.push((s.clone(), d));
            }
        }
        for (s, d) in std::mem::take(&mut self.done_removed) {
            match find(s.uid) {
                Some(at) => self.done.push((at, d)),
                None => self.done_removed.push((s, d)),
            }
        }
    }

    pub fn running(&self) -> bool {
        self.current.is_some()
    }

    /// Whether `new` is another show's list: none of these segments is in it.
    pub fn is_another(&self, old: &[Segment], new: &[Segment]) -> bool {
        !self.removed.iter().chain(old).any(|s| new.iter().any(|n| n.uid == s.uid))
    }

    pub fn status(&self, segments: &[Segment]) -> RundownStatus {
        let now = Instant::now();
        let mut st = RundownStatus { count: segments.len(), ..Default::default() };
        // Over or under: each finished segment's real length against its
        // plan (open-ended ones count as planned), and this one once it's
        // over. A segment gone back to counts once, with all its visits
        // added up (numbers audit #10).
        let mut ran: Vec<(usize, f64)> = Vec::new();
        for (i, d) in &self.done {
            match ran.iter_mut().find(|(j, _)| j == i) {
                Some((_, t)) => *t += d.as_secs_f64(),
                None => ran.push((*i, d.as_secs_f64())),
            }
        }
        // (Those taken out of the list since took as long as they took. One
        // running that was taken out isn't at its place in the list.)
        let mut gone: Vec<(&Segment, f64)> = Vec::new();
        for (s, d) in &self.done_removed {
            match gone.iter_mut().find(|(o, _)| o.uid == s.uid) {
                Some((_, t)) => *t += d.as_secs_f64(),
                None => gone.push((s, d.as_secs_f64())),
            }
        }
        let current = self.current.filter(|_| self.removed.is_none());
        let running = self.removed.as_ref().map(|s| s.uid);
        let mut drift: f64 = gone.iter().filter(|(s, _)| s.seconds > 0 && Some(s.uid) != running).map(|(s, t)| t - s.seconds as f64).sum();
        for (i, t) in &ran {
            let planned = segments.get(*i).map(|s| s.seconds).unwrap_or(0);
            if planned > 0 && Some(*i) != current {
                drift += t - planned as f64;
            }
        }
        if let (Some(i), Some(s)) = (self.current, self.started) {
            let seg = self.removed.as_ref().or(segments.get(i));
            st.index = Some(i);
            st.removed = self.removed.is_some();
            st.name = seg.map(|s| s.name.clone()).unwrap_or_default();
            st.notes = seg.map(|s| s.notes.clone()).unwrap_or_default();
            st.next = segments.get(if st.removed { i } else { i + 1 }).map(|s| s.name.clone());
            st.elapsed = (now - s).as_secs_f64();
            st.planned = seg.map(|s| s.seconds as f64).unwrap_or(0.0);
            let before = match running {
                Some(uid) => gone.iter().find(|(s, _)| s.uid == uid).map_or(0.0, |(_, t)| *t),
                None => ran.iter().find(|(j, _)| *j == i).map_or(0.0, |(_, t)| *t),
            };
            if st.planned > 0.0 && before + st.elapsed > st.planned {
                drift += before + st.elapsed - st.planned;
            }
        } else {
            st.next = segments.first().map(|s| s.name.clone());
        }
        st.drift = drift;
        st.show = self.show_started.filter(|_| self.current.is_some()).map(|s| (now - s).as_secs_f64()).unwrap_or(0.0);
        st
    }
}

/// Planned length of the whole show, in seconds.
pub fn planned_total(segments: &[Segment]) -> u64 {
    segments.iter().map(|s| s.seconds as u64).sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::Target;

    fn segs() -> Vec<Segment> {
        ["Intro", "Interview", "Outro"].iter().zip([60, 600, 0]).map(|(n, s)| Segment { name: n.to_string(), seconds: s, ..Default::default() }).collect()
    }

    #[test]
    fn steps_through_the_show() {
        let s = segs();
        let mut r = Rundown::default();
        assert_eq!(RundownCmd::parse("next"), RundownCmd::Next);
        assert_eq!(RundownCmd::parse("2"), RundownCmd::Go(Target::Index(1)));
        assert_eq!(RundownCmd::parse("Outro"), RundownCmd::Go(Target::Name("Outro".into())));
        assert_eq!(r.target(&RundownCmd::Previous, &s), None);
        assert_eq!(r.target(&RundownCmd::Stop, &s), None, "not running");
        assert_eq!(r.target(&RundownCmd::Next, &s), Some(Some(0)), "next starts the show");
        assert_eq!(r.status(&s).next.as_deref(), Some("Intro"));
        r.go(Some(0));
        let st = r.status(&s);
        assert_eq!((st.index, st.name.as_str(), st.next.as_deref(), st.planned), (Some(0), "Intro", Some("Interview"), 60.0));
        assert_eq!(r.target(&RundownCmd::Next, &s), Some(Some(1)));
        assert_eq!(r.target(&RundownCmd::Go(Target::Name("outro".into())), &s), Some(Some(2)));
        assert_eq!(r.target(&RundownCmd::Go(Target::Index(7)), &s), None);
        // Segments removed while it runs: back still lands on one that's there.
        let mut late = Rundown::default();
        late.go(Some(2));
        assert_eq!(late.target(&RundownCmd::Previous, &s[..1]), Some(Some(0)));
        assert_eq!(late.target(&RundownCmd::Next, &s[..1]), None);
        // The intro ran 15 s over.
        r.started = Some(Instant::now() - Duration::from_secs(75));
        r.show_started = r.started;
        assert!((r.status(&s).drift - 15.0).abs() < 0.5);
        r.go(Some(1));
        let st = r.status(&s);
        assert!((st.drift - 15.0).abs() < 0.5, "carried over: {}", st.drift);
        assert!(st.show >= 75.0 && st.elapsed < 1.0);
        r.go(Some(2));
        assert_eq!(r.target(&RundownCmd::Next, &s), None, "the end");
        assert_eq!(r.target(&RundownCmd::Stop, &s), Some(None));
        r.go(None);
        assert_eq!(r.status(&s).index, None);
        assert_eq!(r.status(&s).show, 0.0);
        assert_eq!(planned_total(&s), 660);
        assert_eq!(Rundown::default().target(&RundownCmd::Next, &[]), None);
    }

    /// "Now" stays on the segment that's running however the list is edited
    /// (settings audit I7): one before it removed, it moved, others added,
    /// even with two of the same name.
    #[test]
    fn now_stays_on_its_segment_as_the_list_is_edited() {
        let mut s = segs();
        s.push(Segment { name: "Outro".into(), seconds: 0, ..Default::default() });
        s.iter_mut().enumerate().for_each(|(i, s)| s.uid = i as u64 + 1);
        let mut r = Rundown::default();
        r.go(Some(0));
        r.started = Some(Instant::now() - Duration::from_secs(75));
        r.go(Some(1));
        r.go(Some(2));
        // The first Outro runs. The finished Intro (15 s over) is removed…
        let mut new = s.clone();
        new.remove(0);
        r.follow(&s, &new);
        let st = r.status(&new);
        assert_eq!((st.index, st.next.as_deref(), st.count, st.removed), (Some(1), Some("Outro"), 3, false));
        assert!((st.drift - (15.0 - 600.0)).abs() < 0.5, "what it ran over still counts: {}", st.drift);
        // …a new one goes in above, and the two Outros swap.
        let old = new.clone();
        new.insert(0, Segment { uid: 9, ..Default::default() });
        new.swap(2, 3);
        r.follow(&old, &new);
        assert_eq!((r.current, r.target(&RundownCmd::Next, &new)), (Some(3), None));
        assert_eq!(r.done.iter().map(|d| d.0).collect::<Vec<_>>(), [1], "the Interview's place among those finished");
        // Undo: everything where it was.
        r.follow(&new, &s);
        assert_eq!(r.current, Some(2));
        assert_eq!(r.done.iter().map(|d| d.0).collect::<std::collections::BTreeSet<_>>(), [0, 1].into());
        assert!(!r.is_another(&s, &new) && r.is_another(&s, &[Segment { uid: 77, ..Default::default() }]));
    }

    /// The segment that's running is removed: the show is still in it (its
    /// name, its time), and Next goes to the one that came after it.
    #[test]
    fn removing_the_running_segment_leaves_it_running() {
        let mut s = segs();
        s.iter_mut().enumerate().for_each(|(i, s)| s.uid = i as u64 + 1);
        let mut r = Rundown::default();
        r.go(Some(0));
        r.go(Some(1));
        r.started = Some(Instant::now() - Duration::from_secs(620));
        let mut new = s.clone();
        new.remove(1);
        r.follow(&s, &new);
        let st = r.status(&new);
        assert_eq!((st.removed, st.name.as_str(), st.planned, st.next.as_deref()), (true, "Interview", 600.0, Some("Outro")));
        assert!((st.drift - (20.0 - 60.0)).abs() < 0.5 && st.elapsed > 619.0, "drift {}", st.drift);
        assert_eq!(r.target(&RundownCmd::Next, &new), Some(Some(1)));
        assert_eq!(r.target(&RundownCmd::Previous, &new), Some(Some(0)));
        // Put back, it's in the list again, at its time.
        r.follow(&new, &s);
        let st = r.status(&s);
        assert_eq!((st.index, st.removed, st.next.as_deref()), (Some(1), false, Some("Outro")));
        assert!(st.elapsed > 619.0);
        // Gone for good, then on: what it took still counts.
        r.follow(&s, &new);
        r.go(Some(1));
        let st = r.status(&new);
        assert_eq!((st.index, st.name.as_str(), st.removed), (Some(1), "Outro", false));
        assert!((st.drift - (20.0 - 60.0)).abs() < 0.5, "drift {}", st.drift);
        // The last one removed while it runs: nowhere further to go.
        r.follow(&new, &new[..1]);
        assert_eq!((r.status(&new[..1]).name.as_str(), r.target(&RundownCmd::Next, &new[..1])), ("Outro", None));
        assert_eq!(r.target(&RundownCmd::Stop, &new[..1]), Some(None));
        // Another added at the end takes its place: it's next (review keys 4).
        let mut more = new[..1].to_vec();
        more.push(Segment { name: "Goodbye".into(), uid: 9, ..Default::default() });
        r.follow(&new[..1], &more);
        assert_eq!((r.status(&more).next.as_deref(), r.target(&RundownCmd::Next, &more)), (Some("Goodbye"), Some(Some(1))));
    }

    /// One put in where the running one was taken out comes next, wherever in
    /// the show that is; and if the others have changed about, Next goes to
    /// the one that came after it.
    #[test]
    fn one_put_in_the_running_ones_place_comes_next() {
        let named = |l: &[(&str, u64)]| l.iter().map(|(n, uid)| Segment { name: n.to_string(), uid: *uid, ..Default::default() }).collect::<Vec<_>>();
        let whole = named(&[("Intro", 1), ("Interview", 2), ("Outro", 3)]);
        for (running, without, with) in [
            (0, named(&[("Interview", 2), ("Outro", 3)]), named(&[("New", 9), ("Interview", 2), ("Outro", 3)])),
            (1, named(&[("Intro", 1), ("Outro", 3)]), named(&[("Intro", 1), ("New", 9), ("Outro", 3)])),
            (2, named(&[("Intro", 1), ("Interview", 2)]), named(&[("Intro", 1), ("Interview", 2), ("New", 9)])),
        ] {
            let mut r = Rundown::default();
            r.go(Some(running));
            r.follow(&whole, &without);
            r.follow(&without, &with);
            assert_eq!(r.status(&with).next.as_deref(), Some("New"), "{running}");
        }
        let mut r = Rundown::default();
        r.go(Some(1));
        r.follow(&whole, &named(&[("Outro", 3), ("Intro", 1)]));
        assert_eq!(r.target(&RundownCmd::Next, &whole[..2]), Some(Some(0)), "the Outro, now first");
        // The only one, taken out and another put in.
        let mut r = Rundown::default();
        r.go(Some(0));
        r.follow(&whole[..1], &[]);
        r.follow(&[], &whole[1..2]);
        assert_eq!(r.target(&RundownCmd::Next, &whole[1..2]), Some(Some(0)));
    }

    /// Going back to a segment and on again counts it once (numbers audit #10).
    #[test]
    fn going_back_doesnt_count_a_segment_twice() {
        let s = segs();
        let mut r = Rundown::default();
        let ago = |secs| Instant::now() - Duration::from_secs(secs);
        // Intro (60 s) ran 40 s, Interview 10 s, back to the Intro for 10 s, on again.
        r.current = Some(1);
        r.started = Some(ago(0));
        r.show_started = Some(ago(60));
        r.done = vec![(0, Duration::from_secs(40)), (1, Duration::from_secs(10)), (0, Duration::from_secs(10))];
        let st = r.status(&s);
        // Intro: 50 of 60 s (10 under); the Interview is running again, not over.
        assert!((st.drift + 10.0).abs() < 0.5, "drift {}", st.drift);
        // Back on the Intro: its earlier 50 s count with this visit, once.
        r.current = Some(0);
        r.done = vec![(0, Duration::from_secs(40)), (1, Duration::from_secs(10)), (0, Duration::from_secs(10)), (1, Duration::from_secs(5))];
        r.started = Some(ago(20));
        let st = r.status(&s);
        // Intro 50 + 20 = 70 of 60: 10 over; the Interview (open on 600) not counted under twice: 15 − 600.
        assert!((st.drift - (10.0 + 15.0 - 600.0)).abs() < 0.5, "drift {}", st.drift);
        assert!(st.elapsed >= 19.0 && st.elapsed < 22.0, "this visit's own time");
    }
}
