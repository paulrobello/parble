//! Headless traces of the run camera on whole tracks: the director fed the sim's own marbles at
//! 60 fps, and how its view moves measured as a viewer feels it. `cargo test -p parble-app
//! camera_report -- --ignored --nocapture` prints the figures for the all-pieces track and eight
//! generated ones.

use bevy::prelude::*;
use parble_core::Track;
use parble_procgen::GenParams;
use parble_render::director::{
    Director, Frame, MarbleIn, Pose, Rule, in_frame, line_of_sight, wrap_angle,
};
use parble_sim::{procgen_job::GenJob, track_run::TrackRun};

use crate::agent::Scenario;
use crate::zones::{obstacles_for, scenario_track, zones_for};

const DT: f32 = 1.0 / 60.0;
const ASPECT: f32 = 16.0 / 9.0;

/// How the camera moved over one run.
#[derive(Debug)]
struct Motion {
    /// Bearing turned through, whichever way (degrees per minute), and the fastest turn (rad/s).
    turned: f32,
    peak_yaw: f32,
    /// Times a minute the view turns one way and then back.
    reversals: f32,
    /// The camera's distance from the marble: its 5th, 50th and 95th percentile (metres).
    dist: [f32; 3],
    /// Share of the frames outside hidden paths with the marble in frame, and past solid track.
    in_frame: f32,
    clear: f32,
    blends: u32,
}

/// The director over `ticks` sim ticks of `run` on `track`.
fn trace(track: &Track, mut run: TrackRun, ticks: u32) -> Motion {
    let zones = zones_for(track);
    let o = obstacles_for(track);
    let mut d = Director::default();
    let mut seen: Vec<(Pose, MarbleIn)> = Vec::new();
    for _ in 0..ticks / 4 {
        run.tick(4);
        let marbles: Vec<MarbleIn> = run
            .marbles()
            .iter()
            .map(|s| MarbleIn {
                p: Vec3::from_array(s.position),
                v: Vec3::from_array(s.linvel),
            })
            .collect();
        let f = Frame {
            marbles: &marbles,
            dt: DT,
            aspect: ASPECT,
            run: 0,
            hidden: &o.hidden,
            solids: &o.solids,
        };
        if let Some(pose) = d.update(&f, Some((0, Rule::FOLLOW)), &zones)
            && let Some(i) = d.diag.followed
        {
            seen.push((pose, marbles[i]));
        }
    }
    let minutes = seen.len() as f32 * DT / 60.0;
    let yaw = |p: &Pose| (-p.forward.x).atan2(-p.forward.z);
    let turns: Vec<f32> = seen
        .windows(2)
        .map(|w| wrap_angle(yaw(&w[1].0) - yaw(&w[0].0)))
        .collect();
    let mut side = 0.0;
    let mut reversals = 0;
    for t in turns.iter().filter(|t| t.abs() > 0.2 * DT) {
        reversals += u32::from(side * t < 0.0);
        side = t.signum();
    }
    let mut dist: Vec<f32> = seen.iter().map(|(p, m)| p.eye.distance(m.p)).collect();
    dist.sort_by(f32::total_cmp);
    let shown: Vec<_> = seen
        .iter()
        .filter(|(_, m)| !o.hidden.iter().any(|h| h.contains(m.p)))
        .collect();
    let share = |f: &dyn Fn(&Pose, Vec3) -> bool| {
        shown.iter().filter(|(p, m)| f(p, m.p)).count() as f32 / shown.len() as f32
    };
    Motion {
        turned: turns.iter().map(|t| t.abs()).sum::<f32>().to_degrees() / minutes,
        peak_yaw: turns.iter().fold(0f32, |a, t| a.max(t.abs())) / DT,
        reversals: reversals as f32 / minutes,
        dist: [0.05, 0.5, 0.95].map(|q| dist[((dist.len() - 1) as f32 * q) as usize]),
        in_frame: share(&|p, m| in_frame(p, ASPECT, m, 1.0)),
        clear: share(&|p, m| line_of_sight(p.eye, m, &o.solids)),
        blends: d.diag.blends,
    }
}

fn allpieces() -> Motion {
    trace(
        &scenario_track(Scenario::AllPieces).unwrap(),
        parble_sim::allpieces::run().unwrap(),
        parble_sim::allpieces::RUN_TICKS,
    )
}

fn generated(seed: u64) -> Motion {
    let mut job = GenJob::new(seed, GenParams::default()).unwrap();
    job.run_to_end();
    let track = job.accepted().expect("the seed gives a track");
    trace(track, TrackRun::new(track).unwrap(), 240 * 25)
}

/// The camera stays calm on a whole track. Before the steady follow rig (2026-12-30) it turned
/// 2,697° a minute on the all-pieces track and 1,109 to 2,153° on generated ones, reversed up to
/// 26 times a minute, and stood anywhere from 0.12 to 1.55 m from the marble.
#[test]
fn the_camera_stays_calm_on_whole_tracks() {
    let runs = std::thread::scope(|s| {
        let a = s.spawn(allpieces);
        let g = [1, 5].map(|seed| s.spawn(move || generated(seed)));
        let mut runs = vec![a.join().unwrap()];
        runs.extend(g.map(|g| g.join().unwrap()));
        runs
    });
    for m in runs {
        println!("{m:.2?}");
        assert!(m.turned < 500.0, "turned {}° a minute", m.turned);
        assert!(m.reversals < 8.0, "{} reversals a minute", m.reversals);
        assert!(m.peak_yaw < 1.5, "peak yaw {} rad/s", m.peak_yaw);
        assert!(m.dist[0] > 0.25 && m.dist[2] < 1.0, "distance {:?}", m.dist);
        assert!(m.in_frame > 0.85, "in frame {}", m.in_frame);
        assert!(m.clear > 0.45, "in sight {}", m.clear);
        assert!(m.blends <= 12, "{} shot changes", m.blends);
    }
}

#[test]
#[ignore = "report"]
fn camera_report() {
    std::thread::scope(|s| {
        s.spawn(|| println!("allpieces {:.2?}", allpieces()));
        for seed in 1..=8 {
            s.spawn(move || println!("seed {seed} {:.2?}", generated(seed)));
        }
    });
}
