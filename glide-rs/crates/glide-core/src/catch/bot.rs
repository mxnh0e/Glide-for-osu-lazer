//! Catcher bot for osu!catch.
//!
//! Lazer's catcher is moved with keys, not the mouse:
//!   * `Z` / `Left`  move left, `X` / `Right` move right;
//!   * `LeftShift` / mouse-left dashes (twice the walk speed).
//! The catcher walks at 0.5 and dashes at 1.0 playfield units per map
//! millisecond (`Catcher.BASE_WALK_SPEED` / `BASE_DASH_SPEED`).
//!
//! Some jumps are too long for a dash. Lazer then marks the fruit before the
//! jump as a hyper fruit (`CatchBeatmapProcessor.initialiseHyperDash`): catching
//! it while holding a direction key starts a hyper-dash that carries the
//! catcher to the next fruit's x faster than a normal dash (`Catcher.OnNewResult`,
//! `CatcherArea.Update`). The bot simulates these rules exactly:
//!
//!   * the catch range is `Catcher.CalculateCatchWidth(cs)` (half range
//!     `42.7 * (1 - 0.7 * (cs - 5) / 5)` units);
//!   * an object is judged at its start time: it is caught when its x is
//!     within the half range of the catcher's x at that moment;
//!   * fruits and droplets start, continue or end hyper-dashes; tiny droplets
//!     do not change the hyper-dash state;
//!   * the hyper-dash ends when the catcher reaches the target x.
//!
//! The bot aims at the edge of the catch range that is nearest to the next
//! object, so it has a head start for the next jump. The schedule is synced to
//! Tosu's live song clock with the same resync worker the mania bot uses.

pub use crate::bot::BotTiming;
use crate::bot::Playfield;
use crate::catch::osu::{CatchKind, CatchObject, CATCH_WIDTH};
use crate::catch::plan::CatchMark;
use crate::debug;
use crate::input;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

// Set-1 scan codes used by SendInput(KEYEVENTF_SCANCODE).
pub const SC_Z: u16 = 0x2C;
pub const SC_X: u16 = 0x2D;
pub const SC_LSHIFT: u16 = 0x2A;

/// osu! playfield units per map millisecond while walking / dashing.
pub const WALK_SPEED: f64 = 0.5;
pub const DASH_SPEED: f64 = 1.0;
/// Where the catcher sits at the start of a map.
pub const START_X: f64 = CATCH_WIDTH / 2.0;
/// Distance kept from a skipped object. The catch half range is at most 72.6
/// units (CS 0); 78 units clears it for every circle size.
pub const AVOID_DIST: f64 = 78.0;
/// Largest part of the catch half range used as a head start toward the next
/// object when a jump is too long to make from the object's centre. The rest
/// of the half range stays free for timing errors.
const EDGE_FRACTION: f64 = 0.45;
/// Extra head start (playfield units = ms of dash time) added to a jump that
/// needs one, so the bot does not arrive at the edge exactly on time.
const EDGE_SAFETY: f64 = 3.0;
/// How far before the first object the controller starts steering. The
/// catcher starts at the centre; this gives it (dash) time to reach any x.
const LEAD_IN_MS: f64 = 900.0;
/// How long after the last object the controller keeps running.
const LINGER_MS: f64 = 250.0;
/// Control loop tick.
const TICK: Duration = Duration::from_millis(4);
/// Consider the catcher at the target within this many osu! units. One
/// control tick moves the catcher 4-5 units, so a smaller value makes the
/// keys flap left/right around the target every tick.
const ARRIVE_TOL: f64 = 5.0;

// ─────────────────────────── Time helpers ────────────────────────────────────

/// `base` shifted by a signed number of milliseconds.
pub fn shift_ms(base: Instant, ms: f64) -> Instant {
    if !ms.is_finite() {
        return base;
    }
    let d = Duration::from_secs_f64(ms.abs() / 1000.0);
    if ms >= 0.0 {
        base.checked_add(d).unwrap_or(base)
    } else {
        base.checked_sub(d).unwrap_or(base)
    }
}

fn diff_ms(a: Instant, b: Instant) -> f64 {
    if a >= b {
        a.duration_since(b).as_secs_f64() * 1000.0
    } else {
        -b.duration_since(a).as_secs_f64() * 1000.0
    }
}

/// Wall time of the first object computed from a Tosu song-clock sample.
pub fn sync_wall_from_tosu_live(
    live_ms: f64,
    first_note_ms: f64,
    rate: f64,
    received_at: Instant,
    cfg: &BotTiming,
) -> Instant {
    let rate = if rate > 0.0 { rate } else { 1.0 };
    let delta_ms = -((live_ms - first_note_ms) / rate) - cfg.map_delay_compensation_ms;
    shift_ms(received_at, delta_ms)
}

/// Same as [`sync_wall_from_tosu_live`], but the snapshot may be a little
/// stale: the song clock is advanced from `snapshot_received_at` to `now`.
pub fn sync_wall_at(
    live_ms: f64,
    first_note_ms: f64,
    rate: f64,
    snapshot_received_at: Instant,
    now: Instant,
    cfg: &BotTiming,
) -> Instant {
    let rate = if rate > 0.0 { rate } else { 1.0 };
    let age_ms = now.saturating_duration_since(snapshot_received_at).as_secs_f64() * 1000.0 * rate;
    let effective_live = live_ms + age_ms;
    let delta_ms = -((effective_live - first_note_ms) / rate) - cfg.map_delay_compensation_ms;
    shift_ms(now, delta_ms)
}

// ─────────────────────────── Live clock resync ───────────────────────────────

/// Latest gameplay clock reading (map time in ms) reported by Tosu, plus the
/// local instant it arrived. The app writes it on every snapshot; `run_play`
/// reads it to keep the schedule locked to the game clock.
pub struct LiveClock {
    /// (live_ms * 1000, local monotonic us); i64::MIN = no reading.
    inner: std::sync::Mutex<(i64, i64)>,
}

fn mono_base() -> Instant {
    static BASE: OnceLock<Instant> = OnceLock::new();
    *BASE.get_or_init(Instant::now)
}

fn mono_us() -> i64 {
    mono_base().elapsed().as_micros() as i64
}

impl Default for LiveClock {
    fn default() -> Self {
        Self {
            inner: std::sync::Mutex::new((i64::MIN, 0)),
        }
    }
}

impl LiveClock {
    pub fn set(&self, live_ms: f64) {
        self.set_at(live_ms, 0.0);
    }

    /// Store a clock reading that was taken `age_ms` ago.
    pub fn set_at(&self, live_ms: f64, age_ms: f64) {
        if let Ok(mut g) = self.inner.lock() {
            if live_ms.is_finite() {
                let age_us = if age_ms.is_finite() {
                    (age_ms.max(0.0) * 1000.0).round() as i64
                } else {
                    0
                };
                *g = ((live_ms * 1000.0) as i64, mono_us() - age_us);
            } else {
                *g = (i64::MIN, 0);
            }
        }
    }

    pub fn clear(&self) {
        if let Ok(mut g) = self.inner.lock() {
            *g = (i64::MIN, 0);
        }
    }

    /// (live_ms, age_ms) if a fresh reading exists.
    fn fresh(&self, now_us: i64, max_age_us: i64) -> Option<(f64, f64)> {
        let g = self.inner.lock().ok()?;
        let (live, recv) = *g;
        if live == i64::MIN {
            return None;
        }
        let age = now_us - recv;
        if age < -50_000 || age > max_age_us {
            return None;
        }
        Some((live as f64 / 1000.0, age as f64 / 1000.0))
    }
}

/// Global live clock shared by the app (writer) and the running play (reader).
pub fn live_clock() -> &'static LiveClock {
    static CLOCK: OnceLock<LiveClock> = OnceLock::new();
    CLOCK.get_or_init(LiveClock::default)
}

#[inline]
fn shifted(t: Instant, offset_us: i64) -> Instant {
    if offset_us == 0 {
        t
    } else {
        shift_ms(t, offset_us as f64 / 1000.0)
    }
}

/// Sleep until `deadline + shift`. Re-reads the shift every few ms, so a
/// resync during a long wait takes effect at once.
fn sleep_until_shifted(deadline: Instant, shift: &AtomicI64, stop: &AtomicBool) -> bool {
    loop {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        let target = shifted(deadline, shift.load(Ordering::Relaxed));
        let now = Instant::now();
        if now >= target {
            return true;
        }
        let rem = target - now;
        if rem > Duration::from_micros(1500) {
            let chunk = (rem - Duration::from_micros(1500)).min(Duration::from_millis(4));
            std::thread::sleep(chunk);
        } else {
            std::hint::spin_loop();
        }
    }
}

/// Smallest change (µs) of the total shift worth applying.
const RESYNC_MIN_DELTA_US: i64 = 1_500;
/// A reading this far from the previous one (ms) is a clock jump and restarts
/// the average at once.
const RESYNC_JUMP_MS: f64 = 50.0;
/// Span of readings averaged to estimate the clock offset (ms).
const RESYNC_WINDOW_MS: f64 = 4_000.0;
/// Minimum readings in the window before the shift is changed.
const RESYNC_MIN_SAMPLES: usize = 4;
/// Offsets larger than this (ms) mean the song clock jumped or stopped; do
/// not follow them.
const RESYNC_MAX_OFFSET_MS: f64 = 200.0;
/// Largest single shift change (µs).
const RESYNC_MAX_STEP_US: i64 = 30_000;

fn shift_from_mean_offset(cur_us: i64, mean_off_ms: f64, rate: f64, min_delta_us: i64) -> Option<i64> {
    let rate = if rate > 0.0 { rate } else { 1.0 };
    let want = -(mean_off_ms / rate * 1000.0).round() as i64;
    if (want - cur_us).abs() >= min_delta_us {
        Some(want)
    } else {
        None
    }
}

/// Watch the game clock while a play runs and move the schedule shift to keep
/// the offset near zero. Runs until `done` or `stop`.
fn sync_worker(
    sync_wall: Instant,
    first_note_ms: f64,
    rate: f64,
    shift: &AtomicI64,
    done: &AtomicBool,
    stop: &AtomicBool,
) {
    let mut last_recv_us = i64::MIN;
    let mut last_live: Option<f64> = None;
    let mut samples: Vec<(f64, f64)> = Vec::new();
    while !done.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
        let wake = Instant::now() + Duration::from_millis(30);
        loop {
            if done.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed) {
                return;
            }
            let now = Instant::now();
            if now >= wake {
                break;
            }
            std::thread::sleep((wake - now).min(Duration::from_millis(4)));
        }
        let now = Instant::now();
        let now_us = mono_us();
        let Some((live_ms, age_ms)) = live_clock().fresh(now_us, 1_500_000) else {
            continue;
        };
        let age_us = (age_ms * 1000.0).round() as i64;
        let recv_us = now_us - age_us;
        if recv_us == last_recv_us {
            continue;
        }
        last_recv_us = recv_us;
        // A frozen song clock (pause, fail screen, result screen) says
        // nothing about the offset.
        if last_live.is_some_and(|prev| (live_ms - prev).abs() < 0.01) {
            continue;
        }
        last_live = Some(live_ms);
        let recv_at = now - Duration::from_micros(age_us.max(0) as u64);
        let t_ms = diff_ms(recv_at, sync_wall);
        let off_ms = live_ms - (first_note_ms + t_ms * rate);
        samples.retain(|&(t, _)| t_ms - t <= RESYNC_WINDOW_MS && t <= t_ms);
        if let Some(&(_, last_off)) = samples.last() {
            if (off_ms - last_off).abs() > RESYNC_JUMP_MS {
                samples.clear();
            }
        }
        samples.push((t_ms, off_ms));
        // After a clock jump wait for a few readings so one bad sample cannot
        // throw the schedule far off.
        if samples.len() < RESYNC_MIN_SAMPLES {
            continue;
        }
        let mean_off = samples.iter().map(|&(_, o)| o).sum::<f64>() / samples.len() as f64;
        if mean_off.abs() > RESYNC_MAX_OFFSET_MS {
            continue;
        }
        let cur = shift.load(Ordering::Relaxed);
        if let Some(new) = shift_from_mean_offset(cur, mean_off, rate, RESYNC_MIN_DELTA_US) {
            if (new - cur).abs() > RESYNC_MAX_STEP_US {
                continue;
            }
            shift.store(new, Ordering::Relaxed);
            // Log larger corrections only; small ones happen every few seconds.
            if (new - cur).abs() >= 5_000 {
                debug::log(format!(
                    "catch resync: live={live_ms:.0} mean_off={mean_off:+.1} ms n={} -> shift {:+.1} ms",
                    samples.len(),
                    new as f64 / 1000.0
                ));
            }
        }
    }
}

/// Current schedule map time (ms) for a wall instant, with the resync shift.
fn map_now(
    now: Instant,
    sync_wall: Instant,
    first_note_ms: f64,
    rate: f64,
    shift_us: i64,
) -> f64 {
    let wall_ms = diff_ms(now, sync_wall) - shift_us as f64 / 1000.0;
    first_note_ms + wall_ms * rate
}

// ─────────────────────────── Catch geometry ──────────────────────────────────

/// Half of the horizontal catch range in playfield units for circle size `cs`.
///
/// Lazer: `Catcher.CalculateCatchWidth(cs) = BASE_SIZE * scale * 0.8` with
/// `scale = 1 - 0.7 * (cs - 5) / 5` (`BASE_SIZE = 106.75`,
/// `ALLOWED_CATCH_RANGE = 0.8`), so the half range is `42.7 * scale`.
pub fn catch_half_width(cs: f64) -> f64 {
    let cs = if cs.is_finite() { cs } else { 5.0 };
    let factor = (1.0 - 0.7 * (cs - 5.0) / 5.0).clamp(0.02, 2.0);
    42.7 * factor
}

/// Index of the hyper-dash target of every object (`None` when the object is
/// not a hyper fruit). This is lazer's
/// `CatchBeatmapProcessor.initialiseHyperDash`: only fruits and droplets (not
/// tiny droplets) take part, and a pair is a hyper-dash when the gap is larger
/// than a dash can cover.
pub fn hyper_targets(objects: &[CatchObject], cs: f64) -> Vec<Option<usize>> {
    // The hyper-dash check uses the full catcher size without the catch
    // margins (osu!stable parity), which is half range / 0.8.
    let half_full = catch_half_width(cs) / 0.8;
    let palpable: Vec<usize> = objects
        .iter()
        .enumerate()
        .filter(|(_, o)| o.kind != CatchKind::TinyDroplet)
        .map(|(i, _)| i)
        .collect();
    let mut out = vec![None; objects.len()];
    let mut last_dir = 0i32;
    let mut last_excess = half_full;
    for pair in palpable.windows(2) {
        let (ci, ni) = (pair[0], pair[1]);
        let cur = &objects[ci];
        let next = &objects[ni];
        let this_dir = if next.x > cur.x { 1 } else { -1 };
        // 1/4th of a frame of grace time, taken from osu!stable.
        let time_to_next = next.time_ms as f64 - cur.time_ms as f64 - 1000.0 / 60.0 / 4.0;
        let dist_to_next = (next.x - cur.x).abs()
            - if last_dir == this_dir {
                last_excess
            } else {
                half_full
            };
        let dist_to_hyper = time_to_next * DASH_SPEED - dist_to_next;
        if dist_to_hyper < 0.0 {
            out[ci] = Some(ni);
            last_excess = half_full;
        } else {
            last_excess = dist_to_hyper.clamp(0.0, half_full);
        }
        last_dir = this_dir;
    }
    out
}

// ─────────────────────────── Waypoints ───────────────────────────────────────

/// One steering target: reach x `aim_x` at map time `time_ms`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Waypoint {
    pub time_ms: f64,
    /// The object's x (for a skipped object: the x to stay away from).
    pub x: f64,
    /// Where the catcher should be at `time_ms`.
    pub aim_x: f64,
    /// True for a real object to catch, false for a miss-avoidance point.
    pub target: bool,
    /// Index into the `CatchObject` list.
    pub obj_index: usize,
}

/// Build the waypoint list for the bot: exactly one waypoint per object, in
/// the object order (`waypoints[i].obj_index == i`).
///
/// A caught fruit or droplet waits at the edge of its catch range that is
/// nearest to the next object to catch. Tiny droplets keep their exact x (the
/// real x of a tiny droplet has a small random offset in lazer). A skipped
/// object becomes an avoidance point, on the side of the next object to catch.
pub fn build_waypoints(objects: &[CatchObject], plan: Option<&[CatchMark]>, cs: f64) -> Vec<Waypoint> {
    let half = catch_half_width(cs);
    let edge_max = (half * EDGE_FRACTION).max(0.0);
    let hyper = hyper_targets(objects, cs);
    let mark_of = |i: usize| -> CatchMark {
        plan.and_then(|p| p.get(i).copied()).unwrap_or(CatchMark::Play)
    };
    let n = objects.len();
    // Signed offset from each object's centre toward its aim point. A fruit
    // or droplet stays on its centre unless the jump to the next object to
    // catch is too long to make from the centre (a dash covers `dt + half`
    // units in the time between the two). Computed backwards, so the offset
    // of object j is known when the offset of object i is chosen. Hyper
    // fruits, tiny droplets and skipped objects keep offset 0.
    let mut off = vec![0.0f64; n];
    for i in (0..n).rev() {
        if mark_of(i) != CatchMark::Play
            || objects[i].kind == CatchKind::TinyDroplet
            || hyper[i].is_some()
        {
            continue;
        }
        let Some(j) = (i + 1..n).find(|&j| mark_of(j) == CatchMark::Play) else {
            continue;
        };
        let xi = objects[i].x.clamp(0.0, CATCH_WIDTH);
        let target = objects[j].x.clamp(0.0, CATCH_WIDTH) + off[j];
        let dt = (objects[j].time_ms - objects[i].time_ms) as f64;
        let need = (target - xi).abs() - dt + EDGE_SAFETY;
        if need > 0.0 {
            let e = need.min(edge_max);
            off[i] = if target >= xi { e } else { -e };
        }
    }
    let mut out: Vec<Waypoint> = Vec::with_capacity(objects.len());
    for (i, o) in objects.iter().enumerate() {
        let t = o.time_ms as f64;
        let x = o.x.clamp(0.0, CATCH_WIDTH);
        match mark_of(i) {
            CatchMark::Play => {
                let aim = (x + off[i]).clamp(0.0, CATCH_WIDTH);
                out.push(Waypoint {
                    time_ms: t,
                    x,
                    aim_x: aim,
                    target: true,
                    obj_index: i,
                });
            }
            CatchMark::SkipMiss | CatchMark::SkipTiny => {
                let avoid_dist = AVOID_DIST.max(half + 20.0);
                let next_x = (i + 1..n)
                    .find(|&j| mark_of(j) == CatchMark::Play)
                    .map(|j| (objects[j].x.clamp(0.0, CATCH_WIDTH) + off[j]).clamp(0.0, CATCH_WIDTH))
                    .unwrap_or(START_X);
                let mut dir = if next_x >= x { 1.0 } else { -1.0 };
                let mut avoid = x + dir * avoid_dist;
                if avoid < 0.0 || avoid > CATCH_WIDTH {
                    dir = -dir;
                    avoid = x + dir * avoid_dist;
                }
                let avoid = avoid.clamp(0.0, CATCH_WIDTH);
                out.push(Waypoint {
                    time_ms: t,
                    x: avoid,
                    aim_x: avoid,
                    target: false,
                    obj_index: i,
                });
            }
        }
    }
    out
}

// ─────────────────────────── Catch simulation ────────────────────────────────

/// Active hyper-dash: while a direction key is held the catcher moves at
/// `modifier` times the dash speed; the dash ends when the catcher reaches
/// `target_x` or when the next fruit or droplet is judged.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HyperDash {
    /// Direction of the hyper-dash (+1 right, -1 left).
    pub dir: f64,
    pub modifier: f64,
    pub target_x: f64,
    /// Object index of the hyper-dash target.
    pub target_obj: usize,
}

/// Everything the simulation needs: the objects, one waypoint per object, the
/// hyper-dash map and the catch half range.
pub struct SimCtx<'a> {
    pub objects: &'a [CatchObject],
    pub waypoints: &'a [Waypoint],
    pub hyper: &'a [Option<usize>],
    pub half: f64,
}

/// State of the simulated lazer catcher: position, held keys, hyper-dash and
/// progress through the objects.
#[derive(Clone, Debug)]
pub struct CatcherSim {
    pub x: f64,
    pub hyper: Option<HyperDash>,
    pub left: bool,
    pub right: bool,
    pub dash: bool,
    /// Index of the first object that has not been judged yet. This is also
    /// the waypoint to aim at (`waypoints[judged]`).
    pub judged: usize,
    /// Waypoints that should be caught but were outside the catch range at
    /// their time.
    pub missed: usize,
    /// Map time of the simulated state.
    pub t: f64,
}

impl CatcherSim {
    /// Start at map time `t0` on the centre of the playfield. When `t0` is
    /// already inside the map (Q pressed mid-play), everything before `t0` is
    /// skipped and the catcher is assumed to be at the last passed object.
    pub fn new(t0: f64, ctx: &SimCtx) -> Self {
        let mut s = Self {
            x: START_X,
            hyper: None,
            left: false,
            right: false,
            dash: false,
            judged: 0,
            missed: 0,
            t: t0,
        };
        while s.judged < ctx.objects.len() && ctx.objects[s.judged].time_ms as f64 <= t0 {
            s.judged += 1;
        }
        if s.judged > 0 {
            s.x = ctx.waypoints[s.judged - 1].x.clamp(0.0, CATCH_WIDTH);
        }
        s
    }

    /// Decide the keys for the current state.
    pub fn decide(&mut self, ctx: &SimCtx) {
        let (mut left, mut right) = (false, false);
        if let Some(h) = self.hyper {
            // Hyper-dash: the speed applies only while a direction key is
            // held. Go to the target when it should be caught, away from it
            // when the plan skips it.
            let catch_target = ctx
                .waypoints
                .get(h.target_obj)
                .map(|w| w.target)
                .unwrap_or(true);
            let d = if catch_target {
                h.target_x - self.x
            } else {
                self.x - h.target_x
            };
            if d > 0.5 {
                right = true;
            } else if d < -0.5 {
                left = true;
            }
        } else if let Some(wp) = ctx.waypoints.get(self.judged) {
            let d = wp.aim_x - self.x;
            if d > ARRIVE_TOL {
                right = true;
            } else if d < -ARRIVE_TOL {
                left = true;
            }
        }
        self.left = left;
        self.right = right;
        self.dash = left || right;
    }

    /// Move the catcher for `dt_ms` of map time with the held keys.
    fn move_by(&mut self, dt_ms: f64) {
        let dir = if self.right {
            1.0
        } else if self.left {
            -1.0
        } else {
            0.0
        };
        let mut rem = dt_ms.max(0.0);
        if dir == 0.0 || rem <= 0.0 {
            return;
        }
        let base = if self.dash { DASH_SPEED } else { WALK_SPEED };
        while rem > 1e-9 {
            let Some(h) = self.hyper else {
                self.x = (self.x + dir * base * rem).clamp(0.0, CATCH_WIDTH);
                return;
            };
            // Lazer snaps the catcher to the target and ends the dash once it
            // reaches (or passes) the target position.
            if (h.dir > 0.0 && self.x >= h.target_x) || (h.dir < 0.0 && self.x <= h.target_x) {
                self.x = h.target_x;
                self.hyper = None;
                continue;
            }
            let speed = base * h.modifier;
            if dir * h.dir > 0.0 {
                let need = (h.target_x - self.x).abs();
                let to_cross = need / speed;
                if to_cross <= rem {
                    self.x = h.target_x;
                    self.hyper = None;
                    rem -= to_cross;
                    continue;
                }
            }
            self.x = (self.x + dir * speed * rem).clamp(0.0, CATCH_WIDTH);
            return;
        }
    }

    /// Judge every object whose time has come, with the mode's hyper-dash
    /// rules (`Catcher.OnNewResult`).
    fn judge(&mut self, ctx: &SimCtx) {
        while self.judged < ctx.objects.len() && ctx.objects[self.judged].time_ms as f64 <= self.t {
            let i = self.judged;
            let o = &ctx.objects[i];
            let hit = (o.x - self.x).abs() <= ctx.half;
            if !hit && ctx.waypoints[i].target {
                self.missed += 1;
            }
            // Tiny droplets do not change the hyper-dash state.
            if o.kind != CatchKind::TinyDroplet {
                self.hyper = None;
                if hit {
                    if let Some(ti) = ctx.hyper[i] {
                        let tgt = &ctx.objects[ti];
                        let dtime = tgt.time_ms as f64 - o.time_ms as f64;
                        let pdx = tgt.x - self.x;
                        let vel = pdx / (dtime - 1000.0 / 60.0).max(1.0);
                        let modifier = vel.abs();
                        if modifier > 1.0 && self.x != tgt.x {
                            self.hyper = Some(HyperDash {
                                dir: pdx.signum(),
                                modifier,
                                target_x: tgt.x,
                                target_obj: ti,
                            });
                        }
                    }
                }
            }
            self.judged += 1;
        }
    }

    /// Advance the simulated catcher from `self.t` to `target_t`, judging every
    /// object at its exact time on the way (a hyper-dash may start in the
    /// middle of the step and change the speed for the rest of it).
    pub fn advance_to(&mut self, target_t: f64, ctx: &SimCtx) {
        if target_t <= self.t {
            self.judge(ctx);
            return;
        }
        loop {
            let next_obj_t = ctx.objects.get(self.judged).map(|o| o.time_ms as f64);
            let step_to = match next_obj_t {
                Some(ot) if ot <= target_t => ot.max(self.t),
                _ => target_t,
            };
            let dt = (step_to - self.t).max(0.0);
            self.move_by(dt);
            self.t = step_to;
            self.judge(ctx);
            if step_to >= target_t - 1e-9 {
                break;
            }
        }
        self.t = self.t.max(target_t);
        self.judge(ctx);
    }
}

// ─────────────────────────── Playback ────────────────────────────────────────

/// Parameters for one catch play run.
pub struct PlayParams {
    /// Wall instant of the first object (map time `first_note_ms`).
    pub sync_wall: Instant,
    pub first_note_ms: f64,
    pub rate: f64,
    /// Circle size of the map with the play's mods applied (Tosu's converted
    /// CS). The catch range and the hyper-dash map depend on it.
    pub cs: f64,
    /// Optional per-object plan (None = catch everything).
    pub plan: Option<Vec<CatchMark>>,
    pub timing: BotTiming,
}

struct KeyState {
    left: bool,
    right: bool,
    dash: bool,
}

impl KeyState {
    fn new() -> Self {
        Self {
            left: false,
            right: false,
            dash: false,
        }
    }

    fn apply(&mut self, want_left: bool, want_right: bool, want_dash: bool) {
        if want_left != self.left {
            if want_left {
                input::key_down(SC_Z);
            } else {
                input::key_up(SC_Z);
            }
            self.left = want_left;
        }
        if want_right != self.right {
            if want_right {
                input::key_down(SC_X);
            } else {
                input::key_up(SC_X);
            }
            self.right = want_right;
        }
        if want_dash != self.dash {
            if want_dash {
                input::key_down(SC_LSHIFT);
            } else {
                input::key_up(SC_LSHIFT);
            }
            self.dash = want_dash;
        }
    }

    fn release_all(&mut self) {
        self.apply(false, false, false);
    }
}

/// Play a catch map: steer the catcher through the waypoints with Z / X and
/// shift, following the live song clock. Returns when the schedule ends or
/// `stop` is set.
pub fn run_play(objects: Arc<Vec<CatchObject>>, params: PlayParams, stop: Arc<AtomicBool>) {
    input::ensure_timer_resolution();
    let rate = if params.rate > 0.0 && params.rate.is_finite() {
        params.rate
    } else {
        1.0
    };
    let cs = if params.cs.is_finite() && params.cs > 0.0 {
        params.cs
    } else {
        5.0
    };
    let hyper = hyper_targets(&objects, cs);
    let waypoints = build_waypoints(&objects, params.plan.as_deref(), cs);
    debug::log(format!(
        "catch run_play: start objects={} waypoints={} rate={rate} first_note={:.1} cs={cs:.2} half_catch={:.1} hyper={} plan={}",
        objects.len(),
        waypoints.len(),
        params.first_note_ms,
        catch_half_width(cs),
        hyper.iter().filter(|h| h.is_some()).count(),
        params.plan.is_some()
    ));
    if waypoints.is_empty() {
        return;
    }

    let shift = Arc::new(AtomicI64::new(0));
    let done = Arc::new(AtomicBool::new(false));
    let sync_handle = {
        let shift = Arc::clone(&shift);
        let done = Arc::clone(&done);
        let stop = Arc::clone(&stop);
        let (sync_wall, first_note_ms) = (params.sync_wall, params.first_note_ms);
        std::thread::Builder::new()
            .name("glide-catch-resync".to_owned())
            .spawn(move || sync_worker(sync_wall, first_note_ms, rate, &shift, &done, &stop))
            .ok()
    };

    play_controller(&objects, &waypoints, &hyper, cs, &params, rate, &shift, &stop);

    done.store(true, Ordering::Relaxed);
    if let Some(h) = sync_handle {
        let _ = h.join();
    }
    debug::log("catch run_play: finished");
}

/// The steering loop. Split out so the timing math is testable.
fn play_controller(
    objects: &[CatchObject],
    waypoints: &[Waypoint],
    hyper: &[Option<usize>],
    cs: f64,
    params: &PlayParams,
    rate: f64,
    shift: &AtomicI64,
    stop: &AtomicBool,
) {
    let first = waypoints[0].time_ms;
    let last = waypoints.last().map(|w| w.time_ms).unwrap_or(first);
    // Start steering LEAD_IN_MS before the first object; the catcher starts
    // in the centre and may need the whole width to reach the first target.
    let start_ms = first - LEAD_IN_MS;
    let start_wall = shift_ms(params.sync_wall, (start_ms - params.first_note_ms) / rate);
    if !sleep_until_shifted(start_wall, shift, stop) {
        return;
    }

    // The mouse is not used by the lazer catcher; make sure no stray key state
    // from an older version (mouse position) matters. Keys only.
    let _playfield = Playfield::from_timing(&params.timing);
    let ctx = SimCtx {
        objects,
        waypoints,
        hyper,
        half: catch_half_width(cs),
    };
    let mut keys = KeyState::new();
    let t0 = map_now(
        Instant::now(),
        params.sync_wall,
        params.first_note_ms,
        rate,
        shift.load(Ordering::Relaxed),
    );
    let mut sim = CatcherSim::new(t0, &ctx);
    let mut last_log = Instant::now() - Duration::from_secs(1);
    let mut logged = 0usize;

    // Keys for the state at t0. They are applied before the first wait so
    // that they act over exactly the interval the sim advances with them.
    sim.decide(&ctx);
    keys.apply(sim.left, sim.right, sim.dash);

    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(TICK);
        if stop.load(Ordering::Relaxed) {
            break;
        }
        // 1. Advance the simulated catcher to the current map time with the
        //    keys that were held since the last pass. Objects are judged at
        //    their exact time; a hyper-dash starts or ends inside the step
        //    when an object is judged.
        let now = Instant::now();
        let t = map_now(
            now,
            params.sync_wall,
            params.first_note_ms,
            rate,
            shift.load(Ordering::Relaxed),
        );
        sim.advance_to(t, &ctx);

        if debug::enabled() && now.saturating_duration_since(last_log) >= Duration::from_millis(100) && logged < 1200 {
            last_log = now;
            logged += 1;
            let aim = waypoints.get(sim.judged).map(|w| w.aim_x).unwrap_or(sim.x);
            debug::log(format!(
                "catch ctl: t={t:.0} x={:.1} wp={} aim={:.1} keys={}{} dash={} hyper={} missed={}",
                sim.x,
                sim.judged,
                aim,
                if sim.left { "L" } else { "-" },
                if sim.right { "R" } else { "-" },
                sim.dash,
                sim.hyper
                    .map(|h| format!("{:.2}x->{:.1}", h.modifier, h.target_x))
                    .unwrap_or_else(|| "-".to_owned()),
                sim.missed
            ));
        }

        if sim.judged >= waypoints.len() || t > last + LINGER_MS {
            break;
        }
        // 2. Keys for the state at t; they act over the next tick interval.
        sim.decide(&ctx);
        keys.apply(sim.left, sim.right, sim.dash);
    }
    keys.release_all();
    let _ = logged;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catch::osu::CatchKind;

    fn obj(t: i64, x: f64, kind: CatchKind) -> CatchObject {
        CatchObject {
            time_ms: t,
            x,
            kind,
        }
    }

    /// Run the simulated catcher over `objects` from `start_ms`, ticking every
    /// 4 ms like the real controller, and return the final state.
    fn simulate(objects: &[CatchObject], cs: f64, start_ms: f64) -> CatcherSim {
        let hyper = hyper_targets(objects, cs);
        let wps = build_waypoints(objects, None, cs);
        let ctx = SimCtx {
            objects,
            waypoints: &wps,
            hyper: &hyper,
            half: catch_half_width(cs),
        };
        let end = objects.last().map(|o| o.time_ms as f64).unwrap_or(0.0) + 100.0;
        let mut sim = CatcherSim::new(start_ms, &ctx);
        loop {
            sim.decide(&ctx);
            let next = (sim.t + 4.0).min(end);
            sim.advance_to(next, &ctx);
            if next >= end {
                break;
            }
        }
        sim
    }

    #[test]
    fn waypoints_follow_objects_in_time_order() {
        let objects = vec![
            obj(1000, 100.0, CatchKind::Fruit),
            obj(1100, 300.0, CatchKind::Droplet),
            obj(1200, 50.0, CatchKind::TinyDroplet),
        ];
        let wps = build_waypoints(&objects, None, 5.0);
        assert_eq!(wps.len(), 3);
        assert_eq!(wps[0].x, 100.0);
        assert_eq!(wps[1].x, 300.0);
        assert_eq!(wps[2].x, 50.0);
        assert!(wps.iter().all(|w| w.target));
        assert!(wps.iter().enumerate().all(|(i, w)| w.obj_index == i));
        // The fruit is a hyper fruit (200 units in 100 ms), so it aims at its
        // centre. The droplet aims toward the next object only when the jump
        // needs a head start (capped at EDGE_FRACTION of the half range); the
        // tiny droplet aims at its exact x.
        let cap = catch_half_width(5.0) * EDGE_FRACTION;
        assert_eq!(wps[0].aim_x, 100.0);
        assert!((wps[1].aim_x - (300.0 - cap)).abs() < 1e-9);
        assert_eq!(wps[2].aim_x, 50.0);
    }

    #[test]
    fn aims_at_the_centre_when_no_head_start_is_needed() {
        let objects = vec![
            obj(1000, 100.0, CatchKind::Fruit),
            obj(1170, 150.0, CatchKind::Fruit),
            obj(1340, 250.0, CatchKind::Fruit),
        ];
        let wps = build_waypoints(&objects, None, 4.0);
        assert_eq!(wps[0].aim_x, 100.0);
        assert_eq!(wps[1].aim_x, 150.0);
        assert_eq!(wps[2].aim_x, 250.0);
    }

    #[test]
    fn aims_at_the_needed_edge_for_a_long_jump() {
        // 200 units in 170 ms at cs 4 needs a head start, capped at
        // EDGE_FRACTION of the half range.
        let objects = vec![
            obj(1000, 100.0, CatchKind::Fruit),
            obj(1170, 300.0, CatchKind::Fruit),
        ];
        let wps = build_waypoints(&objects, None, 4.0);
        let cap = catch_half_width(4.0) * EDGE_FRACTION;
        assert!((wps[0].aim_x - (100.0 + cap)).abs() < 1e-9);
        assert_eq!(wps[1].aim_x, 300.0);
        // A short jump keeps the centre aim.
        let near = vec![
            obj(1000, 100.0, CatchKind::Fruit),
            obj(1170, 250.0, CatchKind::Fruit),
        ];
        assert_eq!(build_waypoints(&near, None, 4.0)[0].aim_x, 100.0);
    }

    #[test]
    fn skipped_objects_become_avoidance_points() {
        let objects = vec![
            obj(1000, 100.0, CatchKind::Fruit),
            obj(1500, 250.0, CatchKind::Fruit),
            obj(2000, 400.0, CatchKind::Fruit),
        ];
        let plan = vec![
            CatchMark::Play,
            CatchMark::SkipMiss,
            CatchMark::Play,
        ];
        let wps = build_waypoints(&objects, Some(&plan), 5.0);
        assert_eq!(wps.len(), 3);
        assert!(!wps[1].target);
        // Far enough from the skipped object for every circle size.
        assert!((wps[1].aim_x - 250.0).abs() >= 78.0 - 0.01);
        // Avoidance is toward the next real target.
        assert!(wps[1].aim_x > 250.0);
    }

    #[test]
    fn waypoints_clamp_to_playfield() {
        let objects = vec![obj(1000, 0.0, CatchKind::TinyDroplet)];
        let plan = vec![CatchMark::SkipTiny];
        let wps = build_waypoints(&objects, Some(&plan), 5.0);
        assert_eq!(wps.len(), 1);
        assert!((0.0..=CATCH_WIDTH).contains(&wps[0].aim_x));
        assert!(!wps[0].target);
    }

    #[test]
    fn catch_half_width_matches_lazer() {
        // 42.7 * (1 - 0.7 * (cs - 5) / 5)
        assert!((catch_half_width(5.0) - 42.7).abs() < 1e-9);
        assert!((catch_half_width(4.0) - 48.678).abs() < 1e-9);
        assert!((catch_half_width(0.0) - 72.59).abs() < 1e-9);
        assert!((catch_half_width(8.0) - 24.766).abs() < 1e-9);
    }

    #[test]
    fn hyper_targets_follow_the_lazer_rule() {
        // 300 units in 170 ms is too far for a dash -> hyper fruit.
        let objects = vec![
            obj(1000, 100.0, CatchKind::Fruit),
            obj(1170, 400.0, CatchKind::Fruit),
            obj(1340, 410.0, CatchKind::Fruit),
        ];
        let h = hyper_targets(&objects, 4.0);
        assert_eq!(h[0], Some(1));
        assert_eq!(h[1], None);
        assert_eq!(h[2], None);
        // 150 units in 170 ms is a normal dash jump.
        let near = vec![
            obj(1000, 100.0, CatchKind::Fruit),
            obj(1170, 250.0, CatchKind::Fruit),
        ];
        assert_eq!(hyper_targets(&near, 4.0), vec![None, None]);
        // Tiny droplets are not part of the hyper-dash pairs.
        let with_tiny = vec![
            obj(1000, 100.0, CatchKind::Fruit),
            obj(1050, 90.0, CatchKind::TinyDroplet),
            obj(1170, 400.0, CatchKind::Fruit),
        ];
        let h = hyper_targets(&with_tiny, 4.0);
        assert_eq!(h[0], Some(2));
        assert_eq!(h[1], None);
    }

    #[test]
    fn sim_catches_a_hyper_jump() {
        // 231 units in 170 ms: impossible without the hyper-dash (cs 4).
        let objects = vec![
            obj(1000, 333.0, CatchKind::Fruit),
            obj(1170, 102.0, CatchKind::Fruit),
            obj(1340, 102.0, CatchKind::Fruit),
        ];
        let sim = simulate(&objects, 4.0, 1000.0 - LEAD_IN_MS);
        assert_eq!(sim.missed, 0, "sim x at end {:.1}", sim.x);
        assert_eq!(sim.judged, 3);
    }

    #[test]
    fn sim_catches_a_dash_jump_at_the_range_edge() {
        // 200 units in 170 ms: only possible by waiting at the edge of the
        // first fruit's catch range (cs 4, half range 48.7).
        let objects = vec![
            obj(1000, 100.0, CatchKind::Fruit),
            obj(1170, 300.0, CatchKind::Fruit),
        ];
        let sim = simulate(&objects, 4.0, 1000.0 - LEAD_IN_MS);
        assert_eq!(sim.missed, 0);
        // The same jump with cs 8 (half range 24.8) is a hyper-dash.
        let h = hyper_targets(&objects, 8.0);
        let _ = h;
        let sim = simulate(&objects, 8.0, 1000.0 - LEAD_IN_MS);
        assert_eq!(sim.missed, 0);
    }

    #[test]
    fn sim_catches_slider_tinies() {
        // A slider-like stream: fruit, tinies, droplet, fruit.
        let objects = vec![
            obj(1000, 200.0, CatchKind::Fruit),
            obj(1100, 240.0, CatchKind::TinyDroplet),
            obj(1200, 280.0, CatchKind::TinyDroplet),
            obj(1300, 320.0, CatchKind::Droplet),
            obj(1400, 360.0, CatchKind::Fruit),
        ];
        let sim = simulate(&objects, 4.0, 1000.0 - LEAD_IN_MS);
        assert_eq!(sim.missed, 0);
    }

    #[test]
    fn sim_skips_a_planned_miss() {
        let objects = vec![
            obj(1000, 100.0, CatchKind::Fruit),
            obj(1500, 250.0, CatchKind::Fruit),
            obj(2000, 400.0, CatchKind::Fruit),
        ];
        let hyper = hyper_targets(&objects, 5.0);
        let plan = vec![CatchMark::Play, CatchMark::SkipMiss, CatchMark::Play];
        let wps = build_waypoints(&objects, Some(&plan), 5.0);
        let ctx = SimCtx {
            objects: &objects,
            waypoints: &wps,
            hyper: &hyper,
            half: catch_half_width(5.0),
        };
        let mut sim = CatcherSim::new(100.0, &ctx);
        for _ in 0..700 {
            sim.decide(&ctx);
            sim.advance_to(sim.t + 4.0, &ctx);
        }
        // Only the two played fruits are missed-free; sim.missed counts only
        // objects that should be caught.
        assert_eq!(sim.missed, 0);
        assert_eq!(sim.judged, 3);
    }

    #[test]
    fn map_time_uses_shift() {
        let t0 = Instant::now();
        let sync = t0;
        let now = t0 + Duration::from_millis(1000);
        // 1000 ms wall at rate 1 -> map time 500 + 1000 = 1500.
        assert!((map_now(now, sync, 500.0, 1.0, 0) - 1500.0).abs() < 1e-6);
        // A positive shift (schedule late, game behind) means less map time.
        assert!((map_now(now, sync, 500.0, 1.0, 100_000) - 1400.0).abs() < 1e-6);
        // Rate 1.5 makes map time advance 1.5x as fast.
        assert!((map_now(now, sync, 500.0, 1.5, 0) - 2000.0).abs() < 1e-6);
    }

    #[test]
    fn shift_from_mean_offset_moves_the_right_way() {
        // Game clock 20 ms ahead -> deadlines move 20 ms earlier (negative).
        assert_eq!(shift_from_mean_offset(0, 20.0, 1.0, 100), Some(-20_000));
        // Tiny differences are ignored.
        assert_eq!(shift_from_mean_offset(0, 0.5, 1.0, 1_500), None);
        // At 1.5x rate the real-time shift is scaled down.
        assert_eq!(shift_from_mean_offset(0, 30.0, 1.5, 100), Some(-20_000));
    }
}
