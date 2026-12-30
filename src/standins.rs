//! The two test pictures that stand in for cameras when Cutaway starts for
//! the first time with none plugged in, and the first camera taking their place.

use crate::config::{Config, SourceConfig};
use crate::scene::{self, Preset, Scene};

/// The stand-ins a first show starts with.
pub fn made(fps: u32) -> Vec<SourceConfig> {
    (1..=2).map(|i| SourceConfig { name: format!("Test {i}"), device: "test".into(), fps, ..Default::default() }).collect()
}

/// Both stand-ins, by place, while they're as they were made and nothing is
/// cut from them. (Given a name or a person, a test picture is one that's
/// wanted.)
fn stand_ins(cfg: &Config) -> Option<Vec<usize>> {
    made(0)
        .iter()
        .map(|t| {
            let i = cfg.sources.iter().position(|s| SourceConfig { fps: 0, uid: 0, ..s.clone() } == *t)?;
            let cut = cfg.sources.iter().any(|s| s.cut_from().is_some_and(|f| f.trim().eq_ignore_ascii_case(&t.name)));
            (!cut).then_some(i)
        })
        .collect()
}

/// A camera of any kind: not a test picture, a screen, a player, a close-up
/// or a guest.
fn is_camera(s: &SourceConfig) -> bool {
    let d = s.device.trim().to_lowercase();
    !(d == "test" || d.starts_with("test:") || d == "media" || crate::platform::capture::is_screen(&d) || d.starts_with("guest") || s.cut_from().is_some())
}

fn cameras(cfg: &Config) -> Vec<usize> {
    cfg.sources.iter().enumerate().filter(|(_, s)| is_camera(s)).map(|(i, _)| i).collect()
}

/// The stand-ins are there, and no camera yet.
pub fn waiting(cfg: &Config) -> bool {
    stand_ins(cfg).is_some() && cameras(cfg).is_empty()
}

/// The first camera, while the stand-ins are still there.
pub fn first_camera(cfg: &Config) -> Option<String> {
    stand_ins(cfg)?;
    cameras(cfg).first().map(|&i| cfg.sources[i].name.clone())
}

/// The settings with the cameras in the stand-ins' places, in the list and
/// in the scenes. A scene that only had a stand-in no camera replaces goes,
/// and so does an untouched layout there aren't enough cameras for (＋ New
/// scene has it again once there are).
pub fn replace(cfg: &Config) -> Config {
    let Some(tests) = stand_ins(cfg) else { return cfg.clone() };
    let cams = cameras(cfg);
    let camera_for = |i: usize| tests.iter().position(|t| *t == i).map(|k| cams.get(k).copied());
    // The sources in their new order, by where they were.
    let moved: Vec<usize> = cams.iter().take(tests.len()).copied().collect();
    let order: Vec<usize> = (0..cfg.sources.len()).filter_map(|i| camera_for(i).unwrap_or(Some(i).filter(|i| !moved.contains(i)))).collect();
    let new_of = |i: usize| order.iter().position(|o| *o == camera_for(i).flatten().unwrap_or(i));
    let mut out = cfg.clone();
    out.sources = order.iter().map(|&i| cfg.sources[i].clone()).collect();

    // The scenes there'd be without the camera, to know the untouched ones by.
    let before: Vec<usize> = (0..cfg.sources.len()).filter(|i| !cams.contains(i)).collect();
    let mut were = scene::defaults(&before.iter().map(|&i| cfg.sources[i].clone()).collect::<Vec<_>>());
    were.iter_mut().for_each(|s| s.remap_sources(&|i| before.get(i).copied()));
    let now = scene::defaults(&out.sources);
    let plain = |s: &Scene| s.audio_on.is_empty() && s.audio_off.is_empty() && s.cues.is_empty();
    let shows_only = |s: &Scene, i: usize| s.layers.len() == 1 && s.layers[0].source == i;

    let mut scenes = cfg.effective_scenes();
    let names = |s: &[Scene]| s.iter().map(|s| s.name.clone()).collect::<Vec<_>>();
    let mut was = names(&scenes);
    let mut follow = |out: &mut Config, scenes: &[Scene]| {
        let is = names(scenes);
        crate::control::follow_scenes(out, &was, &is);
        was = is;
    };
    // The scene a camera got as it was added, where it gets its stand-in's.
    for (&t, &c) in tests.iter().zip(&cams) {
        if scenes.iter().any(|s| shows_only(s, t)) {
            scenes.retain(|s| !(s.preset == Some(Preset::Full) && plain(s) && shows_only(s, c)));
        }
    }
    follow(&mut out, &scenes);
    // A stand-in's own scene takes the camera's name.
    for (&t, &c) in tests.iter().zip(&cams) {
        let name = cfg.sources[c].name.clone();
        if !scenes.iter().any(|s| s.name.eq_ignore_ascii_case(&name)) {
            if let Some(s) = scenes.iter_mut().find(|s| s.name == cfg.sources[t].name && shows_only(s, t)) {
                s.name = name;
            }
        }
    }
    follow(&mut out, &scenes);
    scenes = scenes
        .into_iter()
        .filter_map(|mut s| {
            let layout = s.preset.filter(|p| *p != Preset::Full && plain(&s) && were.iter().any(|w| w.preset == Some(*p) && w.layers == s.layers));
            if let Some(p) = layout {
                s.layers = now.iter().find(|n| n.preset == Some(p))?.layers.clone();
                return Some(s);
            }
            let blank = s.layers.is_empty();
            // (A source is in a scene once.)
            let there: Vec<usize> = s.layers.iter().map(|l| l.source).collect();
            s.layers.retain(|l| camera_for(l.source).flatten().is_none_or(|c| !there.contains(&c)));
            s.remap_sources(&new_of);
            (blank || !s.layers.is_empty()).then_some(s)
        })
        .collect();
    if scenes.is_empty() {
        scenes = now;
    }
    follow(&mut out, &scenes);
    out.scenes = scenes;
    // Commands that name a stand-in go on with its camera.
    let mut renamed = cfg.clone();
    renamed.sources = tests.iter().zip(&cams).map(|(&t, &c)| SourceConfig { uid: cfg.sources[c].uid, ..cfg.sources[t].clone() }).collect();
    crate::control::follow_sources(&mut out, &renamed);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first_run() -> Config {
        let mut c = Config { sources: made(25), ..Default::default() };
        c.assign_uids();
        c.scenes = c.effective_scenes();
        c
    }

    /// As the Sources page adds one: last, with a scene of its own.
    fn add(c: &mut Config, name: &str) {
        c.sources.push(SourceConfig { name: name.into(), device: name.into(), ..Default::default() });
        c.assign_uids();
        let last = c.sources.len() - 1;
        c.scenes = scene::reconcile(&c.sources, &c.scenes, &[], &|i| i == last);
    }

    fn names(c: &Config) -> (Vec<&str>, Vec<&str>) {
        (c.sources.iter().map(|s| s.name.as_str()).collect(), c.scenes.iter().map(|s| s.name.as_str()).collect())
    }

    #[test]
    fn asked_when_the_first_camera_joins_the_stand_ins() {
        let mut c = first_run();
        assert!(waiting(&c) && first_camera(&c).is_none());
        // A screen or a player isn't a camera.
        c.sources.push(SourceConfig { name: "Laptop".into(), device: "screen".into(), ..Default::default() });
        c.sources.push(SourceConfig { name: "Clips".into(), device: "media".into(), ..Default::default() });
        assert!(waiting(&c));
        add(&mut c, "CamStream 4K");
        assert!(!waiting(&c));
        assert_eq!(first_camera(&c).as_deref(), Some("CamStream 4K"));
        // One that's been named for someone, or has a close-up, is wanted.
        let mut named = c.clone();
        named.sources[1].person = "Maya".into();
        assert_eq!(first_camera(&named), None);
        let mut cut = c.clone();
        cut.sources.push(SourceConfig { name: "Close".into(), device: "vptz:Test 1".into(), ..Default::default() });
        assert_eq!(first_camera(&cut), None);
    }

    /// One camera: it takes the first one's place, number and scene, and the
    /// layouts for two go.
    #[test]
    fn the_first_camera_takes_the_stand_ins_places() {
        let mut c = first_run();
        c.rundown.segments = vec![crate::config::Segment { name: "Intro".into(), scene: "Test 1".into(), cues: vec!["source:Test 1".into()], ..Default::default() }];
        add(&mut c, "CamStream 4K");
        let out = replace(&c);
        assert_eq!(names(&out), (vec!["CamStream 4K"], vec!["CamStream 4K"]));
        assert_eq!(out.scenes[0].sources(), [0]);
        assert_eq!(out.sources[0].uid, c.sources[2].uid, "the same camera, still running");
        assert_eq!((out.rundown.segments[0].scene.as_str(), out.rundown.segments[0].cues[0].as_str()), ("CamStream 4K", "source:CamStream 4K"));
        out.validate().unwrap();
    }

    #[test]
    fn two_cameras_get_every_layout_the_stand_ins_had() {
        let mut c = first_run();
        let had = c.scenes.len();
        add(&mut c, "CamStream 4K");
        add(&mut c, "CamStream 4K 2");
        let out = replace(&c);
        assert_eq!(names(&out).0, ["CamStream 4K", "CamStream 4K 2"]);
        assert_eq!(out.scenes.len(), had);
        assert_eq!(out.scenes, scene::defaults(&out.sources), "as if they'd been there from the start");
    }

    /// Scenes that were changed keep their frames and what else they do; the
    /// other sources stay.
    #[test]
    fn changed_scenes_follow_the_camera() {
        let mut c = first_run();
        c.sources.push(SourceConfig { name: "Laptop".into(), device: "screen".into(), ..Default::default() });
        c.assign_uids();
        let both = c.scenes.iter().position(|s| s.layers.len() == 2).unwrap();
        c.scenes[both].layers[0].x = 0.123;
        c.scenes[both].layers[1].source = 2;
        let first = c.scenes[both].layers[0].source;
        c.scenes[both].cues = vec!["pad:Whoosh".into()];
        let kept = c.scenes[both].name.clone();
        add(&mut c, "Lumix");
        c.scenes.push(Scene { name: "Blank".into(), ..Default::default() });
        let out = replace(&c);
        assert_eq!(names(&out).0, ["Lumix", "Laptop"]);
        let s = out.scenes.iter().find(|s| s.name == kept).unwrap();
        assert_eq!((s.cues.len(), s.layers.iter().any(|l| l.x == 0.123), s.sources().contains(&1)), (1, first == 0, true));
        assert!(out.scenes.iter().any(|s| s.name == "Blank"));
        assert!(out.scenes.iter().all(|s| s.sources().iter().all(|i| *i < 2)));
        assert!(!names(&out).1.contains(&"Test 1") && !names(&out).1.contains(&"Test 2"));
    }
}
