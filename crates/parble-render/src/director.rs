//! The run camera's director (PRD §5.6): shot rules, camera zones and smooth blends. Pure logic on
//! glam types, so it is unit-tested without an app; [`crate::camera`] feeds it the marbles, the
//! camera clock and the zones each frame and applies the [`Pose`] it returns.
//!
//! # Shots
//!
//! A [`Rule`] is a camera rule evaluated every frame into a [`Pose`] (eye, unit forward, vertical
//! field of view, DoF focus distance):
//!
//! - [`Rule::Follow`]: the tracking shot, one steady rig. The look point rides on the marble, a
//!   little ahead of it, on a critically damped spring, and the eye hangs off the look point at a
//!   set elevation and distance (a little farther from a fast marble), so tracking only slides the
//!   camera. Its bearing is lazy ([`Shot::plan_view`]): it stays put until the marble travels more
//!   than [`FOLLOW_SLACK`] off the way it looks, or solid track keeps hiding the marble, and then
//!   turns no farther than it must. The turn is rate- and acceleration-limited
//!   ([`FOLLOW_MAX_YAW_RATE`], [`FOLLOW_MAX_YAW_ACCEL`]).
//! - [`Rule::Frame`]: pull back and fit a [`Target`] (the marble, a point, or a vertical axis
//!   segment) together with the marble, at a set elevation and either a set bearing or the bearing
//!   the camera had when the shot began. An axis stays centred in frame; the distance follows the
//!   marble, and where it will be [`FRAME_LEAD_S`] ahead, on a spring so the whole segment and the
//!   marble stay in view.
//! - [`Rule::Orbit`]: circle a point, starting from the camera's current bearing.
//! - [`Rule::Fixed`]: a fixed eye and look point.
//!
//! # Blends
//!
//! Every change of shot blends: a cue change, entering or leaving a zone, a change of followed
//! marble, a run restart. A blend mixes the outgoing [`Layer`] and the incoming shot, both still
//! evaluated live, with a smoothstep weight over the blend time: the eye is interpolated, the
//! forward direction's bearing and elevation interpolated, the field of view and focus distance interpolated. A blend that
//! starts during another keeps the one in flight as its source (nested up to [`MAX_DEPTH`], past
//! which the oldest freezes at its last pose), so retargeting never stops the camera dead. A run
//! restart freezes the outgoing layer first, so the teleported marble cannot drag it.
//!
//! The only snaps are the director's first frame and a hand-back from the orbit or fly camera
//! ([`Director::reset`]): those are user mode switches, not shot changes.
//!
//! # Zones
//!
//! A [`Zone`] is a volume (an axis-aligned box or a vertical cylinder) with a rule, a priority,
//! blend-in and blend-out times and a hold. The followed marble's interpolated position is tested
//! against every zone each frame; a zone it is inside stays inside until the marble is
//! [`EXIT_MARGIN_M`] past its boundary, and active [`Zone::hold_s`] longer, unless the marble has
//! sat past [`HOLD_FRAME_NDC`] of the frame for [`HOLD_EXIT_S`]. The active zone with
//! the highest priority (ties to the earlier zone) wins; with none, the scenario's cue plays. A
//! [`Rule::Fixed`] cue (an overview, a set shot) always plays: zones only take over a moving one. A
//! piece hint (priority [`HINT_PRIORITY`] or below) only takes the shot while the marble is inside
//! it and [`MIN_SHOT_S`] after the last shot change, so a busy run never chains cut into cut. The
//! zones read the marble positions the app already copies out of the sim, so they cannot reach the
//! sim or a trajectory hash.

use bevy::math::{Vec2, Vec3};
use serde::Serialize;

/// Default vertical field of view (degrees).
pub const FOV_DEG: f32 = 35.0;

/// Follow shot defaults (metres): `back` behind and `up` above the marble at rest, which also sets
/// the view's elevation, and the farthest the look point leads the marble.
pub const FOLLOW_BACK_M: f32 = 0.30;
pub const FOLLOW_UP_M: f32 = 0.27;
pub const FOLLOW_AHEAD_M: f32 = 0.06;
/// Smoothing time (seconds) of the follow shot's look point. The eye hangs off the look point at
/// the view's bearing, elevation and distance, so tracking the marble only slides the camera: the
/// view turns when the bearing or the elevation does, never because two springs disagree.
pub const FOLLOW_LOOK_SMOOTH_S: f32 = 0.30;
/// Smoothing of a framing shot's look point and distance (seconds).
pub const FRAME_SMOOTH_S: f32 = 0.35;
/// Fastest a framing shot changes its distance (m/s).
pub const FRAME_MAX_PULL_M_S: f32 = 1.0;
/// A framing shot fits where the marble will be this far ahead (seconds) as well as where it is,
/// so it pulls back before a marble rolling away reaches the frame's edge rather than after.
pub const FRAME_LEAD_S: f32 = 0.25;
/// Time constant of the velocity the look point leads by (seconds), so a knock on a wall or a drop
/// does not jerk it, and how far ahead along that velocity it looks (seconds).
pub const FOLLOW_VEL_SMOOTH_S: f32 = 0.25;
pub const FOLLOW_LEAD_S: f32 = 0.15;
/// The travel direction is the marble's displacement over this long (seconds), held while it covers
/// less than [`FOLLOW_MIN_TRAVEL_M`] on the ground (a marble rattling in a cup or at a joint).
pub const FOLLOW_TRAVEL_S: f32 = 1.2;
pub const FOLLOW_MIN_TRAVEL_M: f32 = 0.06;
/// The follow view stays put while the marble travels within this angle of the way it looks
/// (radians): a side view is as good as one from behind, and following every curve is what makes
/// a camera spin.
pub const FOLLOW_SLACK: f32 = 2.1;
/// What a view costs per radian it turns from the current one, and when solid track hides the
/// whole of the marble's next moments from it. Hiding is cheap on purpose: on nine measured tracks
/// weights from 0 to 1.2 all left the marble in sight 66 to 73% of the time, because the next
/// piece hides it again wherever the camera goes, and the higher ones only turned the camera more.
const FOLLOW_TURN_COST: f32 = 0.35;
/// What a view costs per radian past [`FOLLOW_SLACK`]: enough that a marble running at the lens
/// turns the camera.
const FOLLOW_OFF_COST: f32 = 1.3;
const FOLLOW_HIDDEN_COST: f32 = 0.8;
/// A new view must beat the one in play by this cost ([`Shot::plan_view`]) for this long (seconds),
/// so a curve on the way to another curve or a post sweeping past never turns the camera.
pub const FOLLOW_REPLAN_COST: f32 = 0.7;
pub const FOLLOW_REPLAN_S: f32 = 0.6;
/// How much farther the follow shot stands from a fast marble ([`FOLLOW_FAST_M_S`]) than from one
/// at rest, and the time constant of the speed that sets it (seconds).
pub const FOLLOW_FAST_PULL: f32 = 0.5;
pub const FOLLOW_FAST_M_S: f32 = 0.7;
pub const FOLLOW_SPEED_SMOOTH_S: f32 = 1.5;
/// The follow camera's yaw: it turns towards the window's heading with this response time, never
/// faster than [`FOLLOW_MAX_YAW_RATE`] (rad/s) and never changing that rate faster than
/// [`FOLLOW_MAX_YAW_ACCEL`] (rad/s²).
pub const FOLLOW_YAW_RESPONSE_S: f32 = 0.7;
pub const FOLLOW_MAX_YAW_RATE: f32 = 0.85;
pub const FOLLOW_MAX_YAW_ACCEL: f32 = 2.5;
/// A view whose forward has a y below minus this counts as top-down. Steeper than any rise
/// ([`FOLLOW_MAX_ELEVATION`]), so only a set shot from overhead does.
pub const FOLLOW_TOP_DOWN_Y: f32 = 0.95;
/// Steepest the follow view looks down when it rises to see past solid track (radians).
pub const FOLLOW_MAX_ELEVATION: f32 = std::f32::consts::FRAC_PI_3;
/// The rises and bearing changes the follow shot weighs when it looks for a view (radians). It never
/// looks from lower than its own elevation: that fills the frame with the dark room past the rug.
const FOLLOW_RISES: [f32; 3] = [0.0, 0.16, 0.31];
const FOLLOW_TURNS: [f32; 15] = [
    0.0, 0.35, -0.35, 0.7, -0.7, 1.05, -1.05, 1.4, -1.4, 1.75, -1.75, 2.3, -2.3, 2.8, -2.8,
];
/// The rises a framing shot or a blend tries to see past solid track, lowest first (radians). It
/// keeps its bearing.
pub const FRAME_LIFTS: [f32; 5] = [0.0, 0.2, 0.4, 0.6, 0.8];
/// A framing shot or a blend returns to its plain view once that has been clear this long
/// (seconds).
pub const CLEAR_RELEASE_S: f32 = 0.5;
/// How loosely a framing shot fits the marble itself, whatever its target's margin: a marble
/// rolling away from a loosely framed target must not zoom the view out by that margin too.
pub const FRAME_MARBLE_MARGIN: f32 = 1.25;
/// A framing shot pulls back no farther than this to keep the marble in view (metres); its target
/// may need more. Past it the marble leaves the frame and the shot's hold ends.
pub const FRAME_MARBLE_MAX_M: f32 = 1.0;
/// Acceleration limit of the rise a blend takes when its mixed view looks through solid track
/// (rad/s²). A blend lasts about a second, so the rise must reach its pace sooner than the follow
/// yaw's; its rate keeps the follow limit.
pub const BLEND_RISE_ACCEL: f32 = 6.0;
/// Blend time of a scripted cue change (seconds).
pub const CUE_BLEND_S: f32 = 0.8;
/// Blend time when the followed marble changes or a run restarts (seconds).
pub const RETARGET_BLEND_S: f32 = 2.0;
/// A piece hint (a zone at [`HINT_PRIORITY`] or below) only takes the shot this long after the
/// last shot change, so hints along a busy run never chain cut into cut.
pub const MIN_SHOT_S: f32 = 2.0;
/// The priority of the zones parble-core derives from the pieces (`camera_zone::HINT_PRIORITY`).
pub const HINT_PRIORITY: i32 = 1;
/// The shortest blend: a zone's 0 ms still eases (seconds).
pub const MIN_BLEND_S: f32 = 0.15;
/// Nested blends kept live; deeper sources freeze.
pub const MAX_DEPTH: usize = 3;
/// A marble inside a zone leaves it only this far past its boundary (metres).
pub const EXIT_MARGIN_M: f32 = 0.008;
/// A marble slower than this counts as at rest (m/s), and the director moves on to a moving one
/// after it has rested [`REST_S`].
pub const REST_SPEED: f32 = 0.03;
pub const REST_S: f32 = 1.0;
/// Radius kept around the marble when framing (metres).
const MARBLE_PAD_M: f32 = 0.015;

/// What a framing shot keeps in view (with the marble).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum Target {
    Marble,
    Point {
        at: [f32; 3],
    },
    /// A vertical segment from `base` to `top`.
    Axis {
        base: [f32; 3],
        top: [f32; 3],
    },
}

/// Where the depth of field focuses.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", tag = "on")]
pub enum Focus {
    Marble,
    /// The shot's target or look point.
    Target,
    /// A set distance (the look-dev set shots).
    Distance {
        m: f32,
    },
}

/// A camera rule. Lengths in metres, angles in radians, speeds in radians per second.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", tag = "rule")]
pub enum Rule {
    Follow {
        back: f32,
        up: f32,
        ahead: f32,
        /// Bearing of the view, as in [`Rule::Frame`]; `None` lets the shot plan its own.
        #[serde(skip_serializing_if = "Option::is_none")]
        azimuth: Option<f32>,
    },
    Frame {
        target: Target,
        focus: Focus,
        /// 1 fits the target edge to edge; larger is looser.
        margin: f32,
        elevation: f32,
        /// Bearing of the view (0 looks along −Z, π/2 along −X); `None` keeps the bearing the
        /// camera had when the shot began.
        azimuth: Option<f32>,
        fov: Option<f32>,
    },
    Orbit {
        center: [f32; 3],
        radius: f32,
        up: f32,
        speed: f32,
        focus: Focus,
    },
    Fixed {
        eye: [f32; 3],
        look: [f32; 3],
        focus: Focus,
        fov: Option<f32>,
    },
}

impl Rule {
    /// The default follow shot.
    pub const FOLLOW: Self = Self::Follow {
        back: FOLLOW_BACK_M,
        up: FOLLOW_UP_M,
        ahead: FOLLOW_AHEAD_M,
        azimuth: None,
    };

    pub fn name(&self) -> &'static str {
        match self {
            Self::Follow { .. } => "follow",
            Self::Frame { .. } => "frame",
            Self::Orbit { .. } => "orbit",
            Self::Fixed { .. } => "fixed",
        }
    }

    /// Whether the rule moves with the marble (so a new marble or a restart is a new shot).
    pub fn tracks_marble(&self) -> bool {
        match self {
            Self::Follow { .. } | Self::Frame { .. } => true,
            Self::Orbit { focus, .. } | Self::Fixed { focus, .. } => *focus == Focus::Marble,
        }
    }
}

/// A camera pose: eye, unit forward, vertical field of view (radians), DoF focus distance (m).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pose {
    pub eye: Vec3,
    pub forward: Vec3,
    pub fov: f32,
    pub focus: f32,
}

impl Pose {
    pub fn look(&self) -> Vec3 {
        self.eye + self.forward * self.focus.max(0.05)
    }
}

/// Smoothstep: zero slope at both ends. Its peak slope is 1.5, so a blend turns at most 1.5× its
/// mean rate (smootherstep's 1.875 whipped the view through the middle of a short blend).
pub fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Spherical interpolation of unit vectors.
pub fn slerp_dir(a: Vec3, b: Vec3, t: f32) -> Vec3 {
    let d = a.dot(b).clamp(-1.0, 1.0);
    if d > 0.9995 {
        return a.lerp(b, t).normalize_or(b);
    }
    let axis = if d < -0.9995 {
        // Opposite: turn about any axis perpendicular to `a`, preferring a level turn.
        let side = a.cross(Vec3::Y);
        if side.length_squared() > 1e-6 {
            Vec3::Y
        } else {
            Vec3::X
        }
    } else {
        a.cross(b).normalize()
    };
    let angle = d.acos();
    bevy::math::Quat::from_axis_angle(axis, angle * t) * a
}

/// The view direction `t` of the way from `a` to `b`: bearing (the short way round) and elevation
/// interpolated apart, so a blend between views facing apart turns level and never tips over the
/// top through a steeper view than either end. A straight-down end has no bearing: slerp then.
pub fn mix_dir(a: Vec3, b: Vec3, t: f32) -> Vec3 {
    let mut prev = f32::NAN;
    mix_dir_turning(a, b, t, &mut prev)
}

/// The bearing difference `d` (wrapped to ±π) taken the way that keeps it nearest `prev`, the
/// difference used last frame, and `prev` updated. A blend between views about half a turn apart
/// would otherwise flip from turning one way to the other the frame the difference crosses π.
fn turn_near(d: f32, prev: &mut f32) -> f32 {
    let d = wrap_angle(d);
    let d = if prev.is_nan() {
        d
    } else {
        [d, d + std::f32::consts::TAU, d - std::f32::consts::TAU]
            .into_iter()
            .min_by(|x, y| (x - *prev).abs().total_cmp(&(y - *prev).abs()))
            .unwrap_or(d)
    };
    *prev = d;
    d
}

/// [`mix_dir`], turning the way it turned last frame (`prev`, NaN for the first frame).
fn mix_dir_turning(a: Vec3, b: Vec3, t: f32, prev: &mut f32) -> Vec3 {
    if a.y.abs() > 0.999 || b.y.abs() > 0.999 {
        return slerp_dir(a, b, t);
    }
    let az = |f: Vec3| (-f.x).atan2(-f.z);
    let el = |f: Vec3| (-f.y).clamp(-1.0, 1.0).asin();
    let (aa, ab) = (az(a), az(b));
    let (ea, eb) = (el(a), el(b));
    forward_of(aa + turn_near(ab - aa, prev) * t, ea + (eb - ea) * t)
}

/// The pose `t` of the way from `a` to `b`.
pub fn mix(a: &Pose, b: &Pose, t: f32) -> Pose {
    mix_turning(a, b, t, &mut f32::NAN.clone())
}

/// [`mix`], turning the way it turned last frame. The point each view looks at interpolates, and
/// the eye hangs off it: mixing the eyes instead swings a subject both views hold out of frame
/// while they turn.
fn mix_turning(a: &Pose, b: &Pose, t: f32, turn: &mut f32) -> Pose {
    let forward = mix_dir_turning(a.forward, b.forward, t, turn);
    let focus = a.focus + (b.focus - a.focus) * t;
    let look = (a.eye + a.forward * a.focus).lerp(b.eye + b.forward * b.focus, t);
    Pose {
        eye: look - forward * focus,
        forward,
        fov: a.fov + (b.fov - a.fov) * t,
        focus,
    }
}

/// Critically damped spring towards `target` (Game Programming Gems 4, "Critically Damped Ease-In/
/// Ease-Out Smoothing"): stable for any `dt`.
pub fn smooth_damp(cur: Vec3, target: Vec3, vel: &mut Vec3, smooth_s: f32, dt: f32) -> Vec3 {
    let omega = 2.0 / smooth_s.max(1e-4);
    let x = omega * dt;
    let exp = 1.0 / (1.0 + x + 0.48 * x * x + 0.235 * x * x * x);
    let change = cur - target;
    let temp = (*vel + omega * change) * dt;
    *vel = (*vel - omega * temp) * exp;
    target + (change + temp) * exp
}

/// Unit forward for a bearing and elevation (positive looks down).
pub fn forward_of(azimuth: f32, elevation: f32) -> Vec3 {
    let (sa, ca) = azimuth.sin_cos();
    let (se, ce) = elevation.sin_cos();
    Vec3::new(-sa * ce, -se, -ca * ce)
}

/// Bearing of a view from `eye` towards `at` (see [`Rule::Frame::azimuth`]).
pub fn azimuth_of(eye: Vec3, at: Vec3) -> f32 {
    let o = eye - at;
    if o.x.abs() + o.z.abs() < 1e-6 {
        0.0
    } else {
        o.x.atan2(o.z)
    }
}

/// Distance from the look point at which a sphere of `radius` fills a view of vertical field of
/// view `fov` and width/height `aspect`, times `margin`.
pub fn fit_distance(radius: f32, fov: f32, aspect: f32, margin: f32) -> f32 {
    let half_v = fov * 0.5;
    let half_h = (half_v.tan() * aspect.max(0.1)).atan();
    radius * margin / half_v.min(half_h).sin().max(1e-3)
}

/// Angle in (−π, π].
pub fn wrap_angle(a: f32) -> f32 {
    let t = std::f32::consts::TAU;
    let a = a.rem_euclid(t);
    if a > std::f32::consts::PI { a - t } else { a }
}

/// A piece that hides the marble (a drop shaft, a tower, a tunnel, a hole): its box, and where the
/// marble comes out, from the piece's exit port (metres).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HiddenPath {
    pub min: Vec3,
    pub max: Vec3,
    pub exit: Vec3,
}

impl HiddenPath {
    pub fn contains(&self, p: Vec3) -> bool {
        p.cmpge(self.min).all() && p.cmple(self.max).all()
    }
}

/// Solid track that can block the view: an axis-aligned box (metres).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Solid {
    pub min: Vec3,
    pub max: Vec3,
}

impl Solid {
    pub fn contains(&self, p: Vec3) -> bool {
        p.cmpge(self.min).all() && p.cmple(self.max).all()
    }

    /// Whether the segment `a`-`b` passes through the box (slab test).
    pub fn hit(&self, a: Vec3, b: Vec3) -> bool {
        let d = b - a;
        let (mut t0, mut t1) = (0.0f32, 1.0f32);
        for i in 0..3 {
            let (o, di, lo, hi) = (a[i], d[i], self.min[i], self.max[i]);
            if di.abs() < 1e-9 {
                if o < lo || o > hi {
                    return false;
                }
            } else {
                let (ta, tb) = ((lo - o) / di, (hi - o) / di);
                t0 = t0.max(ta.min(tb));
                t1 = t1.min(ta.max(tb));
                if t0 > t1 {
                    return false;
                }
            }
        }
        true
    }
}

/// Whether `eye` sees `target` past `solids`. A solid holding the target (the piece the marble
/// rides in) does not count.
pub fn line_of_sight(eye: Vec3, target: Vec3, solids: &[Solid]) -> bool {
    solids
        .iter()
        .filter(|s| !s.contains(target))
        .all(|s| !s.hit(eye, target))
}

/// Moves `x` towards `target` with the follow yaw's response, rate and acceleration limits.
fn approach(x: &mut f32, rate: &mut f32, target: f32, dt: f32) {
    approach_with(x, rate, target, dt, FOLLOW_MAX_YAW_ACCEL);
}

/// [`approach`] with its own acceleration limit (rad/s²).
fn approach_with(x: &mut f32, rate: &mut f32, target: f32, dt: f32, accel: f32) {
    let want =
        ((target - *x) / FOLLOW_YAW_RESPONSE_S).clamp(-FOLLOW_MAX_YAW_RATE, FOLLOW_MAX_YAW_RATE);
    let dv = accel * dt;
    *rate += (want - *rate).clamp(-dv, dv);
    *x += *rate * dt;
}

/// How far from the centre (in normalised device coordinates) the marble may sit before a zone's
/// hold starts to let it go.
pub const HOLD_FRAME_NDC: f32 = 0.9;
/// How long (seconds) the marble must stay past [`HOLD_FRAME_NDC`] before a zone's hold ends, so
/// one frame at the edge does not cut the shot.
pub const HOLD_EXIT_S: f32 = 0.25;

/// Whether `q` projects inside `pose`'s frame, within `lim` of the centre in normalised device
/// coordinates.
pub fn in_frame(pose: &Pose, aspect: f32, q: Vec3, lim: f32) -> bool {
    let right = pose.forward.cross(Vec3::Y).normalize_or(Vec3::X);
    let up = right.cross(pose.forward);
    let t = (pose.fov * 0.5).tan();
    let r = q - pose.eye;
    let z = r.dot(pose.forward);
    z > 0.0
        && (r.dot(right) / (z * t * aspect.max(0.1))).abs() < lim
        && (r.dot(up) / (z * t)).abs() < lim
}

/// One marble as the director sees it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MarbleIn {
    pub p: Vec3,
    pub v: Vec3,
}

/// The inputs of one frame.
#[derive(Debug, Clone, Copy, Default)]
pub struct Frame<'a> {
    /// Interpolated marbles in spawn order.
    pub marbles: &'a [MarbleIn],
    /// Camera time step (seconds, real time).
    pub dt: f32,
    /// Viewport width / height.
    pub aspect: f32,
    /// Completed runs (a change is a restart).
    pub run: u32,
    /// Pieces that hide the marble, and where it comes out of each.
    pub hidden: &'a [HiddenPath],
    /// Solid track that can block the view.
    pub solids: &'a [Solid],
}

/// A trigger volume in metres.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", tag = "shape")]
pub enum Volume {
    Box {
        min: [f32; 3],
        max: [f32; 3],
    },
    Cylinder {
        base: [f32; 3],
        height: f32,
        radius: f32,
    },
}

impl Volume {
    /// Whether `p` is inside, grown by `grow` metres.
    pub fn contains(&self, p: Vec3, grow: f32) -> bool {
        match *self {
            Self::Box { min, max } => {
                let (lo, hi) = (Vec3::from_array(min) - grow, Vec3::from_array(max) + grow);
                p.cmpge(lo).all() && p.cmple(hi).all()
            }
            Self::Cylinder {
                base,
                height,
                radius,
            } => {
                let b = Vec3::from_array(base);
                let r = Vec2::new(p.x - b.x, p.z - b.z).length();
                r <= radius + grow && p.y >= b.y - grow && p.y <= b.y + height + grow
            }
        }
    }
}

/// Where a zone came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ZoneSource {
    /// Authored on the track (or the scenario's demo zone).
    Track,
    /// A piece's default camera hint.
    Piece,
}

/// A camera zone (see the module docs).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Zone {
    pub name: String,
    pub volume: Volume,
    pub rule: Rule,
    pub priority: i32,
    pub blend_in_s: f32,
    pub blend_out_s: f32,
    pub hold_s: f32,
    pub source: ZoneSource,
}

/// What the director is playing.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Key {
    Cue { idx: usize, run: u32 },
    Zone(usize),
}

/// A live shot: its rule, the marble it is bound to, and its springs.
#[derive(Debug, Clone)]
struct Shot {
    rule: Rule,
    marble: Option<usize>,
    started: bool,
    look: Vec3,
    look_vel: Vec3,
    /// Framing: the bearing captured at the start, and the smoothed distance.
    azimuth: f32,
    dist: f32,
    dist_vel: Vec3,
    /// Orbit angle.
    angle: f32,
    /// Follow: the shot's own clock, the marble's recent path (time, position), its smoothed
    /// velocity and speed, the yaw rate, and the travel direction's bearing.
    clock: f32,
    hist: Vec<(f32, Vec3)>,
    vel: Vec3,
    speed: f32,
    yaw_rate: f32,
    heading: Option<f32>,
    /// Follow: the view it is turning to (bearing, rise), and how long another has been better.
    goal: (f32, f32),
    better_s: f32,
    /// Framing: the rise in play, and how long the plain view has been clear. `lift` is the eased
    /// rise of either shot.
    rise: f32,
    lift: f32,
    lift_rate: f32,
    plain_clear_s: f32,
    last: Option<Pose>,
}

impl Shot {
    /// Eases a framing shot's rise towards the lowest of [`FRAME_LIFTS`] that is `clear`. The rise
    /// in play stays while it is clear, and the plain view returns once clear for
    /// [`CLEAR_RELEASE_S`].
    fn rise_clear(&mut self, first: bool, dt: f32, clear: &dyn Fn(f32) -> bool) {
        self.plain_clear_s = if clear(0.0) {
            self.plain_clear_s + dt
        } else {
            0.0
        };
        if first || self.plain_clear_s >= CLEAR_RELEASE_S {
            self.rise = 0.0;
        }
        if !clear(self.rise) {
            self.rise = FRAME_LIFTS
                .into_iter()
                .find(|l| clear(*l))
                .unwrap_or(self.rise);
        }
        if first {
            (self.lift, self.lift_rate) = (self.rise, 0.0);
        } else {
            approach(&mut self.lift, &mut self.lift_rate, self.rise, dt);
        }
    }

    /// Chooses the follow view ([`Shot::goal`]). Every candidate is a turn and a rise from where the
    /// camera is, and costs its turn and rise, the angle it is off the travel direction past
    /// [`FOLLOW_SLACK`], and how much of the marble's next moments solid track hides from it. The
    /// view in play stays until another is better by [`FOLLOW_REPLAN_COST`] for
    /// [`FOLLOW_REPLAN_S`]; `now` takes the best at once (nothing on screen to keep).
    fn plan_view(&mut self, f: &Frame, m: MarbleIn, base: f32, dist: f32, now: bool) {
        // While the marble is in a hidden path the view must see where it comes out.
        let probes = match f.hidden.iter().find(|h| h.contains(m.p)) {
            Some(h) => [(h.exit, 1.0), (h.exit, 0.0), (h.exit, 0.0)],
            None => [
                (m.p, 1.0),
                (m.p + self.vel * 0.2, 0.6),
                (m.p + self.vel * 0.4, 0.4),
            ],
        };
        let reach = dist + 0.4;
        let near: Vec<Solid> = f
            .solids
            .iter()
            .filter(|s| m.p.clamp(s.min, s.max).distance(m.p) < reach)
            .copied()
            .collect();
        let (azimuth, heading) = (self.azimuth, self.heading);
        let cost = |(az, rise): (f32, f32)| {
            let eye = m.p - forward_of(az, (base + rise).min(FOLLOW_MAX_ELEVATION)) * dist;
            let hidden: f32 = probes
                .iter()
                .filter(|(p, w)| *w > 0.0 && !line_of_sight(eye, *p, &near))
                .map(|(_, w)| w)
                .sum();
            let off = heading.map_or(0.0, |h| {
                FOLLOW_OFF_COST * (wrap_angle(az - h).abs() - FOLLOW_SLACK).max(0.0)
            });
            let turn = if now {
                0.0
            } else {
                wrap_angle(az - azimuth).abs()
            };
            FOLLOW_TURN_COST * turn + 0.5 * rise + off + FOLLOW_HIDDEN_COST * hidden
        };
        let held = cost(self.goal);
        // Nothing can beat a view this cheap by enough.
        if !now && held < FOLLOW_REPLAN_COST {
            self.better_s = 0.0;
            return;
        }
        let from = if now {
            self.heading.unwrap_or(azimuth)
        } else {
            azimuth
        };
        let mut best = (held, self.goal);
        for rise in FOLLOW_RISES {
            for turn in FOLLOW_TURNS {
                let view = (wrap_angle(from + turn), rise);
                let c = cost(view);
                if c < best.0 {
                    best = (c, view);
                }
            }
        }
        self.better_s = if held - best.0 > FOLLOW_REPLAN_COST {
            self.better_s + f.dt.max(0.0)
        } else {
            0.0
        };
        if now || self.better_s >= FOLLOW_REPLAN_S {
            self.goal = best.1;
            self.better_s = 0.0;
        }
    }

    fn new(rule: Rule, marble: Option<usize>) -> Self {
        Self {
            rule,
            marble,
            started: false,
            look: Vec3::ZERO,
            look_vel: Vec3::ZERO,
            azimuth: 0.0,
            dist: 0.0,
            dist_vel: Vec3::ZERO,
            angle: 0.0,
            clock: 0.0,
            hist: Vec::new(),
            vel: Vec3::ZERO,
            speed: 0.0,
            yaw_rate: 0.0,
            heading: None,
            goal: (0.0, 0.0),
            better_s: 0.0,
            rise: 0.0,
            lift: 0.0,
            lift_rate: 0.0,
            plain_clear_s: 0.0,
            last: None,
        }
    }

    /// The pose this frame. `from` is the camera's pose when the shot starts (for the framing
    /// bearing and the orbit's start angle). `None` before the shot has a marble to work from.
    fn eval(&mut self, f: &Frame, from: Option<&Pose>) -> Option<Pose> {
        let m = self.marble.and_then(|i| f.marbles.get(i)).copied();
        if self.rule.tracks_marble() && m.is_none() {
            // The marble is gone (a cleared track): hold the last pose.
            return self.last;
        }
        let first = !self.started;
        self.started = true;
        let dt = f.dt.max(0.0);
        let depth_to = |eye: Vec3, fwd: Vec3, p: Vec3| (p - eye).dot(fwd).max(0.01);
        let pose = match self.rule {
            Rule::Follow {
                back,
                up,
                ahead,
                azimuth,
            } => {
                let m = m?;
                let toward = |tau: f32| 1.0 - (-dt / tau).exp();
                self.clock += dt;
                self.hist.push((self.clock, m.p));
                let keep = self.clock - FOLLOW_TRAVEL_S;
                let old = self.hist.iter().take_while(|(t, _)| *t < keep).count();
                self.hist.drain(..old.min(self.hist.len() - 1));
                if first {
                    self.vel = m.v;
                    self.speed = m.v.length();
                } else {
                    self.vel += (m.v - self.vel) * toward(FOLLOW_VEL_SMOOTH_S);
                    self.speed += (m.v.length() - self.speed) * toward(FOLLOW_SPEED_SMOOTH_S);
                }
                let flat = |v: Vec3| Vec3::new(v.x, 0.0, v.z);
                let travel = flat(m.p - self.hist[0].1);
                if travel.length() > FOLLOW_MIN_TRAVEL_M {
                    self.heading = Some(azimuth_of(Vec3::ZERO, travel));
                } else if first && flat(m.v).length() > REST_SPEED {
                    self.heading = Some(azimuth_of(Vec3::ZERO, flat(m.v)));
                }

                // The look point: on the marble, a little ahead of it. Its target leads by the
                // smoothed velocity × the spring's time, which cancels the spring's steady lag.
                let lead = (self.vel * FOLLOW_LEAD_S).clamp_length_max(ahead.max(0.0));
                if first {
                    self.look = m.p + lead;
                    self.look_vel = m.v;
                } else {
                    self.look = smooth_damp(
                        self.look,
                        m.p + lead + self.vel * FOLLOW_LOOK_SMOOTH_S,
                        &mut self.look_vel,
                        FOLLOW_LOOK_SMOOTH_S,
                        dt,
                    );
                }

                let base = up.atan2(back);
                let fast = ease(self.speed / FOLLOW_FAST_M_S);
                let dist = back.hypot(up) * (1.0 + FOLLOW_FAST_PULL * fast);
                if first {
                    // Start from the bearing the camera already has, so a shot change slides and
                    // never swings. A near top-down view has none worth keeping.
                    let kept = from
                        .filter(|p| p.forward.y > -FOLLOW_TOP_DOWN_Y)
                        .map(|p| (-p.forward.x).atan2(-p.forward.z));
                    self.azimuth = azimuth
                        .or(kept)
                        .or(self.heading)
                        .unwrap_or(-std::f32::consts::FRAC_PI_2);
                    self.goal = (self.azimuth, 0.0);
                }
                if azimuth.is_none() {
                    self.plan_view(f, m, base, dist, first && from.is_none());
                }
                if first && from.is_none() {
                    (self.azimuth, self.lift) = self.goal;
                } else {
                    let to = self.azimuth + wrap_angle(self.goal.0 - self.azimuth);
                    approach(&mut self.azimuth, &mut self.yaw_rate, to, dt);
                    self.azimuth = wrap_angle(self.azimuth);
                    approach(&mut self.lift, &mut self.lift_rate, self.goal.1, dt);
                }
                let fwd = forward_of(self.azimuth, (base + self.lift).min(FOLLOW_MAX_ELEVATION));
                Pose {
                    eye: self.look - fwd * dist,
                    forward: fwd,
                    fov: FOV_DEG.to_radians(),
                    focus: dist,
                }
            }
            Rule::Frame {
                target,
                focus,
                margin,
                elevation,
                azimuth,
                fov,
            } => {
                let m = m?;
                let fov = fov.unwrap_or(FOV_DEG.to_radians());
                let (centre, pts): (Vec3, Vec<Vec3>) = match target {
                    Target::Marble => (m.p, vec![m.p]),
                    Target::Point { at } => (Vec3::from_array(at), vec![Vec3::from_array(at)]),
                    Target::Axis { base, top } => {
                        let (b, t) = (Vec3::from_array(base), Vec3::from_array(top));
                        ((b + t) * 0.5, vec![b, t])
                    }
                };
                let reach = |pts: &[Vec3]| {
                    pts.iter().map(|q| q.distance(centre)).fold(0.0, f32::max) + MARBLE_PAD_M
                };
                // Never closer than the follow shot, so a small target only recentres the view.
                let dist = fit_distance(reach(&pts), fov, f.aspect, margin)
                    .max(
                        fit_distance(
                            reach(&[m.p, m.p + m.v * FRAME_LEAD_S]),
                            fov,
                            f.aspect,
                            margin.min(FRAME_MARBLE_MARGIN),
                        )
                        .min(FRAME_MARBLE_MAX_M),
                    )
                    .max(FOLLOW_BACK_M.hypot(FOLLOW_UP_M));
                if first {
                    self.azimuth = azimuth.unwrap_or_else(|| {
                        from.map_or(0.0, |p| (-p.forward.x).atan2(-p.forward.z))
                    });
                    self.look = centre;
                    self.dist = dist;
                } else {
                    self.look =
                        smooth_damp(self.look, centre, &mut self.look_vel, FRAME_SMOOTH_S, dt);
                    let next = smooth_damp(
                        Vec3::splat(self.dist),
                        Vec3::splat(dist),
                        &mut self.dist_vel,
                        FRAME_SMOOTH_S,
                        dt,
                    )
                    .x;
                    // A marble rolling away from the target pulls the camera back no faster
                    // than this, so the shot never races after it.
                    let cap = FRAME_MAX_PULL_M_S * dt;
                    self.dist += (next - self.dist).clamp(-cap, cap);
                }
                // The marble stays in sight past solid track: the view rises when it would not.
                // While the marble is in a hidden path the view must see the exit instead.
                let (az, look, dist) = (self.azimuth, self.look, self.dist);
                let view = |lift: f32| forward_of(az, (elevation + lift).min(FOLLOW_MAX_ELEVATION));
                let probes = match f.hidden.iter().find(|h| h.contains(m.p)) {
                    Some(h) => [h.exit, h.exit],
                    None => [m.p, m.p + m.v * 0.25],
                };
                self.rise_clear(first, dt, &|lift| {
                    let eye = look - view(lift) * dist;
                    probes.iter().all(|p| line_of_sight(eye, *p, f.solids))
                });
                let fwd = view(self.lift);
                let eye = self.look - fwd * self.dist;
                let focus_m = match (focus, target) {
                    (Focus::Distance { m }, _) => m,
                    (Focus::Marble, _) | (Focus::Target, Target::Marble) => depth_to(eye, fwd, m.p),
                    (Focus::Target, Target::Point { .. }) => depth_to(eye, fwd, self.look),
                    (Focus::Target, Target::Axis { base, top }) => {
                        // The axis point level with the eye's line of sight: its centre's depth.
                        let mid = (Vec3::from_array(base) + Vec3::from_array(top)) * 0.5;
                        depth_to(eye, fwd, mid)
                    }
                };
                Pose {
                    eye,
                    forward: fwd,
                    fov,
                    focus: focus_m,
                }
            }
            Rule::Orbit {
                center,
                radius,
                up,
                speed,
                focus,
            } => {
                let c = Vec3::from_array(center);
                if first {
                    self.angle = from.map_or(0.0, |p| azimuth_of(p.eye, c));
                } else {
                    self.angle += speed * dt;
                }
                let (s, co) = self.angle.sin_cos();
                let eye = c + Vec3::new(s * radius, up, co * radius);
                let fwd = (c - eye).normalize_or(Vec3::NEG_Z);
                Pose {
                    eye,
                    forward: fwd,
                    fov: FOV_DEG.to_radians(),
                    focus: focus_depth(focus, eye, fwd, c, m),
                }
            }
            Rule::Fixed {
                eye,
                look,
                focus,
                fov,
            } => {
                let (eye, look) = (Vec3::from_array(eye), Vec3::from_array(look));
                let fwd = (look - eye).normalize_or(Vec3::NEG_Z);
                Pose {
                    eye,
                    forward: fwd,
                    fov: fov.unwrap_or(FOV_DEG.to_radians()),
                    focus: focus_depth(focus, eye, fwd, look, m),
                }
            }
        };
        self.last = Some(pose);
        Some(pose)
    }
}

fn focus_depth(focus: Focus, eye: Vec3, fwd: Vec3, target: Vec3, m: Option<MarbleIn>) -> f32 {
    match (focus, m) {
        (Focus::Distance { m }, _) => m,
        (Focus::Marble, Some(m)) => (m.p - eye).dot(fwd).max(0.01),
        _ => (target - eye).dot(fwd).max(0.01),
    }
}

/// The director's output stack: one shot, a frozen pose, or a blend from a layer into a shot.
#[derive(Debug, Clone)]
enum Layer {
    Shot(Box<Shot>),
    Frozen(Pose),
    Blend {
        from: Box<Layer>,
        to: Box<Shot>,
        t: f32,
        dur: f32,
        /// The bearing turn the blend made last frame, so it keeps turning the same way
        /// ([`turn_near`]); NaN until its first frame.
        turn: f32,
    },
}

impl Layer {
    fn depth(&self) -> usize {
        match self {
            Self::Blend { from, .. } => 1 + from.depth(),
            _ => 0,
        }
    }

    /// Replaces the layer `level` blends down with its last pose.
    fn freeze_at(&mut self, level: usize) {
        if level == 0 {
            if let Some(p) = self.last_pose() {
                *self = Self::Frozen(p);
            }
        } else if let Self::Blend { from, .. } = self {
            from.freeze_at(level - 1);
        }
    }

    fn last_pose(&self) -> Option<Pose> {
        match self {
            Self::Shot(s) => s.last,
            Self::Frozen(p) => Some(*p),
            Self::Blend {
                from,
                to,
                t,
                dur,
                turn,
            } => match (from.last_pose(), to.last) {
                (Some(a), Some(b)) => Some(mix_turning(&a, &b, ease(*t / *dur), &mut turn.clone())),
                (a, b) => b.or(a),
            },
        }
    }

    /// This frame's pose; advances blends by `f.dt` and collapses finished ones.
    fn eval(&mut self, f: &Frame, start: Option<&Pose>) -> Option<Pose> {
        match self {
            Self::Shot(s) => s.eval(f, start),
            Self::Frozen(p) => Some(*p),
            Self::Blend {
                from,
                to,
                t,
                dur,
                turn,
            } => {
                let a = from.eval(f, None);
                let b = to.eval(f, a.as_ref().or(start));
                *t = (*t + f.dt.max(0.0)).min(*dur);
                let progress = *t / *dur;
                let pose = match (a, b) {
                    (Some(a), Some(b)) => Some(mix_turning(&a, &b, ease(progress), turn)),
                    (a, b) => b.or(a),
                };
                if *t >= *dur {
                    *self = Self::Shot(to.clone());
                }
                pose
            }
        }
    }

    fn top(&self) -> Option<&Shot> {
        match self {
            Self::Shot(s) | Self::Blend { to: s, .. } => Some(s),
            Self::Frozen(_) => None,
        }
    }
}

/// The active blend, for the state JSON.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlendDiag {
    /// 0 at the start, 1 at the end (eased weight in `weight`).
    pub progress: f32,
    pub weight: f32,
    pub duration_s: f32,
    /// The layers being mixed below the incoming shot.
    pub depth: usize,
}

/// The director's state for the state JSON (`camera.director`).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectorDiag {
    /// The incoming (or settled) shot's rule.
    pub shot: Option<Rule>,
    /// `cue` or `zone`.
    pub source: Option<&'static str>,
    /// The cue index when `source` is `cue`.
    pub cue: Option<usize>,
    /// The playing zone's index into the zone list and its name.
    pub zone: Option<usize>,
    pub zone_name: Option<String>,
    pub blend: Option<BlendDiag>,
    /// Blends started since start (cue changes, zone entries and exits, retargets, restarts).
    pub blends: u32,
    /// Index of the followed marble.
    pub followed: Option<usize>,
    /// Zones known, and the zones the followed marble is in (by index).
    pub zones: usize,
    pub inside: Vec<usize>,
    /// The followed marble's hidden path, when it is in one: where it will come out and the
    /// estimated seconds until it does (distance over its speed).
    pub hidden: Option<HiddenDiag>,
    /// Whether the camera sees the followed marble past solid track this frame.
    pub clear: Option<bool>,
}

/// A hidden path the followed marble is in.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HiddenDiag {
    pub exit: [f32; 3],
    pub eta_s: f32,
}

/// The director (see the module docs).
#[derive(Debug, Clone, Default)]
pub struct Director {
    layer: Option<Layer>,
    key: Option<Key>,
    run: Option<u32>,
    followed: Option<usize>,
    rest_s: f32,
    /// Per zone: inside now, and seconds since the marble was last inside.
    inside: Vec<bool>,
    since: Vec<f32>,
    /// Seconds the followed marble has sat past [`HOLD_FRAME_NDC`] in a row.
    out_of_frame_s: f32,
    /// Seconds since the shot last changed (see [`MIN_SHOT_S`]).
    shot_s: f32,
    pub diag: DirectorDiag,
    /// The rise applied to the mixed pose when a blend between two clear shots still looks
    /// through solid track: the move in play, its eased state, and the plain view's clear time.
    post: f32,
    post_lift: f32,
    post_rate: f32,
    post_clear_s: f32,
}

impl Director {
    /// Forget the shot: the next frame snaps to the director's shot (a hand-back from orbit or
    /// fly, which the user drove).
    pub fn reset(&mut self) {
        self.layer = None;
        self.key = None;
    }

    /// The followed marble: the current one while it moves or has rested under [`REST_S`];
    /// otherwise the newest moving marble. The newest has the most of its run ahead, so the shot
    /// stays on one marble from release to finish; the oldest is about to finish too, and one
    /// bumped in a finish cup counts as moving.
    fn pick_marble(&mut self, f: &Frame) -> Option<usize> {
        let moving = |m: &MarbleIn| m.v.length() > REST_SPEED;
        match self.followed.and_then(|i| f.marbles.get(i).map(|m| (i, m))) {
            Some((i, m)) if moving(m) => {
                self.rest_s = 0.0;
                Some(i)
            }
            Some((i, _)) => {
                self.rest_s += f.dt.max(0.0);
                if self.rest_s < REST_S {
                    return Some(i);
                }
                match f.marbles.iter().rposition(moving) {
                    Some(j) => {
                        self.rest_s = 0.0;
                        Some(j)
                    }
                    None => Some(i),
                }
            }
            None => {
                self.rest_s = 0.0;
                f.marbles
                    .iter()
                    .rposition(moving)
                    .or((!f.marbles.is_empty()).then_some(0))
            }
        }
    }

    /// One frame: picks the shot from `cue` (index and shot) and `zones`, and returns the pose, or
    /// `None` while there is nothing to frame yet.
    pub fn update(
        &mut self,
        f: &Frame,
        cue: Option<(usize, Rule)>,
        zones: &[Zone],
    ) -> Option<Pose> {
        let dt = f.dt.max(0.0);
        let restarted = self.run.is_some_and(|r| r != f.run);
        self.run = Some(f.run);
        if restarted {
            // The marbles teleported back to the start: nothing may keep tracking them.
            self.followed = None;
            let settled_still =
                matches!(&self.layer, Some(Layer::Shot(s)) if !s.rule.tracks_marble());
            if !settled_still && let Some(p) = self.layer.as_ref().and_then(Layer::last_pose) {
                self.layer = Some(Layer::Frozen(p));
            }
        }
        let before = self.followed;
        self.followed = self.pick_marble(f);
        let retarget = before.is_some() && before != self.followed;

        // Zone membership of the followed marble.
        if self.inside.len() != zones.len() {
            self.inside = vec![false; zones.len()];
            self.since = vec![f32::INFINITY; zones.len()];
        }
        let p = self.followed.and_then(|i| f.marbles.get(i)).map(|m| m.p);
        for (i, z) in zones.iter().enumerate() {
            let grow = if self.inside[i] { EXIT_MARGIN_M } else { 0.0 };
            self.inside[i] = !restarted && p.is_some_and(|p| z.volume.contains(p, grow));
            self.since[i] = if self.inside[i] {
                0.0
            } else if restarted {
                f32::INFINITY
            } else {
                self.since[i] + dt
            };
        }
        // A zone's hold never leaves the marble out of frame: once it has left the volume and the
        // camera has not had it in frame for [`HOLD_EXIT_S`], the hold ends and the shot blends
        // back.
        let out = matches!(
            (p, self.layer.as_ref().and_then(Layer::last_pose)),
            (Some(p), Some(pose)) if !in_frame(&pose, f.aspect, p, HOLD_FRAME_NDC)
        );
        self.out_of_frame_s = if out && !restarted {
            self.out_of_frame_s + dt
        } else {
            0.0
        };
        if self.out_of_frame_s >= HOLD_EXIT_S {
            for i in 0..zones.len() {
                if !self.inside[i] {
                    self.since[i] = f32::INFINITY;
                }
            }
        }
        // A fixed cue is a set shot over its scene: zones never take it over.
        let set_shot = matches!(cue, Some((_, Rule::Fixed { .. })));
        let active = zones
            .iter()
            .enumerate()
            .filter(|_| !set_shot)
            .filter(|(i, z)| {
                let current = self.key == Some(Key::Zone(*i));
                self.since[*i] <= z.hold_s.max(MIN_BLEND_S)
                    && (current
                        || self.key.is_none()
                        || z.priority > HINT_PRIORITY
                        || (self.inside[*i] && self.shot_s >= MIN_SHOT_S))
            })
            .max_by(|(i, a), (j, b)| a.priority.cmp(&b.priority).then(j.cmp(i)))
            .map(|(i, _)| i);

        let (key, rule, blend) = match (active, cue) {
            (Some(i), _) => (Key::Zone(i), zones[i].rule, zones[i].blend_in_s),
            (None, Some((idx, rule))) => {
                let leaving = match self.key {
                    Some(Key::Zone(z)) => zones.get(z).map(|z| z.blend_out_s),
                    _ => None,
                };
                (
                    Key::Cue { idx, run: f.run },
                    rule,
                    leaving.unwrap_or(CUE_BLEND_S),
                )
            }
            (None, None) => return self.layer.as_ref().and_then(Layer::last_pose),
        };

        let same = |a: &Key, b: &Key| match (a, b) {
            // A restart re-enters the same cue: a new shot only if it tracks the marble.
            (Key::Cue { idx: i, .. }, Key::Cue { idx: j, .. }) => i == j,
            _ => a == b,
        };
        let changed = !self.key.is_some_and(|k| same(&k, &key))
            || (restarted && rule.tracks_marble())
            || (retarget && rule.tracks_marble())
            || self.layer.as_ref().and_then(Layer::top).is_none();
        if changed {
            let shot = Box::new(Shot::new(rule, self.followed));
            self.layer = Some(match self.layer.take() {
                None => Layer::Shot(shot),
                Some(mut from) => {
                    let dur = if restarted || (retarget && same_key(self.key, key)) {
                        RETARGET_BLEND_S
                    } else {
                        blend
                    }
                    .max(MIN_BLEND_S);
                    if from.depth() + 1 >= MAX_DEPTH {
                        from.freeze_at(MAX_DEPTH - 2);
                    }
                    self.diag.blends += 1;
                    Layer::Blend {
                        from: Box::new(from),
                        to: shot,
                        t: 0.0,
                        dur,
                        turn: f32::NAN,
                    }
                }
            });
            self.key = Some(key);
            self.shot_s = 0.0;
        } else {
            self.shot_s += dt;
        }
        let start = self.layer.as_ref().and_then(Layer::last_pose);
        let pose = self.layer.as_mut()?.eval(f, start.as_ref());
        let pose = pose.map(|p| self.keep_in_sight(f, p));

        let d = &mut self.diag;
        d.shot = Some(rule);
        (d.source, d.cue, d.zone) = match key {
            Key::Cue { idx, .. } => (Some("cue"), Some(idx), None),
            Key::Zone(i) => (Some("zone"), None, Some(i)),
        };
        d.zone_name = d.zone.map(|i| zones[i].name.clone());
        d.blend = match &self.layer {
            Some(l @ Layer::Blend { t, dur, .. }) => Some(BlendDiag {
                progress: *t / *dur,
                weight: ease(*t / *dur),
                duration_s: *dur,
                depth: l.depth(),
            }),
            _ => None,
        };
        d.followed = self.followed;
        d.zones = zones.len();
        d.inside = (0..zones.len()).filter(|i| self.inside[*i]).collect();
        let m = self.followed.and_then(|i| f.marbles.get(i)).copied();
        d.hidden = m.and_then(|m| {
            let h = f.hidden.iter().find(|h| h.contains(m.p))?;
            Some(HiddenDiag {
                exit: h.exit.to_array(),
                eta_s: m.p.distance(h.exit) / m.v.length().max(0.2),
            })
        });
        d.clear = m
            .zip(pose)
            .map(|(m, p)| line_of_sight(p.eye, m.p, f.solids));
        pose
    }
}

impl Director {
    /// The mixed pose, risen about the marble's depth when it would look through solid track
    /// (a blend mixes two clear views into one that need not be). The rise eases with the follow
    /// yaw's response and rate limit but the quicker [`BLEND_RISE_ACCEL`], and is released once the
    /// plain pose has been clear for [`CLEAR_RELEASE_S`].
    fn keep_in_sight(&mut self, f: &Frame, p: Pose) -> Pose {
        let m = self.followed.and_then(|i| f.marbles.get(i)).copied();
        let dt = f.dt.max(0.0);
        // Only a blend needs it: a settled shot keeps itself clear, and stacking the two rises
        // would double the pitch rate.
        let blending = matches!(self.layer, Some(Layer::Blend { .. }));
        let Some(m) = m.filter(|m| {
            blending && !f.solids.is_empty() && !f.hidden.iter().any(|h| h.contains(m.p))
        }) else {
            self.post = 0.0;
            approach(&mut self.post_lift, &mut self.post_rate, 0.0, dt);
            return self.lifted(p, None);
        };
        let depth = (m.p - p.eye).dot(p.forward).max(0.05);
        let pivot = p.eye + p.forward * depth;
        let probes = [m.p, m.p + m.v * 0.25];
        let clear = |lift: f32| {
            let e = Self::rise(p, pivot, lift).eye;
            probes.iter().all(|q| line_of_sight(e, *q, f.solids))
        };
        self.post_clear_s = if clear(0.0) {
            self.post_clear_s + dt
        } else {
            0.0
        };
        if self.post_clear_s >= CLEAR_RELEASE_S {
            self.post = 0.0;
        }
        let blocked_now = !clear(self.post_lift);
        if blocked_now || !clear(self.post) {
            let from = FRAME_LIFTS
                .iter()
                .position(|c| *c == self.post)
                .map_or(0, |i| if blocked_now { i + 1 } else { 0 });
            self.post = FRAME_LIFTS[from.min(FRAME_LIFTS.len() - 1)..]
                .iter()
                .copied()
                .find(|c| clear(*c))
                // No lift clears (the marble is under a piece): rising further buys nothing.
                .unwrap_or(self.post);
        }
        approach_with(
            &mut self.post_lift,
            &mut self.post_rate,
            self.post,
            dt,
            BLEND_RISE_ACCEL,
        );
        self.lifted(p, Some(pivot))
    }

    fn lifted(&self, p: Pose, pivot: Option<Vec3>) -> Pose {
        if self.post_lift.abs() < 1e-4 {
            return p;
        }
        Self::rise(p, pivot.unwrap_or_else(|| p.look()), self.post_lift)
    }

    /// `p` swung up by `lift` about `pivot`, still looking at it.
    fn rise(p: Pose, pivot: Vec3, lift: f32) -> Pose {
        let r = pivot.distance(p.eye).max(0.01);
        let az = azimuth_of(p.eye, pivot);
        let el = (-p.forward.y).clamp(-1.0, 1.0).asin();
        // A view already steeper than the limit (a set shot from overhead) keeps its elevation.
        let fwd = forward_of(az, (el + lift).min(FOLLOW_MAX_ELEVATION.max(el)));
        let eye = pivot - fwd * r;
        Pose {
            eye,
            forward: fwd,
            fov: p.fov,
            focus: p.focus,
        }
    }
}

fn same_key(a: Option<Key>, b: Key) -> bool {
    match (a, b) {
        (Some(Key::Cue { idx: i, .. }), Key::Cue { idx: j, .. }) => i == j,
        (Some(a), b) => a == b,
        (None, _) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f32 = 1.0 / 60.0;

    fn frame(marbles: &[MarbleIn], run: u32) -> Frame<'_> {
        Frame {
            marbles,
            dt: DT,
            aspect: 16.0 / 9.0,
            run,
            ..Default::default()
        }
    }

    fn fixed(eye: [f32; 3], look: [f32; 3]) -> Rule {
        Rule::Fixed {
            eye,
            look,
            focus: Focus::Target,
            fov: None,
        }
    }

    /// Per-frame change of two poses: eye distance (m), view angle (rad), focus (m), fov (rad).
    fn step(a: &Pose, b: &Pose) -> (f32, f32, f32, f32) {
        (
            a.eye.distance(b.eye),
            a.forward.dot(b.forward).clamp(-1.0, 1.0).acos(),
            (a.focus - b.focus).abs(),
            (a.fov - b.fov).abs(),
        )
    }

    fn axis_zone() -> Zone {
        Zone {
            name: "axis".into(),
            volume: Volume::Cylinder {
                base: [1.0, 0.0, 0.0],
                height: 0.3,
                radius: 0.06,
            },
            rule: Rule::Frame {
                target: Target::Axis {
                    base: [1.0, 0.0, 0.0],
                    top: [1.0, 0.3, 0.0],
                },
                focus: Focus::Target,
                margin: 1.3,
                elevation: 0.3,
                azimuth: None,
                fov: Some(40f32.to_radians()),
            },
            priority: 10,
            blend_in_s: 0.9,
            blend_out_s: 1.2,
            hold_s: 0.0,
            source: ZoneSource::Track,
        }
    }

    /// Two moving views about half a turn apart: the blend keeps turning the way it started
    /// instead of flipping to "the short way round" the frame their bearings cross 180°.
    #[test]
    fn a_blend_across_half_a_turn_never_flips_direction() {
        let mut prev = f32::NAN;
        let mut last: Option<Vec3> = None;
        for k in 0..=60 {
            let t = k as f32 / 60.0;
            // `b` drifts from 175° to 185° away from `a` while the blend runs.
            let a = forward_of(0.0, 0.3);
            let b = forward_of(175f32.to_radians() + 10f32.to_radians() * t, 0.3);
            let f = mix_dir_turning(a, b, ease(t), &mut prev);
            if let Some(l) = last {
                let step = l.angle_between(f).to_degrees();
                assert!(step < 6.0, "the view jumped {step}° at t={t}");
            }
            last = Some(f);
        }
    }

    #[test]
    fn ease_and_slerp_hit_their_ends() {
        assert_eq!(ease(0.0), 0.0);
        assert_eq!(ease(1.0), 1.0);
        assert!((ease(0.5) - 0.5).abs() < 1e-6);
        let (a, b) = (Vec3::X, Vec3::NEG_Z);
        assert!(slerp_dir(a, b, 0.0).distance(a) < 1e-5);
        assert!(slerp_dir(a, b, 1.0).distance(b) < 1e-5);
        assert!((slerp_dir(a, b, 0.5).length() - 1.0).abs() < 1e-5);
        assert!((slerp_dir(a, -a, 0.5).length() - 1.0).abs() < 1e-5);
    }

    #[test]
    fn smooth_damp_converges_without_overshoot() {
        let mut v = Vec3::ZERO;
        let mut x = Vec3::ZERO;
        let target = Vec3::new(1.0, 0.0, 0.0);
        for _ in 0..240 {
            x = smooth_damp(x, target, &mut v, 0.2, DT);
            assert!(x.x <= 1.0 + 1e-4);
        }
        assert!((x - target).length() < 1e-3);
        let y = smooth_damp(Vec3::ZERO, target, &mut Vec3::ZERO.clone(), 0.2, 10.0);
        assert!(y.is_finite());
    }

    /// A cue change between two fixed shots 1 m apart: the eye never moves more per frame than
    /// smoothstep's peak slope allows, and the first and last frames sit on the two shots.
    #[test]
    fn a_cue_blend_bounds_the_per_frame_change() {
        let a = fixed([0.0, 0.5, 1.0], [0.0, 0.0, 0.0]);
        let b = fixed([1.0, 0.5, 1.0], [1.0, 0.0, -0.5]);
        let mut d = Director::default();
        let m = [MarbleIn {
            p: Vec3::ZERO,
            v: Vec3::ZERO,
        }];
        let first = d.update(&frame(&m, 0), Some((0, a)), &[]).unwrap();
        assert_eq!(first.eye, Vec3::new(0.0, 0.5, 1.0), "the first frame snaps");
        let mut last = first;
        let mut peak = 0f32;
        for _ in 0..120 {
            let p = d.update(&frame(&m, 0), Some((1, b)), &[]).unwrap();
            let (de, da, ..) = step(&last, &p);
            peak = peak.max(de);
            assert!(da < 0.05, "turned {da} rad in one frame");
            last = p;
        }
        let bound = 1.5 * 1.0 / (CUE_BLEND_S / DT);
        assert!(peak <= bound * 1.02, "peak {peak} > {bound}");
        assert!(peak > bound * 0.8, "the blend took its whole time");
        assert!(last.eye.distance(Vec3::new(1.0, 0.5, 1.0)) < 1e-4);
        assert_eq!(d.diag.blends, 1);
        assert!(d.diag.blend.is_none());
    }

    /// A marble rolling along +X through an axis zone, out, back in mid-blend-out, and out again;
    /// then the followed marble changes and the run restarts. No frame jumps.
    #[test]
    fn zones_retargets_and_restarts_never_jump() {
        let zones = [axis_zone()];
        let mut d = Director::default();
        let mut last: Option<Pose> = None;
        let mut entered = false;
        let mut max = (0f32, 0f32, 0f32, 0f32);
        let mut check = |p: Pose, max: &mut (f32, f32, f32, f32)| {
            if let Some(l) = last {
                let s = step(&l, &p);
                *max = (
                    max.0.max(s.0),
                    max.1.max(s.1),
                    max.2.max(s.2),
                    max.3.max(s.3),
                );
            }
            last = Some(p);
        };
        // Marble 0 rolls +X at 0.5 m/s through the zone (x 0.94..1.06), reverses inside the
        // blend-out, comes back through, then rests; marble 1 starts moving far away.
        let mut x = 0.4f32;
        let mut vx = 0.5f32;
        for i in 0..900 {
            // Speed changes at 4 m/s² (a marble rebounding off a wall), never instantly.
            let want = match i {
                0..100 => 0.5,
                100..200 => -0.5,
                _ => 0.0,
            };
            vx += (want - vx).clamp(-4.0 * DT, 4.0 * DT);
            x += vx * DT;
            let m1v = if i > 400 { 0.4 } else { 0.0 };
            let m = [
                MarbleIn {
                    p: Vec3::new(x, 0.1, 0.0),
                    v: Vec3::new(vx, 0.0, 0.0),
                },
                MarbleIn {
                    p: Vec3::new(0.2 + m1v * (i as f32 - 400.0).max(0.0) * DT, 0.1, 0.4),
                    v: Vec3::new(m1v, 0.0, 0.0),
                },
            ];
            let run = u32::from(i >= 700);
            let p = d
                .update(&frame(&m, run), Some((0, Rule::FOLLOW)), &zones)
                .unwrap();
            entered |= d.diag.zone == Some(0);
            check(p, &mut max);
        }
        assert!(entered, "the marble entered the zone");
        assert_eq!(
            d.diag.blends, 6,
            "enter, exit, re-enter, exit, retarget, restart"
        );
        // The worst case is the analytic blend bound: smoothstep peaks at 1.5× the mean rate,
        // so a ~0.7 m pull-back over 0.9 s moves the eye at most ~0.025 m a frame, and the second
        // exit (the marble now heading −X) turns the view half round over the 1.2 s blend-out.
        let half_turn = 1.5 * std::f32::consts::PI / (1.2 / DT);
        assert!(max.0 < 0.03, "eye jumped {} m in one frame", max.0);
        assert!(
            max.1 < half_turn + 0.01,
            "view turned {} rad in one frame",
            max.1
        );
        assert!(max.2 < 0.05, "focus jumped {} m in one frame", max.2);
        assert!(max.3 < 0.01, "fov jumped {} rad in one frame", max.3);
    }

    #[test]
    fn framing_an_axis_keeps_both_ends_and_the_marble_in_view() {
        let zone = axis_zone();
        let mut d = Director::default();
        let aspect = 16.0 / 9.0;
        for (i, mp) in [
            Vec3::new(1.05, 0.28, 0.02),
            Vec3::new(0.95, 0.02, -0.05),
            Vec3::new(1.0, 0.15, 0.06),
        ]
        .into_iter()
        .enumerate()
        {
            let m = [MarbleIn {
                p: mp,
                v: Vec3::new(0.0, -0.3, 0.0),
            }];
            // Settle: the first frame snaps into the zone shot, then the springs settle.
            let mut pose = None;
            for _ in 0..240 {
                pose = d.update(
                    &Frame {
                        marbles: &m,
                        dt: DT,
                        aspect,
                        run: i as u32,
                        ..Default::default()
                    },
                    None,
                    std::slice::from_ref(&zone),
                );
            }
            let pose = pose.unwrap();
            // Project into normalised device coordinates of the pose's view.
            let right = pose.forward.cross(Vec3::Y).normalize();
            let up = right.cross(pose.forward);
            let t = (pose.fov * 0.5).tan();
            let ndc = |q: Vec3| {
                let r = q - pose.eye;
                let z = r.dot(pose.forward);
                (
                    z,
                    Vec2::new(r.dot(right) / (z * t * aspect), r.dot(up) / (z * t)),
                )
            };
            for q in [Vec3::new(1.0, 0.0, 0.0), Vec3::new(1.0, 0.3, 0.0), mp] {
                let (z, n) = ndc(q);
                assert!(z > 0.0, "{q} behind the camera");
                assert!(
                    n.x.abs() < 0.95 && n.y.abs() < 0.95,
                    "{q} at {n} is outside the frame"
                );
            }
            // The axis is centred.
            assert!(ndc(Vec3::new(1.0, 0.15, 0.0)).1.x.abs() < 0.05);
        }
    }

    /// A set shot (`--camera overview`) holds still while the marble runs through a zone.
    #[test]
    fn a_zone_never_takes_over_a_fixed_cue() {
        let zones = [axis_zone()];
        let set = fixed([1.0, 1.0, 2.0], [1.0, 0.0, 0.0]);
        let mut d = Director::default();
        let mut first = None;
        let mut entered = false;
        for k in 0..240 {
            let m = [MarbleIn {
                p: Vec3::new(k as f32 * 0.5 * DT, 0.1, 0.0),
                v: Vec3::new(0.5, 0.0, 0.0),
            }];
            let p = d.update(&frame(&m, 0), Some((0, set)), &zones).unwrap();
            assert_eq!(
                p,
                *first.get_or_insert(p),
                "the set shot moved at frame {k}"
            );
            entered |= !d.diag.inside.is_empty();
        }
        assert!(entered, "the marble never reached the zone");
        assert_eq!(d.diag.blends, 0);
    }

    /// Rising to see past track never lowers a view already steeper than the follow limit.
    #[test]
    fn a_rise_never_lowers_a_steep_view() {
        let forward = forward_of(0.3, 1.4);
        let p = Pose {
            eye: -forward * 0.3,
            forward,
            fov: 0.6,
            focus: 0.3,
        };
        for lift in FRAME_LIFTS {
            let r = Director::rise(p, Vec3::ZERO, lift);
            assert!(r.forward.y <= p.forward.y + 1e-5, "lift {lift}: {r:?}");
        }
    }

    #[test]
    fn overlapping_zones_resolve_by_priority_and_hold() {
        let mut low = axis_zone();
        low.priority = HINT_PRIORITY + 1;
        low.name = "low".into();
        low.volume = Volume::Box {
            min: [0.0, 0.0, -0.1],
            max: [1.2, 0.3, 0.1],
        };
        low.hold_s = 0.5;
        let high = axis_zone();
        let zones = [low, high];
        let mut d = Director::default();
        let at = |x: f32| {
            [MarbleIn {
                p: Vec3::new(x, 0.1, 0.0),
                v: Vec3::new(0.5, 0.0, 0.0),
            }]
        };
        d.update(&frame(&at(0.8), 0), Some((0, Rule::FOLLOW)), &zones);
        assert_eq!(d.diag.zone, Some(0));
        d.update(&frame(&at(1.0), 0), Some((0, Rule::FOLLOW)), &zones);
        assert_eq!(d.diag.zone, Some(1), "the higher priority wins");
        // Just out of both, still in frame: the hold keeps zone 0 for 0.5 s, then the cue returns.
        for _ in 0..20 {
            d.update(&frame(&at(1.22), 0), Some((0, Rule::FOLLOW)), &zones);
        }
        assert_eq!(d.diag.zone, Some(0));
        for _ in 0..30 {
            d.update(&frame(&at(1.22), 0), Some((0, Rule::FOLLOW)), &zones);
        }
        assert_eq!(d.diag.source, Some("cue"));
        // A marble that leaves the frame ends the hold once it has been out for HOLD_EXIT_S.
        d.update(&frame(&at(0.8), 0), Some((0, Rule::FOLLOW)), &zones);
        assert_eq!(d.diag.zone, Some(0));
        let mut out_s = 0.0;
        while out_s + DT < HOLD_EXIT_S {
            d.update(&frame(&at(6.0), 0), Some((0, Rule::FOLLOW)), &zones);
            out_s += DT;
        }
        assert_eq!(
            d.diag.zone,
            Some(0),
            "one moment out of frame keeps the hold"
        );
        d.update(&frame(&at(6.0), 0), Some((0, Rule::FOLLOW)), &zones);
        d.update(&frame(&at(6.0), 0), Some((0, Rule::FOLLOW)), &zones);
        assert_eq!(d.diag.source, Some("cue"), "the hold let the marble go");
    }

    #[test]
    fn no_marble_frames_nothing_and_a_set_shot_survives_restarts() {
        let mut d = Director::default();
        assert!(
            d.update(&frame(&[], 0), Some((0, Rule::FOLLOW)), &[])
                .is_none()
        );
        let set = Rule::Fixed {
            eye: [0.0, 1.0, 1.0],
            look: [0.0, 0.0, 0.0],
            focus: Focus::Distance { m: 1.2 },
            fov: None,
        };
        let mut d = Director::default();
        let a = d.update(&frame(&[], 0), Some((0, set)), &[]).unwrap();
        let b = d.update(&frame(&[], 1), Some((0, set)), &[]).unwrap();
        assert_eq!(a, b);
        assert_eq!(d.diag.blends, 0);
        assert_eq!(a.focus, 1.2);
    }

    #[test]
    fn orbit_starts_from_the_current_bearing() {
        let mut d = Director::default();
        let m = [MarbleIn {
            p: Vec3::ZERO,
            v: Vec3::ZERO,
        }];
        d.update(
            &frame(&m, 0),
            Some((0, fixed([0.0, 0.3, 1.0], [0.0, 0.0, 0.0]))),
            &[],
        );
        let orbit = Rule::Orbit {
            center: [0.0, 0.0, 0.0],
            radius: 1.0,
            up: 0.3,
            speed: 0.5,
            focus: Focus::Target,
        };
        let p = d.update(&frame(&m, 0), Some((1, orbit)), &[]).unwrap();
        // One frame in, the camera is still essentially where it was.
        assert!(p.eye.distance(Vec3::new(0.0, 0.3, 1.0)) < 0.01);
    }

    /// A marble path: `n` frames of (position, velocity). Straight +X at `v` for `straight` frames,
    /// a 90° left turn onto −Z round a 90 mm arc (the kit's rail curve), then straight −Z.
    fn corner_path(v: f32, straight: usize, after: usize) -> Vec<MarbleIn> {
        let r = 0.09;
        let mut out = Vec::new();
        let mut p = Vec3::new(0.0, 0.1, 0.0);
        for _ in 0..straight {
            p.x += v * DT;
            out.push(MarbleIn { p, v: Vec3::X * v });
        }
        let c = p + Vec3::new(0.0, 0.0, -r);
        let arc_frames = ((std::f32::consts::FRAC_PI_2 * r / v) / DT).round() as usize;
        for k in 1..=arc_frames {
            let a = std::f32::consts::FRAC_PI_2 * k as f32 / arc_frames as f32;
            let q = c + Vec3::new(a.sin() * r, 0.0, a.cos() * r);
            let dir = Vec3::new(a.cos(), 0.0, -a.sin());
            out.push(MarbleIn { p: q, v: dir * v });
        }
        p = *out.last().map(|m| &m.p).unwrap();
        for _ in 0..after {
            p.z -= v * DT;
            out.push(MarbleIn {
                p,
                v: Vec3::NEG_Z * v,
            });
        }
        out
    }

    fn yaw_of(f: Vec3) -> f32 {
        (-f.x).atan2(-f.z)
    }

    /// The follow camera's peak yaw rate and acceleration over `path`, and the poses.
    fn follow(path: &[MarbleIn], solids: &[Solid]) -> (f32, f32, Vec<Pose>) {
        let mut d = Director::default();
        let poses: Vec<Pose> = path
            .iter()
            .map(|m| {
                d.update(
                    &Frame {
                        solids,
                        ..frame(std::slice::from_ref(m), 0)
                    },
                    Some((0, Rule::FOLLOW)),
                    &[],
                )
                .unwrap()
            })
            .collect();
        let rates: Vec<f32> = poses
            .windows(2)
            .map(|w| wrap_angle(yaw_of(w[1].forward) - yaw_of(w[0].forward)) / DT)
            .collect();
        let peak = |v: &mut dyn Iterator<Item = f32>| v.fold(0f32, |a, x| a.max(x.abs()));
        (
            peak(&mut rates.iter().copied()),
            peak(&mut rates.windows(2).map(|w| (w[1] - w[0]) / DT)),
            poses,
        )
    }

    /// A 90° corner never turns the follow camera: the side view it becomes is as good.
    #[test]
    fn a_corner_does_not_turn_the_follow_camera() {
        let (rate, _, poses) = follow(&corner_path(0.5, 60, 240), &[]);
        assert!(rate < 1e-3, "peak yaw rate {rate} rad/s");
        for (p, m) in poses.iter().zip(&corner_path(0.5, 60, 240)) {
            assert!(in_frame(p, 16.0 / 9.0, m.p, 0.6), "{} off centre", m.p);
        }
    }

    /// A marble that comes back towards the camera does turn it, once, within the yaw limits, and
    /// only until the marble no longer runs at the lens.
    #[test]
    fn a_hairpin_turns_the_follow_camera_once_and_gently() {
        let mut path = corner_path(0.4, 90, 1);
        // The second half of the hairpin: back along −X, 0.18 m over.
        let (mut p, r) = (path.last().unwrap().p, 0.09);
        let c = p - Vec3::X * r;
        for k in 1..=22 {
            let a = std::f32::consts::FRAC_PI_2 * k as f32 / 22.0;
            p = c + Vec3::new(a.cos() * r, 0.0, -a.sin() * r);
            path.push(MarbleIn {
                p,
                v: Vec3::new(-a.sin(), 0.0, -a.cos()) * 0.4,
            });
        }
        for _ in 0..240 {
            p.x -= 0.4 * DT;
            path.push(MarbleIn {
                p,
                v: Vec3::NEG_X * 0.4,
            });
        }
        let (rate, accel, poses) = follow(&path, &[]);
        assert!(
            rate <= FOLLOW_MAX_YAW_RATE + 0.01,
            "peak yaw rate {rate} rad/s"
        );
        assert!(accel < 3.0, "peak yaw acceleration {accel} rad/s²");
        let yaws: Vec<f32> = poses.iter().map(|p| yaw_of(p.forward)).collect();
        let turned: f32 = yaws.windows(2).map(|w| wrap_angle(w[1] - w[0]).abs()).sum();
        let net = wrap_angle(yaws[yaws.len() - 1] - yaws[0]).abs();
        assert!(net > 0.5, "it turned {net} rad");
        assert!(turned < net + 0.15, "turned {turned} rad for {net} net");
        let off = wrap_angle(yaws[yaws.len() - 1] - std::f32::consts::FRAC_PI_2).abs();
        assert!(
            off <= FOLLOW_SLACK + 0.1,
            "still {off} rad off the travel direction"
        );
    }

    /// A marble rattling in a finish cup (small moves in every direction) leaves the view alone.
    #[test]
    fn a_marble_rattling_in_place_does_not_turn_the_follow_camera() {
        let path: Vec<MarbleIn> = (0..360)
            .map(|k| {
                let a = k as f32 * 0.4;
                MarbleIn {
                    p: Vec3::new(a.cos() * 0.01, 0.1, a.sin() * 0.01),
                    v: Vec3::new(-a.sin(), 0.0, a.cos()) * 0.24,
                }
            })
            .collect();
        let (rate, ..) = follow(&path, &[]);
        assert!(rate < 1e-3, "peak yaw rate {rate} rad/s");
    }

    /// On a straight the look point leads the marble and the eye trails it.
    #[test]
    fn the_follow_look_point_leads_the_marble() {
        let path = corner_path(0.5, 150, 0);
        let mut d = Director::default();
        let mut pose = None;
        for m in &path[..120] {
            pose = d.update(
                &frame(std::slice::from_ref(m), 0),
                Some((0, Rule::FOLLOW)),
                &[],
            );
        }
        let (pose, m) = (pose.unwrap(), path[119]);
        let look = pose.look();
        assert!(look.x - m.p.x > 0.03, "look {look} vs marble {}", m.p);
        assert!(pose.eye.x < m.p.x, "eye {} is behind", pose.eye);
        // The focus is on the look point, ahead of the marble.
        let marble_depth = (m.p - pose.eye).dot(pose.forward);
        assert!(
            pose.focus > marble_depth,
            "focus {} vs marble {marble_depth}",
            pose.focus
        );
    }

    #[test]
    fn volumes_contain_their_points() {
        let b = Volume::Box {
            min: [0.0, 0.0, 0.0],
            max: [1.0, 1.0, 1.0],
        };
        assert!(b.contains(Vec3::splat(0.5), 0.0));
        assert!(!b.contains(Vec3::new(1.005, 0.5, 0.5), 0.0));
        assert!(b.contains(Vec3::new(1.005, 0.5, 0.5), 0.01));
        let c = Volume::Cylinder {
            base: [0.0, 0.0, 0.0],
            height: 1.0,
            radius: 0.1,
        };
        assert!(c.contains(Vec3::new(0.05, 0.9, 0.05), 0.0));
        assert!(!c.contains(Vec3::new(0.2, 0.5, 0.0), 0.0));
        assert!(!c.contains(Vec3::new(0.0, 1.1, 0.0), 0.0));
    }

    /// Projects `q` into normalised device coordinates of `pose`: (depth, ndc).
    fn ndc(pose: &Pose, aspect: f32, q: Vec3) -> (f32, Vec2) {
        let right = pose.forward.cross(Vec3::Y).normalize();
        let up = right.cross(pose.forward);
        let t = (pose.fov * 0.5).tan();
        let r = q - pose.eye;
        let z = r.dot(pose.forward);
        (
            z,
            Vec2::new(r.dot(right) / (z * t * aspect), r.dot(up) / (z * t)),
        )
    }

    /// Peak yaw and pitch rates of a pose sequence (rad/s).
    fn peak_rates(poses: &[Pose]) -> (f32, f32) {
        let pitch = |f: Vec3| f.y.asin();
        poses.windows(2).fold((0f32, 0f32), |(y, p), w| {
            (
                y.max((wrap_angle(yaw_of(w[1].forward) - yaw_of(w[0].forward)) / DT).abs()),
                p.max(((pitch(w[1].forward) - pitch(w[0].forward)) / DT).abs()),
            )
        })
    }

    /// The marble rolls into a drop shaft, falls out of sight and comes out of the shaft's side
    /// port heading a new way. While it is hidden the camera turns and pulls back to the exit the
    /// track predicts, through the follow yaw limits, so the exit is in frame when it reappears.
    #[test]
    fn a_hidden_path_puts_its_exit_in_view_before_the_marble_reappears() {
        let shaft = HiddenPath {
            min: Vec3::new(0.50, 0.0, -0.03),
            max: Vec3::new(0.56, 0.24, 0.03),
            exit: Vec3::new(0.53, 0.03, 0.03),
        };
        let mut path = Vec::new();
        let mut p = Vec3::new(0.0, 0.2, 0.0);
        let mut push = |p: Vec3, v: Vec3| path.push(MarbleIn { p, v });
        while p.x < 0.53 {
            p.x += 0.5 * DT;
            push(p, Vec3::X * 0.5);
        }
        while p.y > 0.03 {
            p.y -= 0.4 * DT;
            push(p, Vec3::NEG_Y * 0.4);
        }
        for _ in 0..90 {
            p.z += 0.3 * DT;
            push(p, Vec3::Z * 0.3);
        }
        let hidden = [shaft];
        let mut d = Director::default();
        let aspect = 16.0 / 9.0;
        let mut poses = Vec::new();
        let mut reappeared = None;
        let mut was_hidden = false;
        let mut saw_eta = false;
        for m in &path {
            let pose = d
                .update(
                    &Frame {
                        marbles: std::slice::from_ref(m),
                        dt: DT,
                        aspect,
                        hidden: &hidden,
                        ..Default::default()
                    },
                    Some((0, Rule::FOLLOW)),
                    &[],
                )
                .unwrap();
            poses.push(pose);
            let inside = shaft.contains(m.p);
            saw_eta |= d.diag.hidden.is_some_and(|h| h.eta_s > 0.0);
            if was_hidden && !inside && reappeared.is_none() {
                reappeared = Some(pose);
            }
            was_hidden |= inside;
        }
        assert!(saw_eta, "the diag reports the exit and its time");
        let pose = reappeared.expect("the marble comes out");
        let (z, n) = ndc(&pose, aspect, shaft.exit);
        assert!(z > 0.0, "exit behind the camera");
        assert!(n.x.abs() < 1.0 && n.y.abs() < 1.0, "exit off frame at {n}");
        let (yaw, _) = peak_rates(&poses);
        assert!(yaw < 1.0, "peak yaw rate {yaw} rad/s");
    }

    /// When the followed marble finishes, the director moves on to the newest moving marble (the
    /// most run ahead), not the oldest, and stays on it while older ones finish or get bumped.
    #[test]
    fn a_finished_marble_hands_over_to_the_newest_moving_one() {
        let mut d = Director::default();
        let fwd = Vec3::new(0.3, 0.0, 0.0);
        let mut ms = vec![
            MarbleIn {
                p: Vec3::ZERO,
                v: fwd,
            },
            MarbleIn {
                p: Vec3::new(0.5, 0.0, 0.0),
                v: fwd,
            },
            MarbleIn {
                p: Vec3::new(1.0, 0.0, 0.0),
                v: fwd,
            },
        ];
        let step = |d: &mut Director, ms: &[MarbleIn]| {
            d.update(
                &Frame {
                    marbles: ms,
                    dt: 1.0 / 60.0,
                    aspect: 16.0 / 9.0,
                    ..Default::default()
                },
                Some((0, Rule::FOLLOW)),
                &[],
            );
            d.diag.followed
        };
        assert_eq!(step(&mut d, &ms), Some(2), "newest moving at the start");
        // Marble 2 finishes: rests past REST_S while 0 and 1 still move.
        ms[2].v = Vec3::ZERO;
        let mut f = None;
        for _ in 0..((REST_S * 60.0) as usize + 2) {
            f = step(&mut d, &ms);
        }
        assert_eq!(f, Some(1), "hands over to the newest still moving");
        // Marble 0 finishes and gets bumped (moving again): the shot stays on 1.
        for _ in 0..120 {
            assert_eq!(step(&mut d, &ms), Some(1));
        }
    }

    /// A wall that keeps hiding the marble moves the camera to a view past it; a post it only
    /// passes behind does not.
    #[test]
    fn a_wall_moves_the_follow_camera_and_a_passing_post_does_not() {
        let path = corner_path(0.2, 600, 0);
        // The view looks along −Z, across the track.
        let side = Pose {
            eye: Vec3::new(0.0, 0.4, 0.3),
            forward: Vec3::new(0.0, -0.7, -0.7).normalize(),
            fov: FOV_DEG.to_radians(),
            focus: 0.42,
        };
        let run = |solid: Solid| {
            let mut s = Shot::new(Rule::FOLLOW, Some(0));
            let solids = [solid];
            let poses: Vec<Pose> = path
                .iter()
                .map(|m| {
                    let f = Frame {
                        solids: &solids,
                        ..frame(std::slice::from_ref(m), 0)
                    };
                    s.eval(&f, Some(&side)).unwrap()
                })
                .collect();
            let seen = |from: usize| {
                poses[from..]
                    .iter()
                    .zip(&path[from..])
                    .filter(|(p, m)| line_of_sight(p.eye, m.p, &solids))
                    .count() as f32
                    / (path.len() - from) as f32
            };
            (peak_rates(&poses), seen(360))
        };
        let wall = Solid {
            min: Vec3::new(0.3, 0.0, 0.05),
            max: Vec3::new(3.0, 0.4, 0.09),
        };
        let ((yaw, pitch), clear) = run(wall);
        assert!(yaw > 0.1 || pitch > 0.1, "the wall moves the camera");
        assert!(yaw < 1.0 && pitch < 1.0, "yaw {yaw}, pitch {pitch} rad/s");
        assert!(clear > 0.9, "clear in {clear} of frames past the wall");
        let post = Solid {
            min: Vec3::new(0.8, 0.0, 0.05),
            max: Vec3::new(0.84, 0.4, 0.09),
        };
        let ((yaw, _), _) = run(post);
        assert!(yaw < 1e-3, "a post turned the camera at {yaw} rad/s");
    }
}
