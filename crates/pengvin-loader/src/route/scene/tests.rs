use std::cell::{Cell, RefCell};

use super::super::tour::{Height, Ped};
use super::*;

thread_local! {
    static NOW_MS: Cell<u128> = const { Cell::new(0) };
}

fn now() -> u128 {
    NOW_MS.with(Cell::get)
}

fn never_over() -> bool {
    false
}

/// A world where a teleport lands where it was asked and every place is loaded.
#[derive(Default)]
struct Fake {
    at: Cell<[f32; 3]>,
    did: RefCell<Vec<String>>,
}

impl World for Fake {
    fn player(&self) -> Ped {
        [1, 0]
    }
    fn coords(&self, _ped: Ped) -> [f32; 3] {
        self.at.get()
    }
    fn freeze(&self, _ped: Ped, _on: bool) {}
    fn request_collision(&self, _at: [f32; 3]) {}
    fn max_wanted_level(&self, _level: i32) {}
    fn invincible(&self, _ped: Ped, _on: bool) {}
    fn start_teleport(&self, at: [f32; 3], _radians: f32) {
        self.at.set(at);
        self.did.borrow_mut().push(format!("go {} {}", at[0], at[1]));
    }
    fn set_clock(&self, h: u32, m: u32) {
        self.did.borrow_mut().push(format!("clock {h}:{m}"));
    }
    fn set_weather(&self, name: u32) {
        self.did.borrow_mut().push(format!("weather {name:#x}"));
    }
}

/// Ticks at 100 ms a frame until the scene ends, the presenter taking each shot `take` frames after it is
/// asked with what `shoot` gives. Gives the end, the steps the world saw and the shots asked, in order.
type Shoot = fn(&Path) -> Result<PathBuf, String>;

fn run(text: &str, take: u32, shoot: Shoot) -> (End, Vec<String>, Vec<PathBuf>) {
    NOW_MS.with(|c| c.set(0));
    let asks: &'static Shots = Box::leak(Box::new(Shots::new()));
    let world = Fake::default();
    let mut scene = Scene::new(parse(text).unwrap(), Path::new("/shots"), asks, now, never_over);
    let mut shots = Vec::new();
    let mut pending: Option<(PathBuf, u32)> = None;
    for frame in 0..10_000 {
        NOW_MS.with(|c| c.set(c.get() + 100));
        if let Some(end) = scene.tick(frame, true, &world) {
            return (end, world.did.take(), shots);
        }
        if let Some(path) = asks.wanted() {
            world.did.borrow_mut().push(format!("shot {}", path.display()));
            shots.push(path.clone());
            pending = Some((path, 0));
        }
        if let Some((path, waited)) = &mut pending {
            *waited += 1;
            if *waited >= take {
                asks.taken(shoot(path));
                pending = None;
            }
        }
    }
    panic!("the scene never ended");
}

#[test]
fn a_scene_runs_its_steps_in_order_and_ends_after_its_last_shot_is_written() {
    let text = "go dock 10 20 3 90\nclock 21:30\nweather am_rain\nwait 2\nshot dock-night\ngo pier 40 50 air\nshot pier";
    let (end, did, shots) = run(text, 3, |path| Ok(path.to_path_buf()));
    assert_eq!(end, End::Done);
    let rain = super::super::downtown::joaat(b"am_rain");
    assert_eq!(
        did,
        [
            "go 10 20".to_owned(),
            "clock 21:30".into(),
            format!("weather {rain:#x}"),
            "shot /shots/dock-night.png".into(),
            "go 40 50".into(),
            "shot /shots/pier.png".into(),
        ]
    );
    assert_eq!(shots, [PathBuf::from("/shots/dock-night.png"), PathBuf::from("/shots/pier.png")]);
}

#[test]
fn a_step_after_a_shot_waits_for_the_file() {
    NOW_MS.with(|c| c.set(0));
    let asks: &'static Shots = Box::leak(Box::new(Shots::new()));
    let world = Fake::default();
    let mut scene = Scene::new(parse("shot a\nclock 6:00").unwrap(), Path::new("/s"), asks, now, never_over);
    let mut frame = 0;
    let path = loop {
        frame += 1;
        assert!(frame < 1_000, "no shot asked");
        assert_eq!(scene.tick(frame, true, &world), None);
        if let Some(path) = asks.wanted() {
            break path;
        }
    };
    assert_eq!(asks.wanted(), None, "a shot is handed to the presenter once");
    for _ in 0..50 {
        frame += 1;
        assert_eq!(scene.tick(frame, true, &world), None);
    }
    assert!(world.did.borrow().is_empty(), "a step ran before the shot was written: {:?}", world.did.borrow());
    asks.taken(Ok(path));
    assert_eq!(scene.tick(frame + 1, true, &world), Some(End::Done));
    assert_eq!(*world.did.borrow(), ["clock 6:0"]);
}

#[test]
fn a_shot_that_fails_or_never_comes_loses_the_run() {
    let cases: [(&str, u32, Shoot); 2] = [
        ("failed", 2, |_| Err("disk full".into())),
        ("never written", u32::MAX, |path| Ok(path.to_path_buf())),
    ];
    for (name, take, shoot) in cases {
        let (end, did, _) = run("shot a\nclock 6:00", take, shoot);
        assert!(matches!(end, End::Lost(_)), "case {name}: {end:?}");
        assert!(!did.iter().any(|d| d.starts_with("clock")), "case {name}: ran on after the shot: {did:?}");
    }
}

#[test]
fn the_scene_waits_for_the_world_and_holds_while_the_ped_is_gone() {
    NOW_MS.with(|c| c.set(0));
    let asks: &'static Shots = Box::leak(Box::new(Shots::new()));
    let world = Fake::default();
    let mut scene = Scene::new(parse("clock 7:00").unwrap(), Path::new("/s"), asks, now, never_over);
    let up = READY_TICKS + AFTER_TICKS;
    for frame in 0..up - 2 {
        assert_eq!(scene.tick(frame, true, &world), None);
    }
    // The ped going away restarts its readiness, not the scene.
    assert_eq!(scene.tick(0, false, &world), None);
    for frame in 0..READY_TICKS - 1 {
        assert_eq!(scene.tick(frame, true, &world), None);
    }
    assert!(world.did.borrow().is_empty());
    assert_eq!(scene.tick(0, true, &world), Some(End::Done));
    assert_eq!(*world.did.borrow(), ["clock 7:0"]);
}

#[test]
fn parse_reads_each_step_and_names_the_line_it_refuses() {
    let steps = parse("# a comment\n\ngo dock 1 2 air:50 -  # trailing\nclock 9\nwait 0.25\nweather AM_Fog\nshot dock.1").unwrap();
    assert_eq!(
        steps,
        [
            Step::Go(Stop { name: "dock".into(), x: 1.0, y: 2.0, z: Height::Air(Some(50.0)), heading: None, dwell: Some(0) }),
            Step::Clock(9, 0),
            Step::Wait(250),
            Step::Weather("am_fog".into()),
            Step::Shot("dock.1".into()),
        ]
    );
    let refused = [
        ("go 1 2 3", 1),
        ("go a 1 2 north", 1),
        ("clock 6:00\nclock 24:00", 2),
        ("clock 6:60", 1),
        ("wait -1", 1),
        ("wait soon", 1),
        ("weather am-rain", 1),
        ("shot ../escape", 1),
        ("shot a/b", 1),
        ("shot", 1),
        ("shot a\nshot a", 2),
        ("jump 3", 1),
    ];
    for (text, line) in refused {
        let why = parse(text).expect_err(text);
        assert!(why.starts_with(&format!("line {line}:")), "{text:?}: {why}");
    }
    assert!(parse("# only a comment\n").is_err());
}

#[test]
fn each_built_in_scene_parses_and_takes_a_shot() {
    use super::super::{BuiltIn, Scenes};
    for &(name, _, text) in Scenes::ALL {
        let steps = parse(text).unwrap_or_else(|why| panic!("built-in:{name}: {why}"));
        assert!(steps.iter().any(|s| matches!(s, Step::Shot(_))), "built-in:{name} takes no shot");
    }
}
