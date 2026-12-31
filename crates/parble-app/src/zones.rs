//! Camera zones for the director: the loaded track's authored zones and its pieces' default camera
//! hints (`parble_core::camera_zone`), converted to the renderer's metre units, and the solid and
//! hidden parts of the track the camera looks past. Without a loaded track the scenario's own track
//! is used: `allpieces` carries one authored demo zone ([`allpieces_demo`]).
//!
//! Read-only on the track model: nothing here reaches the sim, so no hash changes.

use bevy::{ecs::system::SystemParam, prelude::*};
use parble_core::camera_zone::{self, CameraZone, FocusOn, ShotRule, ShotTarget, ZoneVolume};
use parble_core::contract::{CELL_UM, HALF_CELL_UM};
use parble_core::{PieceCatalog, PortFace, PortFlow, Track};
use parble_render::camera::{CameraObstacles, CameraZones};
use parble_render::director::{Focus, HiddenPath, Rule, Solid, Target, Volume, Zone, ZoneSource};

use crate::SimClock;
use crate::agent::Scenario;

fn m(um: i32) -> f32 {
    um as f32 * 1.0e-6
}

fn m3(um: [i32; 3]) -> [f32; 3] {
    um.map(m)
}

fn rad(mdeg: i32) -> f32 {
    (mdeg as f32 * 1.0e-3).to_radians()
}

fn focus(f: FocusOn) -> Focus {
    match f {
        FocusOn::Marble => Focus::Marble,
        FocusOn::Target => Focus::Target,
    }
}

/// A track-model rule in renderer units.
pub fn rule(r: &ShotRule) -> Rule {
    let fov = |f: Option<u32>| f.map(|f| rad(f as i32));
    match *r {
        ShotRule::Follow {
            back_um,
            up_um,
            ahead_um,
        } => Rule::Follow {
            back: m(back_um),
            up: m(up_um),
            ahead: m(ahead_um),
            azimuth: None,
        },
        ShotRule::Frame {
            target,
            focus: f,
            margin_permille,
            elevation_mdeg,
            azimuth_mdeg,
            fov_mdeg,
        } => Rule::Frame {
            target: match target {
                ShotTarget::Marble {} => Target::Marble,
                ShotTarget::Point { at_um } => Target::Point { at: m3(at_um) },
                ShotTarget::Axis { base_um, height_um } => {
                    let base = m3(base_um);
                    Target::Axis {
                        base,
                        top: [base[0], base[1] + m(height_um), base[2]],
                    }
                }
            },
            focus: focus(f),
            margin: margin_permille as f32 / 1000.0,
            elevation: rad(elevation_mdeg),
            azimuth: azimuth_mdeg.map(rad),
            fov: fov(fov_mdeg),
        },
        ShotRule::Orbit {
            center_um,
            radius_um,
            up_um,
            speed_mdeg_s,
            focus: f,
        } => Rule::Orbit {
            center: m3(center_um),
            radius: m(radius_um),
            up: m(up_um),
            speed: rad(speed_mdeg_s),
            focus: focus(f),
        },
        ShotRule::Fixed {
            eye_um,
            look_um,
            focus: f,
            fov_mdeg,
        } => Rule::Fixed {
            eye: m3(eye_um),
            look: m3(look_um),
            focus: focus(f),
            fov: fov(fov_mdeg),
        },
    }
}

/// A track-model zone in renderer units.
pub fn zone(z: &CameraZone, source: ZoneSource) -> Zone {
    Zone {
        name: z.name.clone(),
        volume: match z.volume {
            ZoneVolume::Box { min_um, max_um } => Volume::Box {
                min: m3(min_um),
                max: m3(max_um),
            },
            ZoneVolume::Cylinder {
                base_um,
                height_um,
                radius_um,
            } => Volume::Cylinder {
                base: m3(base_um),
                height: m(height_um),
                radius: m(radius_um),
            },
        },
        rule: rule(&z.shot),
        priority: z.priority,
        blend_in_s: z.blend_in_ms as f32 / 1000.0,
        blend_out_s: z.blend_out_ms as f32 / 1000.0,
        hold_s: z.hold_ms as f32 / 1000.0,
        source,
    }
}

/// The director's zones for `track`: its authored zones first, then its pieces' hints.
pub fn zones_for(track: &Track) -> Vec<Zone> {
    let hints = camera_zone::hint_zones(track, parble_kit::builtin());
    track
        .camera_zones
        .iter()
        .map(|z| zone(z, ZoneSource::Track))
        .chain(hints.iter().map(|z| zone(z, ZoneSource::Piece)))
        .collect()
}

/// Pieces that hide the marble on its way through: drop shafts, redirects (a drop that turns),
/// the tower socket and the one-way hole.
pub fn hides_marble(id: &str) -> bool {
    [
        "blk_drop_",
        "blk_redirect_",
        "blk_tower_",
        "mech_hole_oneway_",
    ]
    .iter()
    .any(|p| id.starts_with(p))
}

/// Inset of a solid's box from its cells (metres), so a view along a cell's face is clear.
const SOLID_INSET_M: f32 = 0.004;
/// A rail is 36 mm wide in its 60 mm cell.
const RAIL_INSET_M: f32 = 0.012;
/// A channel piece is solid this far above its channel floor (metres), under every marble's centre
/// but the mini's: a view along or down into the channel is clear, one from below is not.
const CHANNEL_SOLID_UM: i32 = 6_000;
/// A rail's shell reaches this far below its channel floor (contract §5.3).
const RAIL_SHELL_UM: i32 = 4_000;

/// The track's hidden paths and solids, for the camera.
///
/// A hidden path is a placement of a [`hides_marble`] piece: its cells' box, and its exit, the
/// world position of its `Out` port (the last port when none is `Out`) on the port's face, at the
/// port's channel floor for a side port. Solids are one box per cell, as tall as the piece really
/// is there: a pillar, a shaft or a tower fills its cell; an open channel fills it up to just over
/// its floor, so the marble in the channel's next cell never counts as hidden behind it; a rail is
/// only its thin shell, seen past from below as well as above.
pub fn obstacles_for(track: &Track) -> CameraObstacles {
    let catalog = parble_kit::builtin();
    let half = m(HALF_CELL_UM);
    let cell = m(CELL_UM);
    let mut hidden = Vec::new();
    let mut solids = Vec::new();
    for p in &track.placements {
        let Some(def) = catalog.get(&p.piece) else {
            continue;
        };
        let cells = p.world_cells(def);
        let def = def.transformed(p.orientation());
        let hides = hides_marble(p.piece.as_str());
        let rail = p.piece.family() == "rail";
        for c in &cells {
            // The lowest channel floor in the cell, else in the piece's cells beside it.
            let floor = |own: bool| {
                def.ports
                    .iter()
                    .filter(|q| {
                        let at = q.cell + p.anchor;
                        if own { at == *c } else { at.y == c.y }
                    })
                    .filter_map(|q| q.level.map(|l| l.floor_um()))
                    .min()
            };
            let (lo, hi) = match floor(true).or_else(|| floor(false)).filter(|_| !hides) {
                Some(f) if rail => (f - RAIL_SHELL_UM, f + CHANNEL_SOLID_UM),
                Some(f) => (0, f + CHANNEL_SOLID_UM),
                None => (0, CELL_UM - 4_000),
            };
            let (cx, cz, y) = (m(c.x * CELL_UM), m(c.z * CELL_UM), c.y * CELL_UM);
            let inset = half - if rail { RAIL_INSET_M } else { SOLID_INSET_M };
            solids.push(Solid {
                min: Vec3::new(cx - inset, m(y + lo), cz - inset),
                max: Vec3::new(cx + inset, m(y + hi), cz + inset),
            });
        }
        if !hides || cells.is_empty() {
            continue;
        }
        let Some(port) = def
            .ports
            .iter()
            .find(|q| q.flow == PortFlow::Out)
            .or(def.ports.last())
        else {
            continue;
        };
        let c = port.cell + p.anchor;
        let (cx, cz) = (m(c.x * CELL_UM), m(c.z * CELL_UM));
        let floor = m(c.y * CELL_UM);
        let n = port.face.normal();
        let exit = match port.face {
            PortFace::Bottom => Vec3::new(cx, floor, cz),
            PortFace::Top => Vec3::new(cx, floor + cell, cz),
            _ => Vec3::new(
                cx + n.x as f32 * half,
                floor + port.level.map_or(0.0, |l| m(l.floor_um())) + 0.008,
                cz + n.z as f32 * half,
            ),
        };
        let (lo, hi) = cells
            .iter()
            .fold((cells[0], cells[0]), |(lo, hi), c| (lo.min(*c), hi.max(*c)));
        hidden.push(HiddenPath {
            min: Vec3::new(
                m(lo.x * CELL_UM) - half,
                m(lo.y * CELL_UM),
                m(lo.z * CELL_UM) - half,
            ),
            max: Vec3::new(
                m(hi.x * CELL_UM) + half,
                m((hi.y + 1) * CELL_UM),
                m(hi.z * CELL_UM) + half,
            ),
            exit,
        });
    }
    CameraObstacles { hidden, solids }
}

/// The all-pieces track's vertical drop: the marble leaves the L2 run through `blk_drop_l2` at
/// cell (24, 3, −7) and falls into the tower socket below it. The zone is a cylinder round that
/// column; its shot pulls back and frames the column's axis, from the tower socket's floor to
/// half a cell above the drop, with the marble, focused on the axis. It holds 0.4 s after the
/// marble leaves the column and blends out over 1 s, so the pull-back reads before the camera
/// returns to the follow shot along the rail joint. It keeps the bearing the camera came with: a
/// set one swung the view 90° in under a second.
pub fn allpieces_demo() -> CameraZone {
    let (x, z) = (24 * CELL_UM, -7 * CELL_UM);
    let base_um = [x, 2 * CELL_UM, z];
    CameraZone {
        name: "tower drop".into(),
        volume: ZoneVolume::Cylinder {
            base_um,
            height_um: 2 * CELL_UM,
            radius_um: 90_000,
        },
        shot: ShotRule::Frame {
            target: ShotTarget::Axis {
                base_um,
                height_um: 2 * CELL_UM + HALF_CELL_UM,
            },
            focus: FocusOn::Target,
            margin_permille: 1_250,
            elevation_mdeg: 42_000,
            azimuth_mdeg: None,
            fov_mdeg: None,
        },
        priority: 10,
        blend_in_ms: 800,
        blend_out_ms: 1_000,
        hold_ms: 400,
    }
}

/// The scenario's track as the director sees it, when the scenario is a kit track.
pub fn scenario_track(scenario: Scenario) -> Option<Track> {
    match scenario {
        Scenario::AllPieces | Scenario::Showcase => {
            let mut t = parble_sim::allpieces::track();
            t.camera_zones.push(allpieces_demo());
            Some(t)
        }
        _ => None,
    }
}

/// The camera resources a track fills.
#[derive(SystemParam)]
pub struct CameraTrack<'w> {
    zones: ResMut<'w, CameraZones>,
    obstacles: ResMut<'w, CameraObstacles>,
}

impl CameraTrack<'_> {
    /// Fills them from `track`, or empties them.
    pub fn set(&mut self, track: Option<&Track>) {
        let (z, o) = track.map_or_else(
            || (Vec::new(), CameraObstacles::default()),
            |t| (zones_for(t), obstacles_for(t)),
        );
        self.zones.0 = z;
        *self.obstacles = o;
    }
}

/// Refreshes the [`CameraTrack`] when the loaded track changes. The editor's track changes with
/// every edit, so the editor refreshes it itself (`editor::publish_camera_track`).
pub fn publish_zones(
    clock: Res<SimClock>,
    mut camera: CameraTrack,
    mut seen: Local<Option<(u64, bool)>>,
) {
    let key = (clock.restarts, clock.tracks.loaded.is_some());
    if clock.scenario == Scenario::Editor || *seen == Some(key) {
        return;
    }
    *seen = Some(key);
    match &clock.tracks.loaded {
        Some(f) => camera.set(Some(&f.track)),
        None => camera.set(scenario_track(clock.scenario).as_ref()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parble_render::director::{Director, Frame, MarbleIn};

    /// The P0 tray's walls as solids: they stand higher than the lane is wide, so only a view along the
    /// lane, or a steep one, sees the marble between them. The side walls follow the ramp in steps.
    fn tray_solids() -> Vec<Solid> {
        use parble_sim::scene;
        const THICK_M: f32 = 0.002;
        let (h, run, len) = (
            scene::ramp_height_m(),
            scene::ramp_run_m(),
            scene::tray_length_m(),
        );
        let (half_w, wall) = (scene::tray_width_m() / 2.0, scene::wall_height_m());
        let floor = |x: f32| h * (1.0 - x / run).max(0.0);
        let side = half_w + THICK_M;
        let mut solids = Vec::new();
        let step = scene::cell_m() / 4.0;
        for i in 0..(len / step).round() as usize {
            let (x0, x1) = (i as f32 * step, (i + 1) as f32 * step);
            for z in [-side, half_w] {
                solids.push(Solid {
                    min: Vec3::new(x0, floor(x1), z),
                    max: Vec3::new(x1, floor(x0) + wall, z + THICK_M),
                });
            }
        }
        for (x, y) in [(-THICK_M, h), (len, 0.0)] {
            solids.push(Solid {
                min: Vec3::new(x, y, -side),
                max: Vec3::new(x + THICK_M, y + wall, side),
            });
        }
        solids
    }

    /// The ramp scene end to end with its own cues: the follow shot sees the marble between the
    /// tray's walls, which hide it from any view across the lane.
    #[test]
    fn the_ramp_camera_sees_the_marble_between_the_tray_walls() {
        let cues = parble_render::camera::Cues::ramp();
        let solids = tray_solids();
        let mut sim = parble_sim::Sim::ramp_scene();
        let mut d = Director::default();
        let (mut shown, mut clear) = (0, 0);
        for _ in 0..600 {
            sim.tick(4);
            let marbles: Vec<MarbleIn> = sim
                .marbles()
                .iter()
                .map(|s| MarbleIn {
                    p: Vec3::from_array(s.position),
                    v: Vec3::from_array(s.linvel),
                })
                .collect();
            let f = Frame {
                marbles: &marbles,
                dt: 1.0 / 60.0,
                aspect: 16.0 / 9.0,
                run: 0,
                hidden: &[],
                solids: &[],
            };
            let cue = cues.at(sim.tick_count()).map(|(i, s)| (i, s.rule()));
            let pose = d.update(&f, cue, &[]).unwrap();
            shown += 1;
            clear += u32::from(parble_render::director::line_of_sight(
                pose.eye,
                marbles[0].p,
                &solids,
            ));
        }
        let share = clear as f32 / shown as f32;
        assert!(share > 0.9, "the marble was in sight {share} of the run");
    }

    /// The all-pieces hints: three redirects and the tower socket frame their axis, the
    /// checkpoint gives a beat, and the demo zone comes first.
    #[test]
    fn allpieces_has_the_demo_zone_and_its_piece_hints() {
        let t = scenario_track(Scenario::AllPieces).unwrap();
        let zones = zones_for(&t);
        assert_eq!(zones[0].name, "tower drop");
        assert_eq!(zones[0].source, ZoneSource::Track);
        let hints: Vec<&str> = zones[1..].iter().map(|z| z.name.as_str()).collect();
        assert_eq!(hints.len(), 5, "{hints:?}");
        assert_eq!(
            hints
                .iter()
                .filter(|n| n.starts_with("blk_redirect"))
                .count(),
            3
        );
        assert!(hints.iter().any(|n| n.starts_with("mech_checkpoint_l1")));
        assert!(hints.iter().any(|n| n.starts_with("blk_tower_socket_l1")));
        for z in &t.camera_zones {
            assert_eq!(z.check(), Ok(()));
        }
    }

    /// The sim's own marble positions, read only: marble 0 enters the demo zone on its way down
    /// and leaves it again, and the director plays the zone and then returns to the cue.
    #[test]
    fn the_first_marble_drops_through_the_demo_zone() {
        let t = scenario_track(Scenario::AllPieces).unwrap();
        let zones = zones_for(&t);
        let o = obstacles_for(&t);
        let mut run = parble_sim::allpieces::run().unwrap();
        let mut d = Director::default();
        let (mut entered, mut left) = (None, None);
        let mut was_zone = false;
        for _ in 0..(parble_sim::allpieces::RUN_TICKS / 4) {
            run.tick(4);
            let marbles: Vec<MarbleIn> = run
                .marbles()
                .iter()
                .map(|s| MarbleIn {
                    p: Vec3::from_array(s.position),
                    v: Vec3::from_array(s.linvel),
                })
                .collect();
            d.update(
                &Frame {
                    marbles: &marbles,
                    dt: 1.0 / 60.0,
                    aspect: 16.0 / 9.0,
                    run: 0,
                    hidden: &o.hidden,
                    solids: &o.solids,
                },
                Some((0, Rule::FOLLOW)),
                &zones,
            );
            let in_demo = d.diag.zone == Some(0);
            if in_demo && !was_zone && entered.is_none() {
                entered = Some(run.tick_count());
            }
            if !in_demo && was_zone && left.is_none() {
                left = Some(run.tick_count());
            }
            was_zone = in_demo;
            if left.is_some() {
                break;
            }
        }
        let (entered, left) = (entered.expect("entered"), left.expect("left"));
        println!("demo zone: marble 0 enters at tick {entered}, the zone ends at tick {left}");
        assert!(left > entered + 240, "the beat lasts over a second");
        assert_eq!(d.diag.followed, Some(0));
    }

    /// The all-pieces track's hidden paths and solids: the drop, the redirects and the tower socket
    /// hide the marble, and the tall columns (the tower, the pillars) are solids.
    #[test]
    fn allpieces_obstacles_hide_the_drops_and_block_the_view_at_the_tower() {
        let t = scenario_track(Scenario::AllPieces).unwrap();
        let o = obstacles_for(&t);
        assert_eq!(o.hidden.len(), 6, "{:?}", o.hidden);
        assert!(!o.solids.is_empty());
        for h in &o.hidden {
            assert!(h.min.cmplt(h.max).all());
            // The exit sits on the piece's box.
            let grown = HiddenPath {
                min: h.min - Vec3::splat(1e-4),
                max: h.max + Vec3::splat(1e-4),
                exit: h.exit,
            };
            assert!(grown.contains(h.exit), "{h:?}");
        }
    }

    /// The whole all-pieces run, read from the sim: outside hidden paths the camera sees the
    /// followed marble past the track's solids in more frames than without avoidance, and in at
    /// least 85% of them (the camera before the steady follow rig scored 80% on these solids,
    /// which count every piece; its own 95% counted only stacked cells).
    #[test]
    fn the_allpieces_run_keeps_the_marble_in_sight() {
        let t = scenario_track(Scenario::AllPieces).unwrap();
        let zones = zones_for(&t);
        let o = obstacles_for(&t);
        let measure = |avoid: bool| {
            let mut run = parble_sim::allpieces::run().unwrap();
            let mut d = Director::default();
            let (mut frames, mut clear) = (0u32, 0u32);
            for _ in 0..(parble_sim::allpieces::RUN_TICKS / 4) {
                run.tick(4);
                let marbles: Vec<MarbleIn> = run
                    .marbles()
                    .iter()
                    .map(|s| MarbleIn {
                        p: Vec3::from_array(s.position),
                        v: Vec3::from_array(s.linvel),
                    })
                    .collect();
                let Some(pose) = d.update(
                    &Frame {
                        marbles: &marbles,
                        dt: 1.0 / 60.0,
                        aspect: 16.0 / 9.0,
                        run: 0,
                        hidden: &o.hidden,
                        solids: if avoid { &o.solids } else { &[] },
                    },
                    Some((0, Rule::FOLLOW)),
                    &zones,
                ) else {
                    continue;
                };
                let Some(m) = d.diag.followed.and_then(|i| marbles.get(i)) else {
                    continue;
                };
                if o.hidden.iter().any(|h| h.contains(m.p)) {
                    continue;
                }
                frames += 1;
                if parble_render::director::line_of_sight(pose.eye, m.p, &o.solids) {
                    clear += 1;
                }
            }
            clear as f32 / frames.max(1) as f32
        };
        let (plain, share) = (measure(false), measure(true));
        println!(
            "allpieces: clear line of sight in {share:.3} of frames ({plain:.3} without avoidance)"
        );
        assert!(share > plain, "avoidance helps: {share} vs {plain}");
        assert!(share >= 0.85, "clear in {share} of frames");
    }

    /// The tower drop zone, every pass of every marble: on each frame it plays, outside hidden
    /// paths, the followed marble projects inside the frame (its hold lets the marble go rather
    /// than lose it), and no camera view looks down more steeply than 60°. The one exception is
    /// the second after the director moves on to a new marble that is already at the tower: that
    /// blend starts from the old marble's view, so the new one comes into frame during it.
    #[test]
    fn the_tower_zone_keeps_the_marble_in_frame() {
        let t = scenario_track(Scenario::AllPieces).unwrap();
        let zones = zones_for(&t);
        let o = obstacles_for(&t);
        let aspect = 16.0 / 9.0;
        let mut run = parble_sim::allpieces::run().unwrap();
        let mut d = Director::default();
        let (mut frames, mut steepest) = (0u32, 0f32);
        let (mut followed, mut since_retarget) = (None, u32::MAX);
        for _ in 0..(parble_sim::allpieces::RUN_TICKS / 4) {
            run.tick(4);
            let marbles: Vec<MarbleIn> = run
                .marbles()
                .iter()
                .map(|s| MarbleIn {
                    p: Vec3::from_array(s.position),
                    v: Vec3::from_array(s.linvel),
                })
                .collect();
            let Some(pose) = d.update(
                &Frame {
                    marbles: &marbles,
                    dt: 1.0 / 60.0,
                    aspect,
                    run: 0,
                    hidden: &o.hidden,
                    solids: &o.solids,
                },
                Some((0, Rule::FOLLOW)),
                &zones,
            ) else {
                continue;
            };
            steepest = steepest.max((-pose.forward.y).asin());
            since_retarget = if d.diag.followed != followed && followed.is_some() {
                0
            } else {
                since_retarget.saturating_add(1)
            };
            followed = d.diag.followed;
            if d.diag.zone != Some(0) || since_retarget < 60 {
                continue;
            }
            let Some(m) = d.diag.followed.and_then(|i| marbles.get(i)) else {
                continue;
            };
            if o.hidden.iter().any(|h| h.contains(m.p)) {
                continue;
            }
            frames += 1;
            assert!(
                parble_render::director::in_frame(&pose, aspect, m.p, 1.0),
                "tick {}: marble {} out of frame",
                run.tick_count(),
                m.p
            );
        }
        println!(
            "tower zone: {frames} frames with the marble in frame; steepest view {:.1}°",
            steepest.to_degrees()
        );
        assert!(frames > 30, "the zone plays with the marble in sight");
        assert!(steepest <= std::f32::consts::FRAC_PI_3 + 0.01, "{steepest}");
    }

    /// The showcase director stays calm: in the 30 s all-pieces run it changes shot at most 12
    /// times (22 before piece hints waited [`parble_render::director::MIN_SHOT_S`]) and the view never turns
    /// faster than 200 °/s from one frame to the next (a retarget once flipped 32° in a frame).
    #[test]
    fn the_allpieces_director_changes_shot_rarely_and_turns_smoothly() {
        assert_eq!(
            parble_render::director::HINT_PRIORITY,
            camera_zone::HINT_PRIORITY
        );
        let t = scenario_track(Scenario::AllPieces).unwrap();
        let zones = zones_for(&t);
        let o = obstacles_for(&t);
        let mut run = parble_sim::allpieces::run().unwrap();
        let mut d = Director::default();
        let mut prev: Option<parble_render::director::Pose> = None;
        let mut max_turn = 0.0_f32;
        for _ in 0..(parble_sim::allpieces::RUN_TICKS / 4) {
            run.tick(4);
            let marbles: Vec<MarbleIn> = run
                .marbles()
                .iter()
                .map(|s| MarbleIn {
                    p: Vec3::from_array(s.position),
                    v: Vec3::from_array(s.linvel),
                })
                .collect();
            let frame = Frame {
                marbles: &marbles,
                dt: 1.0 / 60.0,
                aspect: 16.0 / 9.0,
                run: 0,
                hidden: &o.hidden,
                solids: &o.solids,
            };
            let Some(pose) = d.update(&frame, Some((0, Rule::FOLLOW)), &zones) else {
                continue;
            };
            if let Some(p) = prev {
                max_turn = max_turn.max(p.forward.angle_between(pose.forward).to_degrees() * 60.0);
            }
            prev = Some(pose);
        }
        println!(
            "allpieces director: {} shot changes, peak turn {max_turn:.0} deg/s",
            d.diag.blends
        );
        assert!(d.diag.blends <= 12, "{} shot changes", d.diag.blends);
        assert!(max_turn < 200.0, "turned {max_turn} deg/s in one frame");
    }
}
