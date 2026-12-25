//! Bot engine: turns a beatmap (+ optional per-object judgement plan) into a
//! wall-clock schedule of cursor moves and key taps, then plays it back with
//! SendInput.
//!
//! The movement/tap heuristics are a faithful port of the original Glide
//! engine (`mainV1.py`, "v2 exact" architecture). The imperfect mode is gone:
//! the bot either plays a perfect run (every judgement Great) or exactly the
//! target counts planned by [`crate::plan::build_plan`].
//!
//! Target mode notes (osu!lazer `StartTimeOrderedHitPolicy`):
//!   * Only hit circles block future circles ("note lock"). A tap earlier
//!     than an unjudged earlier circle's start time is ignored, so taps that
//!     would land before the previous *missed* circle switch to the late side
//!     of the hit window.
//!   * Taps at or after the object's start time are always accepted, so Ok /
//!     Meh judgements are produced by tapping at the midpoint of the matching
//!     hit window (early side preferred so the cursor is already on target).
//!   * The key worker presses and releases one key at a time. An early Ok /
//!     Meh tap is only used when the previous key is already released;
//!     otherwise the tap moves to the late side. Ok / Meh are only placed on
//!     objects with room for one of the two (see [`can_place_off`]), so taps
//!     never fire late and the requested counts stay exact.

use crate::debug;
use crate::input;
use crate::osu::{sample_curve_by_arclength, HitObject, OSU_H, OSU_W};
use crate::plan::Judgement;
use crate::pp::HitWindow;
use crate::rng::SplitMix64;
use std::f64::consts::{PI, TAU};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const OSU_OOB_MARGIN: f64 = 96.0;
const ARCLENGTH_EPSILON: f64 = 1e-3;
const DEFAULT_CIRCLE_HOLD_MS: f64 = 20.0;

// ─────────────────────────── Timing config ───────────────────────────────────

/// All tunables from the original Glide config block. Defaults are the
/// shipped values of Glide v1.3.0 (minus the removed imperfect mode).
#[derive(Clone, Debug)]
pub struct BotTiming {
    // Timing
    pub game_offset_ms: f64,
    pub hit_bias_ms: f64,
    pub map_delay_compensation_ms: f64,
    // Auto-start
    pub auto_start: bool,
    pub auto_start_min_live_ms: f64,
    /// Auto-start only claims a play this close to the map's beginning.
    pub auto_start_max_live_ms: f64,
    // Display / playfield
    pub screen_w: f64,
    pub screen_h: f64,
    pub pf_height_pct: f64,
    pub pf_top_pct: f64,
    pub pf_y_offset: f64,
    // Arc / movement
    pub arc_mode: bool,
    pub arc_amplitude: f64,
    pub arc_stream_thresh_px: f64,
    // Spinner
    pub spinner_rpm: f64,
    pub spinner_radius: f64,
    // Fast-jump tweaks
    pub fast_jump_threshold_ms: f64,
    pub max_jump_speed_px_ms: f64,
    // Human-like tapping / movement
    pub human_move: bool,
    /// Toggle: curved, eased, speed-capped cursor movement (no straight
    /// lines, no teleports). Off keeps the original engine path.
    pub human_like: bool,
    pub human_tap: bool,
    pub tap_sigma_ms: f64,
    pub tap_early_bias_ms: f64,
    pub tap_max_jitter_ms: f64,
    pub tap_hold_mean_ms: f64,
    pub tap_hold_sigma_ms: f64,
    pub tap_hold_min_ms: f64,
    pub tap_hold_max_ms: f64,
    pub tap_same_key_chance: f64,
    pub tap_hold_needs_gap_ms: f64,
    // Cursor movement
    pub move_tremor_px: f64,
    pub move_frame_ms: f64,
    // Click keys (scancodes): z, x
    pub click_scancodes: [u16; 2],
}

impl Default for BotTiming {
    fn default() -> Self {
        Self {
            game_offset_ms: 0.0,
            hit_bias_ms: 0.0,
            map_delay_compensation_ms: 16.0,
            auto_start: true,
            auto_start_min_live_ms: 5.0,
            auto_start_max_live_ms: 5000.0,
            screen_w: 1920.0,
            screen_h: 1080.0,
            pf_height_pct: 0.80,
            pf_top_pct: 0.095,
            pf_y_offset: 15.0,
            arc_mode: true,
            arc_amplitude: 12.0,
            arc_stream_thresh_px: 100.0,
            spinner_rpm: 390.0,
            spinner_radius: 110.0,
            fast_jump_threshold_ms: 50.0,
            max_jump_speed_px_ms: 15.0,
            human_move: true,
            human_like: false,
            human_tap: true,
            tap_sigma_ms: 1.5,
            tap_early_bias_ms: -1.0,
            tap_max_jitter_ms: 4.0,
            tap_hold_mean_ms: 52.0,
            tap_hold_sigma_ms: 11.0,
            tap_hold_min_ms: 28.0,
            tap_hold_max_ms: 85.0,
            tap_same_key_chance: 0.06,
            tap_hold_needs_gap_ms: 120.0,
            move_tremor_px: 0.45,
            move_frame_ms: 4.0,
            click_scancodes: [input::SC_Z, input::SC_X],
        }
    }
}

// ─────────────────────────── Playfield mapping ───────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Playfield {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

impl Playfield {
    pub fn new(
        screen_w: f64,
        screen_h: f64,
        height_pct: f64,
        top_pct: f64,
        y_offset: f64,
    ) -> Self {
        let h = screen_h * height_pct;
        let w = h * (OSU_W / OSU_H);
        let l = (screen_w - w) / 2.0;
        let t = screen_h * top_pct + y_offset;
        Self {
            left: l,
            top: t,
            width: w,
            height: h,
        }
    }

    pub fn from_timing(cfg: &BotTiming) -> Self {
        Self::new(
            cfg.screen_w,
            cfg.screen_h,
            cfg.pf_height_pct,
            cfg.pf_top_pct,
            cfg.pf_y_offset,
        )
    }

    /// osu! playfield coordinates (0..512, 0..384) -> screen pixels.
    pub fn osu_to_screen(&self, ox: f64, oy: f64) -> (f64, f64) {
        let ox = ox.clamp(-OSU_OOB_MARGIN, OSU_W + OSU_OOB_MARGIN);
        let oy = oy.clamp(-OSU_OOB_MARGIN, OSU_H + OSU_OOB_MARGIN);
        (
            self.left + (ox / OSU_W) * self.width,
            self.top + (oy / OSU_H) * self.height,
        )
    }

    /// Screen pixels -> osu! playfield coordinates.
    pub fn screen_to_osu(&self, sx: f64, sy: f64) -> (f64, f64) {
        (
            (sx - self.left) / self.width * OSU_W,
            (sy - self.top) / self.height * OSU_H,
        )
    }
}

// ─────────────────────────── Schedule types ──────────────────────────────────

#[derive(Clone, Debug)]
pub struct MovePoint {
    pub wall: Instant,
    pub x: f64,
    pub y: f64,
    /// Wall time when the cursor may start heading to this point (the note
    /// has appeared plus a reaction delay). `None` = no reactive gate.
    pub react_at: Option<Instant>,
    /// Screen px to overshoot past this point before a micro-adjust back.
    /// `Some` on some notes in Human-like mode.
    pub overshoot_px: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum KeyKind {
    /// Tap on a circle, held for `hold` after the press.
    Circle { hold: Duration },
    /// Slider head: held until the slider ends.
    Slider,
    /// Spinner: held while the cursor spins until the spinner ends.
    Spinner,
}

#[derive(Clone, Debug)]
pub struct KeyEvent {
    pub press: Instant,
    /// Release time for sliders and spinners.
    pub end: Option<Instant>,
    /// 0 = first click key (z), 1 = second (x).
    pub key: usize,
    pub kind: KeyKind,
    /// Screen position the cursor should be at when the key goes down.
    pub target: (f64, f64),
}

#[derive(Clone, Debug, Default)]
pub struct Schedule {
    /// Cursor waypoints sorted by wall time, same-timestamp points merged.
    pub path: Vec<MovePoint>,
    /// Key events in chronological order.
    pub keys: Vec<KeyEvent>,
    pub spinner_periods: Vec<(Instant, Instant)>,
    pub slider_periods: Vec<(Instant, Instant)>,
    /// Final per-object judgement plan after the schedule's own rebalancing
    /// (all Great when the play is a perfect run).
    pub planned: Vec<Judgement>,
}

impl Schedule {
    pub fn in_interval(wall: Instant, periods: &[(Instant, Instant)]) -> bool {
        if periods.is_empty() {
            return false;
        }
        // Number of periods whose start is <= wall.
        let i = periods.partition_point(|&(s, _)| s <= wall);
        if i == 0 {
            return false;
        }
        let (s, e) = periods[i - 1];
        s <= wall && wall < e
    }

    pub fn in_spinner(&self, wall: Instant) -> bool {
        Self::in_interval(wall, &self.spinner_periods)
    }

    /// End of the spinner period that contains `wall`, if any.
    pub fn spinner_end_at(&self, wall: Instant) -> Option<Instant> {
        let i = self.spinner_periods.partition_point(|&(s, _)| s <= wall);
        if i == 0 {
            return None;
        }
        let (s, e) = self.spinner_periods[i - 1];
        if s <= wall && wall < e { Some(e) } else { None }
    }

    pub fn in_slider_or_spinner(&self, wall: Instant) -> bool {
        self.in_spinner(wall) || Self::in_interval(wall, &self.slider_periods)
    }
}

/// Everything needed to build (and run) one play.
#[derive(Clone, Debug)]
pub struct PlayParams {
    /// Wall time at which the first note's map time occurs.
    pub sync_wall: Instant,
    /// Map time (ms) of the first hit object.
    pub first_note_ms: f64,
    /// Effective clock rate (DT = 1.5, HT = 0.75, ...).
    pub rate: f64,
    /// Approach rate of the map (after mods). Used for the reactive
    /// movement: the cursor does not head to a note before it appears.
    pub ar: f64,
    /// Circle size of the map (after mods). Sets the circle radius used to
    /// spread aim points and to pick edges.
    pub cs: f64,
    /// Hit windows in real-time ms (as reported by Tosu for the active mods).
    pub hit_window: HitWindow,
    /// One judgement per hit object. `None` = perfect (every object Great).
    pub plan: Option<Vec<Judgement>>,
    /// Classic (CL) mod: slider heads only give tick hits, so Ok / Meh must
    /// be placed on circles.
    pub classic: bool,
    pub timing: BotTiming,
    /// Seed for the human-like tap/movement randomness.
    pub seed: u64,
}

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

/// Wall time of the first note computed from a Tosu song-clock sample.
///
/// `live_ms` must come from the running gameplay clock. When the first note is
/// already in the past (bot started mid-play) the returned anchor is in the
/// past as well; [`build_schedule`] then skips the objects that were already
/// played instead of rushing through them.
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

/// Sleep until `deadline`, busy-waiting the last ~1.5 ms. Returns `false`
/// early when `stop` gets set.
///
/// Long waits are chopped into short sleeps (a few ms) so a stop request is
/// noticed almost immediately instead of after the next note, which keeps the
/// UI responsive when the user presses W.
pub fn sleep_until(deadline: Instant, stop: &AtomicBool) -> bool {
    const STOP_POLL_CHUNK: Duration = Duration::from_millis(4);
    loop {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        let rem = deadline - now;
        if rem > Duration::from_micros(1500) {
            let chunk = (rem - Duration::from_micros(1500)).min(STOP_POLL_CHUNK);
            std::thread::sleep(chunk);
        } else {
            std::hint::spin_loop();
        }
    }
}

// ─────────────────────────── Live clock resync ───────────────────────────────

/// Latest gameplay clock reading (map time in ms) reported by Tosu, plus the
/// local instant it arrived. The app writes it on every snapshot; `run_play`
/// reads it to keep the schedule locked to the game clock. Tosu's clock can
/// jump while a heavy map is still loading (frames stall, the audio clock
/// keeps running); without this the rest of the run would be played late.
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
    /// Store the newest gameplay clock reading (map time, ms).
    pub fn set(&self, live_ms: f64) {
        self.set_at(live_ms, 0.0);
    }
    /// Store a clock reading that was taken `age_ms` ago (the snapshot's age
    /// when the UI processed it). The reading is anchored at the instant it
    /// actually described instead of the later polling moment, so the age
    /// adds no noise to the clock comparison.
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
    /// Forget the current reading (game left the play screen or paused).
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

/// Add a signed microsecond offset to a wall-clock instant.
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
const RESYNC_MIN_DELTA_US: i64 = 4_000;
/// A reading this far from the previous one (ms) is a clock jump
/// (loading stall, audio glitch) and restarts the average at once.
const RESYNC_JUMP_MS: f64 = 50.0;
/// Span of readings averaged to estimate the clock offset (ms).
const RESYNC_WINDOW_MS: f64 = 4_000.0;

/// New total shift (µs) for the schedule from the averaged clock offset:
/// `mean_off_ms` is the mean of (game map time − unshifted schedule map
/// time) over recent readings. Returns `Some(new_total)` when the current
/// shift differs from it by at least `min_delta_us`.
fn shift_from_mean_offset(cur_us: i64, mean_off_ms: f64, rate: f64, min_delta_us: i64) -> Option<i64> {
    let rate = if rate > 0.0 { rate } else { 1.0 };
    // Game clock ahead -> pending deadlines move earlier (negative shift).
    let want = -(mean_off_ms / rate * 1000.0).round() as i64;
    if (want - cur_us).abs() >= min_delta_us {
        Some(want)
    } else {
        None
    }
}

/// Watch the game clock while a play runs. Tosu's single readings jitter by
/// about ±10 ms, so the offset is averaged over a few seconds of readings;
/// that average moves the whole schedule smoothly. A real jump (loading
/// stall, audio glitch) restarts the average so the schedule follows at once.
fn sync_worker(
    sync_wall: Instant,
    first_note_ms: f64,
    rate: f64,
    shift: &AtomicI64,
    done: &AtomicBool,
    stop: &AtomicBool,
) {
    let mut logs = 0usize;
    let mut last_recv_us = i64::MIN;
    // (reading time relative to sync_wall in ms, offset from the unshifted schedule in ms)
    let mut samples: Vec<(f64, f64)> = Vec::new();
    while !done.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
        // 40 ms in small steps so a stop is noticed at once.
        let wake = Instant::now() + Duration::from_millis(40);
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
        // One sample per Tosu snapshot, anchored at the instant it arrived.
        let Some((live_ms, age_ms)) = live_clock().fresh(now_us, 1_500_000) else {
            continue;
        };
        let age_us = (age_ms * 1000.0).round() as i64;
        let recv_us = now_us - age_us;
        if recv_us == last_recv_us {
            continue;
        }
        last_recv_us = recv_us;
        let recv_at = now - Duration::from_micros(age_us.max(0) as u64);
        let t_ms = if recv_at >= sync_wall {
            recv_at.duration_since(sync_wall).as_secs_f64() * 1000.0
        } else {
            -sync_wall.duration_since(recv_at).as_secs_f64() * 1000.0
        };
        let off_ms = live_ms - (first_note_ms + t_ms * rate);
        samples.retain(|&(t, _)| t_ms - t <= RESYNC_WINDOW_MS && t <= t_ms);
        if let Some(&(_, last_off)) = samples.last() {
            if (off_ms - last_off).abs() > RESYNC_JUMP_MS {
                // Tosu's clock jumped: forget the stale readings.
                samples.clear();
            }
        }
        samples.push((t_ms, off_ms));
        let mean_off = samples.iter().map(|&(_, o)| o).sum::<f64>() / samples.len() as f64;
        let cur = shift.load(Ordering::Relaxed);
        if let Some(new) = shift_from_mean_offset(cur, mean_off, rate, RESYNC_MIN_DELTA_US) {
            shift.store(new, Ordering::Relaxed);
            if logs < 40 {
                logs += 1;
                let delta_ms = (new - cur) as f64 / 1000.0;
                let schedule = first_note_ms + t_ms * rate - (cur as f64 / 1000.0) * rate;
                debug::log(format!(
                    "resync: game clock off at live={live_ms:.0} schedule={schedule:.1} -> shift {delta_ms:+.1} ms (total {:.1} ms, mean {:+.1}, n={})",
                    new as f64 / 1000.0,
                    mean_off,
                    samples.len()
                ));
            }
        }
    }
}

// ─────────────────────────── Human-like tapping ──────────────────────────────

/// Normally-distributed tap error (ms), tighter on dense notes (streams).
fn human_jitter_ms(cfg: &BotTiming, rng: &mut SplitMix64, last_gap_ms: Option<f64>) -> f64 {
    if !cfg.human_tap {
        return 0.0;
    }
    let mut sigma = cfg.tap_sigma_ms;
    if let Some(gap) = last_gap_ms {
        if gap < 90.0 {
            sigma *= 0.45;
        } else if gap < 150.0 {
            sigma *= 0.70;
        }
    }
    let v = cfg.tap_early_bias_ms + rng.normal() * sigma;
    v.clamp(-cfg.tap_max_jitter_ms, cfg.tap_max_jitter_ms)
}

/// How long the finger stays down on a circle (`None` = engine default 20 ms).
fn human_hold_ms(
    cfg: &BotTiming,
    rng: &mut SplitMix64,
    next_gap_ms: Option<f64>,
    is_slider: bool,
    is_spinner: bool,
) -> Option<f64> {
    if !cfg.human_tap || is_slider || is_spinner {
        return None;
    }
    if let Some(gap) = next_gap_ms {
        if gap < cfg.tap_hold_needs_gap_ms {
            return None; // stay safe on streams so the next press is always a new one
        }
    }
    let v = cfg.tap_hold_mean_ms + rng.normal() * cfg.tap_hold_sigma_ms;
    Some(v.clamp(cfg.tap_hold_min_ms, cfg.tap_hold_max_ms))
}

// ─────────────────────────── Schedule builder ────────────────────────────────

/// Extra gap (ms) kept between a key release and the next key press.
const TAP_MARGIN_MS: f64 = 4.0;
/// Hold time (ms) for circles planned as Ok or Meh. Long enough for the game
/// to register the tap, short enough not to block the next tap.
const OK_MEH_HOLD_MS: f64 = 10.0;
/// Extra time (ms) the cursor needs after a tap besides the pure travel time.
const TRAVEL_EXTRA_MS: f64 = 3.0;
/// Cursor travel speed used for static room estimates (osu! px per ms; about
/// 9 screen px/ms at 1920x1080, a little under the human speed ceiling).
const TRAVEL_OSU_PX_PER_MS: f64 = 4.0;

/// True when an Ok / Meh tap on object `i` (at `off` ms from its hit time) can
/// be played without breaking its neighbours:
///   * early side (`hit - off`): the tap must come after the previous head's
///     press (note lock), after the previous slider's body when the cursor is
///     still following it, and the cursor must have time to travel there;
///   * late side (`hit + off`): a slider holds its key until its end, a circle
///     holds it for OK_MEH_HOLD_MS, and the next object must still be on time.
fn can_place_off(
    objects: &[HitObject],
    plan: &[Judgement],
    i: usize,
    off: f64,
    rate: f64,
    classic: bool,
    half_window: f64,
) -> bool {
    let Some(o) = objects.get(i) else {
        return false;
    };
    if o.is_spinner {
        return false;
    }
    // Classic mod: any press on a slider head inside the largest hit window
    // is a LargeTickHit, and the slider's Great / Ok / Meh comes from how many
    // nested objects were hit. Timing alone can never make a slider Ok or Meh,
    // so with CL only circles may host them.
    if classic && o.is_slider {
        return false;
    }
    let rate = if rate > 0.0 { rate } else { 1.0 };
    let h = o.time_ms as f64 / rate;
    let judged_at = |j: usize| plan.get(j).copied().unwrap_or(Judgement::Great);
    // Previous object that gets a press, and the most recent missed head
    // before this object (note lock still blocks taps before its start).
    let mut prev_idx: Option<usize> = None;
    let mut miss_head = f64::NEG_INFINITY;
    for j in (0..i).rev() {
        let po = &objects[j];
        if judged_at(j) == Judgement::Miss {
            if miss_head == f64::NEG_INFINITY && !po.is_spinner {
                miss_head = po.time_ms as f64 / rate;
            }
            continue;
        }
        prev_idx = Some(j);
        break;
    }
    let (prev_release, depart_x, depart_y, depart_ms) = match prev_idx {
        Some(j) => {
            let po = &objects[j];
            let ph = po.time_ms as f64 / rate;
            if po.is_slider || po.is_spinner {
                let e = po.end_time_ms.unwrap_or(po.time_ms) as f64 / rate;
                (e + TAP_MARGIN_MS, po.end_x as f64, po.end_y as f64, e)
            } else {
                // Circle tap: about 20 ms hold plus the release margin.
                (ph + 20.0 + TAP_MARGIN_MS, po.x as f64, po.y as f64, ph)
            }
        }
        None => (f64::NEG_INFINITY, o.x as f64, o.y as f64, f64::NEG_INFINITY),
    };
    let travel_ms = ((o.x as f64 - depart_x).hypot(o.y as f64 - depart_y)) / TRAVEL_OSU_PX_PER_MS;
    let earliest = prev_release
        .max(miss_head + 0.5)
        .max(depart_ms + travel_ms + TRAVEL_EXTRA_MS);
    // Next object that gets a press (Misses have no tap).
    let next_start = (i + 1..objects.len())
        .find(|&j| judged_at(j) != Judgement::Miss)
        .map(|j| objects[j].time_ms as f64 / rate)
        .unwrap_or(f64::INFINITY);
    let early_ok = h - off >= earliest;
    let late_press = (h + off).max(earliest);
    let late_ok = late_press <= h + off + half_window
        && if o.is_slider {
            // The key stays down until the slider ends and the cursor follows it.
            let end = o.end_time_ms.unwrap_or(o.time_ms) as f64 / rate;
            next_start >= end + TAP_MARGIN_MS
        } else {
            next_start >= late_press + OK_MEH_HOLD_MS + TAP_MARGIN_MS
        };
    early_ok || late_ok
}

/// With Classic (CL) only circles can give Ok / Meh. When the plan asks for
/// more Ok / Meh than there are non-missed circles, move Misses from circles
/// onto plain Great sliders / spinners so the circles stay free for them.
fn free_circles_for_classic(objects: &[HitObject], plan: &mut [Judgement]) -> usize {
    let n = objects.len().min(plan.len());
    let need = plan[..n]
        .iter()
        .filter(|j| matches!(j, Judgement::Ok | Judgement::Meh))
        .count();
    let free_circles = (0..n)
        .filter(|&i| objects[i].is_circle() && plan[i] != Judgement::Miss)
        .count();
    if free_circles >= need {
        return 0;
    }
    let mut deficit = need - free_circles;
    let mut moved = 0usize;
    for i in 0..n {
        if deficit == 0 {
            break;
        }
        if plan[i] != Judgement::Miss || !objects[i].is_circle() {
            continue;
        }
        let donor = (i + 1..n).chain(0..i).find(|&d| {
            plan[d] == Judgement::Great && (objects[d].is_slider || objects[d].is_spinner)
        });
        if let Some(d) = donor {
            plan[i] = Judgement::Great;
            plan[d] = Judgement::Miss;
            moved += 1;
            deficit -= 1;
        }
    }
    moved
}

/// Indices to visit from `i` outwards: i+1, i-1, i+2, i-2, ... (within 0..n).
fn outward(n: usize, i: usize) -> impl Iterator<Item = usize> {
    (1..n)
        .flat_map(move |d| [i.checked_add(d).filter(|&x| x < n), i.checked_sub(d)])
        .flatten()
}

/// With Classic (CL) sliders cannot give Ok / Meh. Swap every planned Ok /
/// Meh that sits on a slider with the nearest plain Great circle, so the
/// judgement stays close to its evenly planned place.
fn swap_classic_slots_to_circles(objects: &[HitObject], plan: &mut [Judgement]) -> usize {
    let n = objects.len().min(plan.len());
    let mut swapped = 0usize;
    for i in 0..n {
        if !matches!(plan[i], Judgement::Ok | Judgement::Meh) || !objects[i].is_slider {
            continue;
        }
        let slot = plan[i];
        let donor = outward(n, i)
            .find(|&d| plan[d] == Judgement::Great && objects[d].is_circle());
        if let Some(d) = donor {
            plan[d] = slot;
            plan[i] = Judgement::Great;
            swapped += 1;
        }
    }
    swapped
}

/// Move Ok / Meh judgements off objects where neither tap side can be played
/// (dense streams, sliders that end right before the note) onto plain Great
/// objects that can host them. The requested counts stay exact.
fn rebalance_plan_for_spacing(
    objects: &[HitObject],
    plan: &mut [Judgement],
    hw: &HitWindow,
    rate: f64,
    classic: bool,
) -> usize {
    let off_ok = (hw.great + hw.ok) * 0.5;
    let off_meh = (hw.ok + hw.meh) * 0.5;
    let half_ok = (hw.ok - hw.great) * 0.5;
    let half_meh = (hw.meh - hw.ok) * 0.5;
    let mut moved = 0usize;
    for (slot, off, half) in [
        (Judgement::Ok, off_ok, half_ok),
        (Judgement::Meh, off_meh, half_meh),
    ] {
        let n = objects.len().min(plan.len());
        let bad: Vec<usize> = (0..n)
            .filter(|&i| {
                plan[i] == slot && !can_place_off(objects, plan, i, off, rate, classic, half)
            })
            .collect();
        for b in bad {
            // Nearest Great (either side) that can host it.
            let donor = outward(n, b).find(|&d| {
                plan[d] == Judgement::Great
                    && can_place_off(objects, plan, d, off, rate, classic, half)
            });
            if let Some(d) = donor {
                plan[d] = slot;
                plan[b] = Judgement::Great;
                moved += 1;
            }
        }
    }
    moved
}

/// Hover radius (osu!px) of a circle or slider-head hit area in lazer (a
/// 128x128 box around the object). A missed circle or slider head stays
/// unjudged until a later object is hit, and it takes that click if the
/// cursor still hovers it. So the next object that gets a press must sit
/// outside this reach.
const MISS_CLEAR_OSU_PX: f64 = 64.0;
/// Extra safety margin (osu!px) on top of the hover radius.
const MISS_CLEAR_MARGIN_OSU_PX: f64 = 6.0;

/// True when the planned Miss on object `i` cannot take the next press: the
/// next object that gets a press has its hit area outside the hover reach of
/// the missed object. Spinners and plain misses never block.
fn miss_is_safe(objects: &[HitObject], plan: &[Judgement], i: usize) -> bool {
    let Some(o) = objects.get(i) else {
        return true;
    };
    if o.is_spinner {
        return true;
    }
    let reach = MISS_CLEAR_OSU_PX + MISS_CLEAR_MARGIN_OSU_PX;
    for (j, n) in objects.iter().enumerate().skip(i + 1) {
        let judged = plan.get(j).copied().unwrap_or(Judgement::Great);
        if judged == Judgement::Miss {
            continue;
        }
        let dx = (n.x - o.x).abs() as f64;
        let dy = (n.y - o.y).abs() as f64;
        return dx > reach || dy > reach;
    }
    true
}

/// Move planned Misses off objects that are too close to the next pressed
/// object (dense streams) onto Great objects that no later click can touch.
/// Without this, the next press lands on the missed object late and turns
/// it into an Ok / Meh, and the whole stream shifts by one note. The
/// requested counts stay exact.
fn rebalance_misses_for_hits(objects: &[HitObject], plan: &mut [Judgement]) -> usize {
    let n = objects.len().min(plan.len());
    let mut moved = 0usize;
    // Moving a miss turns its old slot into a Great, which can make an earlier
    // miss unsafe, so repeat until every miss is safe (bounded by the plan
    // length so a map with no safe slot cannot loop forever).
    for _ in 0..n {
        let Some(bad) =
            (0..n).find(|&i| plan[i] == Judgement::Miss && !miss_is_safe(objects, plan, i))
        else {
            break;
        };
        // Nearest safe Great (either side).
        let donor = outward(n, bad).find(|&d| {
            if plan[d] != Judgement::Great {
                return false;
            }
            plan[bad] = Judgement::Great;
            plan[d] = Judgement::Miss;
            let ok = miss_is_safe(objects, plan, d);
            plan[d] = Judgement::Great;
            plan[bad] = Judgement::Miss;
            ok
        });
        if let Some(d) = donor {
            plan[bad] = Judgement::Great;
            plan[d] = Judgement::Miss;
            moved += 1;
            debug::log(format!(
                "plan: moved Miss obj#{bad} -> obj#{d} (too close to the next note)"
            ));
        } else {
            break;
        }
    }
    moved
}

/// Approach time (map ms before the hit time) at which notes start to appear
/// for a given approach rate.
pub fn preempt_ms(ar: f64) -> f64 {
    let ar = ar.clamp(0.0, 11.0);
    if ar < 5.0 {
        1200.0 + 600.0 * (5.0 - ar) / 5.0
    } else {
        1200.0 - 750.0 * (ar - 5.0) / 5.0
    }
}

/// Build the deterministic wall-clock schedule. Pure apart from `Instant`
/// arithmetic, so it can be unit-tested without sending any input.
pub fn build_schedule(objects: &[HitObject], p: &PlayParams) -> Schedule {
    let cfg = &p.timing;
    let pf = Playfield::from_timing(cfg);
    let rate = if p.rate > 0.0 { p.rate } else { 1.0 };
    let mut rng = SplitMix64::new(p.seed | 1);

    let off_ok = (p.hit_window.great + p.hit_window.ok) * 0.5;
    let off_meh = (p.hit_window.ok + p.hit_window.meh) * 0.5;
    // Minimum time between a release and the next press.
    let margin = Duration::from_secs_f64(TAP_MARGIN_MS / 1000.0);
    let ok_meh_hold = Duration::from_secs_f64(OK_MEH_HOLD_MS / 1000.0);

    // Target mode: keep Ok / Meh on objects where the tap can really be
    // played, and keep Misses clear of the next note, keeping the requested
    // counts exact.
    let classic = p.classic;
    let hw = &p.hit_window;
    let mut plan_vec: Option<Vec<Judgement>> = p.plan.clone();
    if let Some(plan) = plan_vec.as_mut() {
        let swapped = if classic {
            swap_classic_slots_to_circles(objects, plan)
        } else {
            0
        };
        let freed = if classic {
            free_circles_for_classic(objects, plan)
        } else {
            0
        };
        let moved_miss = rebalance_misses_for_hits(objects, plan);
        let moved = rebalance_plan_for_spacing(objects, plan, &p.hit_window, rate, classic);
        let (mut g, mut o, mut m, mut x) = (0usize, 0usize, 0usize, 0usize);
        for j in plan.iter() {
            match j {
                Judgement::Great => g += 1,
                Judgement::Ok => o += 1,
                Judgement::Meh => m += 1,
                Judgement::Miss => x += 1,
            }
        }
        debug::log(format!(
            "plan: great={g} ok={o} meh={m} miss={x} moved_for_spacing={moved} moved_miss={moved_miss} freed_circles={freed} swapped={swapped} classic={classic}"
        ));
    }

    let wall_at = |map_ms: f64| -> Instant {
        shift_ms(p.sync_wall, (map_ms + cfg.game_offset_ms - p.first_note_ms) / rate)
    };

    let preempt_real = preempt_ms(p.ar) / rate;
    // osu! circle radius in playfield px for the map's circle size.
    let circle_rad_osu = (54.4 - 4.48 * p.cs).clamp(14.0, 64.0);
    let mut moves: Vec<(Instant, f64, f64, Option<Instant>, Option<f64>)> = Vec::new();
    let mut keys: Vec<KeyEvent> = Vec::new();
    let mut spinner_periods: Vec<(Instant, Instant)> = Vec::new();
    let mut slider_periods: Vec<(Instant, Instant)> = Vec::new();

    let mut key_idx: usize = 0;
    let mut last_key: Option<usize> = None;
    // Wall time at which the previous key event releases its key.
    let mut prev_release: Option<Instant> = None;
    let mut prev_time_map: Option<i64> = None;
    // Start of the most recent circle or slider head planned as a Miss that
    // is still unjudged in-game (it is only force-missed when a later head is
    // hit, or when its miss window expires).
    let mut last_miss_head: Option<Instant> = None;
    // (wall, x, y) of the last cursor waypoint: where the cursor is and when,
    // before it starts moving to the current object.
    let mut cursor_depart: Option<(Instant, f64, f64)> = None;

    // A play started while the map is already running joins at the next
    // object: everything whose hit time is already in the past is skipped so
    // the workers never rush through a backlog of old taps and waypoints.
    let schedule_now = Instant::now();
    let skip_before = schedule_now
        .checked_sub(Duration::from_millis(3))
        .unwrap_or(schedule_now);

    for (i, obj) in objects.iter().enumerate() {
        let hit_wall = wall_at(obj.time_ms as f64);
        if hit_wall < skip_before {
            continue;
        }
        let end_wall = obj.end_time_ms.map(|e| wall_at(e as f64));
        let is_spinner = obj.is_spinner;
        let is_slider = obj.is_slider;
        let is_circle = obj.is_circle();
        let (mut tx, mut ty) = pf.osu_to_screen(obj.x as f64, obj.y as f64);
        let (cx_center, cy_center) = (tx, ty);
        let jump_px = moves
            .last()
            .map(|m| (m.1 - cx_center).hypot(m.2 - cy_center))
            .unwrap_or(0.0);
        // Overshoot is rare, and never on fast jump chains (streams) where
        // the cursor must glide through without stopping.
        let gap_for_overshoot = prev_time_map.map(|pt| (obj.time_ms - pt) as f64 / rate);
        let fast_chain = gap_for_overshoot.map(|g| g < 190.0).unwrap_or(false);
        let over_chance = if fast_chain {
            0.0
        } else if jump_px > 300.0 {
            0.12
        } else if jump_px > 160.0 {
            0.08
        } else {
            0.05
        };
        let do_overshoot =
            cfg.human_like && !is_spinner && (is_circle || is_slider) && rng.unit() < over_chance;
        // Human-like mode: nearly always aim at the edge of the circle
        // closest to where the cursor comes from (the player cuts the corner
        // and travels less), rarely a loose point inside the circle, and on
        // overshoot notes the edge facing the approach plus a swing that
        // stays inside the circle before the micro-adjust back.
        let mut aim_dx = 0.0f64;
        let mut aim_dy = 0.0f64;
        // Max swing past the aim point before the cursor would leave the
        // circle (0.88 R inner limit).
        let mut over_room: Option<f64> = None;
        if cfg.human_like && (is_circle || is_slider) {
            let scale = pf.width / OSU_W;
            let (px0, py0) = moves.last().map(|m| (m.1, m.2)).unwrap_or((tx, ty));
            let (vx, vy) = (cx_center - px0, cy_center - py0);
            let jump_len = vx.hypot(vy);
            let approach = if jump_len > 1e-3 {
                vy.atan2(vx)
            } else {
                rng.range(0.0, TAU)
            };
            // Closest edge = the side facing the previous cursor position.
            // Fast jump chains keep the point a bit more inward: the cursor
            // passes through at speed, and a tap 1–4 ms early moves it a few
            // px back toward the approach side. Slider heads also stay a bit
            // inward so early ticks are safe.
            let near_ang = approach + PI + rng.range(-0.45, 0.45);
            if do_overshoot {
                let a = approach + PI + rng.range(-0.35, 0.35);
                let rad_osu = circle_rad_osu
                    * if is_slider {
                        rng.range(0.28, 0.48)
                    } else {
                        rng.range(0.55, 0.80)
                    };
                aim_dx = rad_osu * a.cos() * scale;
                aim_dy = rad_osu * a.sin() * scale;
            } else if rng.unit() < 0.94 {
                let rad_osu = circle_rad_osu
                    * if is_slider {
                        rng.range(0.30, 0.52)
                    } else if fast_chain {
                        rng.range(0.42, 0.64)
                    } else {
                        rng.range(0.72, 0.92)
                    };
                aim_dx = rad_osu * near_ang.cos() * scale;
                aim_dy = rad_osu * near_ang.sin() * scale;
            } else {
                let ang = rng.range(0.0, TAU);
                let rad_osu = circle_rad_osu
                    * if is_slider { rng.range(0.10, 0.34) } else { rng.range(0.10, 0.42) };
                aim_dx = rad_osu * ang.cos() * scale;
                aim_dy = rad_osu * ang.sin() * scale;
            }
            if do_overshoot {
                // Solve where the swing along the travel direction crosses
                // the 0.88 R inner edge, measured from the aim point.
                let (ux, uy) = if jump_len > 1e-3 {
                    (vx / jump_len, vy / jump_len)
                } else {
                    (0.0, 0.0)
                };
                let rmax = circle_rad_osu * scale * 0.88;
                let dot = aim_dx * ux + aim_dy * uy;
                let a2 = aim_dx * aim_dx + aim_dy * aim_dy;
                over_room = Some((-dot + (dot * dot + rmax * rmax - a2).max(0.0).sqrt()).max(0.0));
            }
            tx = (tx + aim_dx).clamp(pf.left, pf.left + pf.width);
            ty = (ty + aim_dy).clamp(pf.top, pf.top + pf.height);
        }
        // Longer jumps overshoot farther, but the swing never leaves the circle.
        let overshoot_px = if do_overshoot {
            let raw = if jump_px > 380.0 {
                rng.range(60.0, 130.0)
            } else if jump_px > 200.0 {
                rng.range(30.0, 80.0)
            } else {
                rng.range(12.0, 40.0)
            };
            let amt = over_room.map(|room| raw.min(room * 0.85)).unwrap_or(raw);
            if amt >= 2.0 {
                Some(amt)
            } else {
                None
            }
        } else {
            None
        };
        // The cursor must have time to travel from the previous waypoint to
        // an early Ok / Meh tap (at the human speed ceiling, plus a little).
        let depart = cursor_depart;
        let travel_ok = |early: Instant| -> bool {
            match depart {
                Some((t_prev, px, py)) => {
                    let d = (tx - px).hypot(ty - py);
                    early
                        >= t_prev
                            + Duration::from_secs_f64(
                                (d / HUMAN_MAX_SPEED_PX_MS + TRAVEL_EXTRA_MS) / 1000.0,
                            )
                }
                None => true,
            }
        };

        let mut judged = plan_vec
            .as_ref()
            .and_then(|v| v.get(i).copied())
            .unwrap_or(Judgement::Great);
        // Spinners can only be Great or Miss (Ok/Meh live on circles/sliders).
        if is_spinner && matches!(judged, Judgement::Ok | Judgement::Meh) {
            judged = Judgement::Great;
        }

        // A planned Ok / Meh that cannot use its early side (the previous key
        // is still held, note lock, or not enough time to travel) must fit on
        // its late side after the previous release and leave the next object's
        // tap on time. If it does not, move it to a later plain Great where it
        // fits.
        if matches!(judged, Judgement::Ok | Judgement::Meh) && !is_spinner {
            let off = if judged == Judgement::Ok { off_ok } else { off_meh };
            let half = if judged == Judgement::Ok {
                (hw.ok - hw.great) * 0.5
            } else {
                (hw.meh - hw.ok) * 0.5
            };
            let early = shift_ms(hit_wall, -off);
            let early_free = prev_release
                .map(|r| early >= r + margin)
                .unwrap_or(early >= skip_before + margin);
            let early_unlocked = last_miss_head
                .map(|m| early >= m + Duration::from_micros(500))
                .unwrap_or(true);
            let early_travel = travel_ok(early);
            // Classic: sliders can never give Ok / Meh (see can_place_off).
            let classic_slider = classic && is_slider;
            if classic_slider || !(early_free && early_unlocked && early_travel) {
                let late0 = shift_ms(hit_wall, off);
                let late_pr = prev_release
                    .map(|r| late0.max(r + margin))
                    .unwrap_or(late0);
                let late_release = if is_slider {
                    end_wall.unwrap_or(late_pr)
                } else {
                    late_pr + ok_meh_hold
                };
                // The next object that gets a press (Misses have none).
                let next_start_wall = (i + 1..objects.len())
                    .find(|&j| {
                        plan_vec
                            .as_ref()
                            .and_then(|p| p.get(j).copied())
                            .unwrap_or(Judgement::Great)
                            != Judgement::Miss
                    })
                    .map(|j| wall_at(objects[j].time_ms as f64));
                let room_ok = late_pr <= shift_ms(hit_wall, off + half)
                    && travel_ok(late_pr)
                    && next_start_wall
                        .map(|ns| ns >= late_release + margin)
                        .unwrap_or(true);
                if classic_slider || !room_ok {
                    if let Some(plan) = plan_vec.as_mut() {
                        let donor = (i + 1..objects.len()).find(|&d| {
                            plan.get(d) == Some(&Judgement::Great)
                                && can_place_off(objects, plan, d, off, rate, classic, half)
                        });
                        if let Some(d) = donor {
                            plan[i] = Judgement::Great;
                            plan[d] = judged;
                            debug::log(format!(
                                "plan: moved {judged:?} obj#{i} -> obj#{d} (no room for a late tap)"
                            ));
                            judged = Judgement::Great;
                        } else {
                            // Nowhere else to put it (no free circle with CL, or
                            // no slot with room at all): play it as a Great so
                            // the following presses never get pushed late.
                            plan[i] = Judgement::Great;
                            debug::log(format!(
                                "plan: no free donor for {judged:?} obj#{i} -> played as Great"
                            ));
                            judged = Judgement::Great;
                        }
                    }
                }
            }
        }

        let gap_map = prev_time_map.map(|pt| (obj.time_ms - pt) as f64);
        let next_gap_map = objects.get(i + 1).map(|n| (n.time_ms - obj.time_ms) as f64);

        let mut press: Option<Instant> = None;
        let mut hold_ms: Option<f64> = None;
        let mut release: Option<Instant> = None;
        let mut aim_wall = hit_wall;
        // Wall time at which the cursor starts following a slider body.
        let mut slider_from = hit_wall;

        match judged {
            Judgement::Miss => {}
            Judgement::Great => {
                let jitter = human_jitter_ms(cfg, &mut rng, gap_map);
                let mut pr = shift_ms(hit_wall, cfg.hit_bias_ms + jitter);
                if is_circle || is_slider {
                    // Never tap before the previous missed head's start time:
                    // lazer's note lock would drop the click (Shake).
                    if let Some(m) = last_miss_head {
                        if pr < m {
                            pr = shift_ms(hit_wall, cfg.hit_bias_ms + jitter.abs().max(0.5));
                        }
                    }
                }
                if let Some(r) = prev_release {
                    // The previous key (slider hold, circle tap) must be released first.
                    if pr < r + margin {
                        pr = r + margin;
                    }
                }
                hold_ms = human_hold_ms(cfg, &mut rng, next_gap_map, is_slider, is_spinner);
                press = Some(pr);
            }
            Judgement::Ok | Judgement::Meh => {
                let off = if judged == Judgement::Ok { off_ok } else { off_meh };
                let early = shift_ms(hit_wall, -off);
                let late = shift_ms(hit_wall, off);

                // Prefer the early side: the cursor is already waiting on target.
                let mut early_ok = prev_release
                    .map(|r| early >= r + margin)
                    .unwrap_or(early >= skip_before + margin)
                    && travel_ok(early);
                if let Some(m) = last_miss_head {
                    if early < m + Duration::from_micros(500) {
                        early_ok = false; // note lock would swallow the click
                    }
                }
                let pr = if early_ok {
                    early
                } else {
                    // Late side: after the previous release, never before it.
                    let l = prev_release.map(|r| late.max(r + margin)).unwrap_or(late);
                    l
                };
                press = Some(pr);
                aim_wall = pr.min(hit_wall);
                slider_from = if pr > hit_wall { pr } else { hit_wall };
            }
        }

        // ── Register the key event ──
        if let Some(pr) = press {
            let reuse = cfg.human_tap
                && matches!(judged, Judgement::Great)
                && last_key.is_some()
                && rng.unit() < cfg.tap_same_key_chance;
            let key = if reuse {
                last_key.unwrap_or(0)
            } else {
                key_idx % 2
            };
            last_key = Some(key);
            key_idx += 1;

            let kind = if is_spinner {
                KeyKind::Spinner
            } else if is_slider {
                KeyKind::Slider
            } else {
                let base = match judged {
                    Judgement::Ok | Judgement::Meh => OK_MEH_HOLD_MS,
                    _ => hold_ms.unwrap_or(DEFAULT_CIRCLE_HOLD_MS),
                };
                // Never hold a tap past the next note (keeps re-presses clean).
                let max_hold = next_gap_map
                    .map(|g| ((g / rate) * 0.8).max(4.0))
                    .unwrap_or(f64::INFINITY);
                KeyKind::Circle {
                    hold: Duration::from_secs_f64(base.min(max_hold) / 1000.0),
                }
            };
            let end = if is_spinner || is_slider { end_wall } else { None };
            release = Some(match kind {
                KeyKind::Circle { hold } => pr + hold,
                _ => end.unwrap_or(pr),
            });
            keys.push(KeyEvent {
                press: pr,
                end,
                key,
                kind,
                target: (tx, ty),
            });
        }
        if let Some(r) = release {
            prev_release = Some(r);
        }

        if is_circle || is_slider {
            match judged {
                Judgement::Miss => last_miss_head = Some(hit_wall),
                _ => {
                    if press.is_some() {
                        // Hitting a head force-misses every earlier unjudged head.
                        last_miss_head = None;
                    }
                }
            }
        }

        // ── Cursor waypoints ──
        // Reactive start: the cursor may only head for a note after the note
        // has appeared on screen plus a human reaction delay. On dense maps
        // the note is already visible when the previous one is hit, so the
        // move starts right away.
        let react_at = if cfg.human_like && !is_spinner {
            let appear = shift_ms(hit_wall, -preempt_real);
            let react = shift_ms(appear, rng.range(85.0, 190.0));
            let prev_wall = moves.last().map(|m| m.0);
            let (px0, py0) = moves.last().map(|m| (m.1, m.2)).unwrap_or((tx, ty));
            let dist_est = (tx - px0).hypot(ty - py0);
            let min_travel_ms = (dist_est / HUMAN_MAX_SPEED_PX_MS * 1000.0 + 5.0).min(160.0);
            let latest = shift_ms(aim_wall.min(hit_wall), -min_travel_ms);
            let earliest_leave = prev_wall
                .map(|w| w + Duration::from_millis(8))
                .unwrap_or(react);
            Some(react.max(earliest_leave).min(latest))
        } else {
            None
        };
        if judged != Judgement::Miss {
            moves.push((aim_wall, tx, ty, react_at, overshoot_px));
        } else if cfg.human_like && !is_spinner && (is_circle || is_slider) {
            // Human-like Miss: the cursor still goes for the note, overshoots
            // it, then tries to correct back but runs out of time. The waypoints
            // stay inside the gap to the next pressed note so the next note is
            // never delayed.
            let prev_pt = moves.last().cloned();
            let prev_t = prev_pt.as_ref().map(|p| p.0);
            if prev_t.map(|t| hit_wall > t + Duration::from_millis(4)).unwrap_or(true) {
                let next_wall = (i + 1..objects.len())
                    .find(|&j| {
                        plan_vec
                            .as_ref()
                            .and_then(|p| p.get(j).copied())
                            .unwrap_or(Judgement::Great)
                            != Judgement::Miss
                    })
                    .map(|j| wall_at(objects[j].time_ms as f64))
                    .or_else(|| {
                        objects
                            .last()
                            .and_then(|o| o.end_time_ms)
                            .map(|e| wall_at(e as f64))
                    });
                let gap_ms = next_wall
                    .map(|nw| {
                        if nw > hit_wall {
                            nw.saturating_duration_since(hit_wall).as_secs_f64() * 1000.0
                        } else {
                            0.0
                        }
                    })
                    .unwrap_or(500.0);
                if gap_ms > 18.0 {
                    let (px0, py0) = prev_pt
                        .as_ref()
                        .map(|p| (p.1, p.2))
                        .unwrap_or((tx, ty));
                    let (ddx, ddy) = (tx - px0, ty - py0);
                    let dlen = ddx.hypot(ddy);
                    let (ux, uy) = if dlen > 1e-3 {
                        (ddx / dlen, ddy / dlen)
                    } else {
                        let a = rng.range(0.0, TAU);
                        (a.cos(), a.sin())
                    };
                    let (prx, pry) = (-uy, ux);
                    // Overshoot past the note, mostly along the travel direction.
                    let ov = rng.range(34.0, 88.0);
                    let lat = rng.range(-9.0, 9.0);
                    let ov_x = tx + ux * ov + prx * lat;
                    let ov_y = ty + uy * ov + pry * lat;
                    let over_t_ms = rng.range(14.0, 30.0).min((gap_ms * 0.35).max(6.0));
                    let over_wall = shift_ms(hit_wall, over_t_ms);
                    if over_wall > hit_wall {
                        moves.push((hit_wall, tx, ty, react_at, None));
                        moves.push((over_wall, ov_x, ov_y, None, None));
                        // Start correcting back toward the note, but only part
                        // of the way before the next note starts.
                        let corr_t_ms = over_t_ms + rng.range(26.0, 48.0);
                        let max_corr = gap_ms - 16.0;
                        if corr_t_ms < max_corr && max_corr > over_t_ms + 8.0 {
                            let frac = rng.range(0.25, 0.55);
                            let corr_x = ov_x + (tx - ov_x) * frac;
                            let corr_y = ov_y + (ty - ov_y) * frac;
                            moves.push((shift_ms(hit_wall, corr_t_ms), corr_x, corr_y, None, None));
                        }
                        cursor_depart = moves.last().map(|m| (m.0, m.1, m.2));
                    }
                }
            }
        }
        // A late Ok/Meh tap on a circle lands after the hit time: keep the
        // cursor on the circle until the press, then move on to the next note.
        if is_circle {
            if let Some(pr) = press {
                // Only a real late press (Ok / Meh window) needs a hold
                // waypoint. A few ms of tap jitter must not add a stop point
                // that breaks the stream glide.
                if pr.saturating_duration_since(hit_wall) > Duration::from_millis(6) {
                    moves.push((pr, tx, ty, None, None));
                }
            }
        }

        if is_spinner {
            if let Some(ew) = end_wall {
                spinner_periods.push((hit_wall, ew));
                if judged != Judgement::Miss {
                    moves.push((ew, tx, ty, None, None)); // spinner end waypoint
                }
            }
        }

        if is_slider {
            if let Some(ew) = end_wall {
                slider_periods.push((hit_wall, ew));
                if judged != Judgement::Miss {
                    let curve_start = if slider_from < ew { slider_from } else { ew };
                    let curve = &obj.curve;
                    let arc_cum = &obj.arc_cum;
                    let arc_total = obj.arc_total;
                    let repeats = obj.slider_repeats.max(1);

                    if curve.len() > 1 && arc_total > ARCLENGTH_EPSILON && ew > hit_wall {
                        // A late Ok/Meh press joins the slider where the ball
                        // already is, then follows the ball to the end.
                        let late_join = slider_from > hit_wall;
                        let time_base = if late_join { hit_wall } else { curve_start };
                        let total_dur = ew.saturating_duration_since(time_base).as_secs_f64();
                        if total_dur > 1e-9 {
                            let span_dur = total_dur / repeats as f64;
                            let pos_at = |elapsed: f64| -> (f64, f64) {
                                let u = if span_dur > ARCLENGTH_EPSILON {
                                    let span_idx =
                                        ((elapsed / span_dur) as i64).clamp(0, repeats - 1);
                                    let local = ((elapsed - span_idx as f64 * span_dur) / span_dur)
                                        .clamp(0.0, 1.0);
                                    if span_idx % 2 == 0 {
                                        local
                                    } else {
                                        1.0 - local
                                    }
                                } else {
                                    1.0
                                };
                                let (ox, oy) =
                                    sample_curve_by_arclength(curve, arc_cum, arc_total, u);
                                let (mut sx, mut sy) = pf.osu_to_screen(ox, oy);
                                // Start the body at the off-centre aim point and
                                // blend back onto the curve over the first 60 ms.
                                if cfg.human_like && (aim_dx != 0.0 || aim_dy != 0.0) {
                                    let decay = (1.0 - elapsed / 0.06).clamp(0.0, 1.0);
                                    sx += aim_dx * decay;
                                    sy += aim_dy * decay;
                                }
                                (sx, sy)
                            };
                            // A late press still lands on the head (that is where the
                            // click is received); stay there until the press, then
                            // flick onto the slider ball and follow it to the end.
                            let mut start_elapsed = 0.0;
                            if late_join {
                                moves.push((slider_from, tx, ty, None, None));
                                let t_ball = (slider_from + Duration::from_millis(10)).min(ew);
                                start_elapsed =
                                    t_ball.saturating_duration_since(hit_wall).as_secs_f64();
                                let (bx, by) = pos_at(start_elapsed);
                                moves.push((t_ball, bx, by, None, None));
                            }
                            let num_pts = ((total_dur * 200.0) as usize).max(40);
                            for k in 0..=num_pts {
                                let elapsed = (k as f64 / num_pts as f64) * total_dur;
                                if late_join && elapsed + 1e-4 < start_elapsed {
                                    continue;
                                }
                                let (sx, sy) = pos_at(elapsed);
                                moves.push((shift_ms(time_base, elapsed * 1000.0), sx, sy, None, None));
                            }
                        }
                    } else if ew > curve_start {
                        // Fallback: straight line to the slider endpoint.
                        let (ex, ey) =
                            pf.osu_to_screen(obj.end_x as f64, obj.end_y as f64);
                        moves.push((ew, ex, ey, None, None));
                    }
                }
            }
        }

        // The earliest the cursor can leave for the next object is this
        // object's last waypoint.
        if judged != Judgement::Miss {
            cursor_depart = moves.last().map(|m| (m.0, m.1, m.2));
        }

        prev_time_map = Some(obj.time_ms);
    }

    // Sort moves by time (slider waypoints interleave with note waypoints).
    moves.sort_by(|a, b| a.0.cmp(&b.0));

    // Merge waypoints that share a timestamp.
    let mut path: Vec<MovePoint> = Vec::with_capacity(moves.len());
    for (wall, x, y, react, over) in moves {
        if let Some(last) = path.last_mut() {
            if wall.saturating_duration_since(last.wall) <= Duration::from_micros(1) {
                *last = MovePoint {
                    wall,
                    x,
                    y,
                    react_at: react.or(last.react_at),
                    overshoot_px: over.or(last.overshoot_px),
                };
                continue;
            }
        }
        path.push(MovePoint {
            wall,
            x,
            y,
            react_at: react,
            overshoot_px: over,
        });
    }

    // A circle hold must never delay the next key press.
    for k in 0..keys.len().saturating_sub(1) {
        if let KeyKind::Circle { hold } = keys[k].kind {
            let room = keys[k + 1].press.saturating_duration_since(keys[k].press);
            let max_hold = room.saturating_sub(margin).max(Duration::from_millis(1));
            if hold > max_hold {
                keys[k].kind = KeyKind::Circle { hold: max_hold };
            }
        }
    }

    let planned = plan_vec.unwrap_or_else(|| vec![Judgement::Great; objects.len()]);
    Schedule {
        path,
        keys,
        spinner_periods,
        slider_periods,
        planned,
    }
}

// ─────────────────────────── Workers ─────────────────────────────────────────

#[inline]
pub fn smooth_easing(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    3.0 * t * t - 2.0 * t * t * t
}

fn do_spinner(
    cx: f64,
    cy: f64,
    end_wall: Instant,
    rate: f64,
    cfg: &BotTiming,
    stop: &AtomicBool,
    rng: &mut SplitMix64,
) {
    let base_omega = (cfg.spinner_rpm / 60.0) * TAU * rate;
    let mut angle = rng.range(0.0, TAU);
    let mut last = Instant::now();
    let mut next_ctrl = last;
    // Smoothly drifting spin parameters: speed, radius, centre offset and
    // ellipse shape change over time so the path is not a perfect circle.
    let mut speed_mul = 1.0f64;
    let mut rad_mul = 1.0f64;
    let mut ell_a = 1.0f64;
    let mut ell_b = 1.0f64;
    let mut off_x = 0.0f64;
    let mut off_y = 0.0f64;
    let (mut t_speed, mut t_rad, mut t_a, mut t_b, mut t_ox, mut t_oy) =
        (1.0, 1.0, 1.0, 1.0, 0.0, 0.0);
    while Instant::now() < end_wall {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let now = Instant::now();
        let dt = now.saturating_duration_since(last).as_secs_f64().min(0.05);
        last = now;
        if now >= next_ctrl {
            t_speed = rng.range(0.86, 1.16);
            t_rad = rng.range(0.72, 1.22);
            t_a = rng.range(0.84, 1.18);
            t_b = rng.range(0.84, 1.18);
            t_ox = rng.range(-12.0, 12.0);
            t_oy = rng.range(-12.0, 12.0);
            next_ctrl = now
                + Duration::from_millis(rng.range(110.0, 340.0).round() as u64);
        }
        let k = (dt * 6.0).min(1.0);
        speed_mul += (t_speed - speed_mul) * k;
        rad_mul += (t_rad - rad_mul) * k;
        ell_a += (t_a - ell_a) * k;
        ell_b += (t_b - ell_b) * k;
        off_x += (t_ox - off_x) * k;
        off_y += (t_oy - off_y) * k;
        angle += base_omega * speed_mul * dt;
        let r = cfg.spinner_radius * rad_mul;
        let x = cx + off_x + r * angle.cos() * ell_a + rng.range(-1.8, 1.8);
        let y = cy + off_y + r * angle.sin() * ell_b + rng.range(-1.8, 1.8);
        input::mouse_move(x, y);
        // tight 1 ms loop, original style
        let next = Instant::now() + Duration::from_millis(1);
        while Instant::now() < next {
            std::hint::spin_loop();
        }
    }
}

/// Random, bursty hand tremor. Shaky periods last a fraction of a second to
/// about a second; between them the hand is calm for 0.8–3 s. The offset is
/// Ornstein–Uhlenbeck noise, so it never repeats like a fixed sine wave.
struct Tremor {
    x: f64,
    y: f64,
    last_t: f64,
    strength: f64,
    burst_on: bool,
    burst_amp: f64,
    next_switch: f64,
    started: bool,
}

impl Tremor {
    fn new(rng: &mut SplitMix64) -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            last_t: 0.0,
            strength: 0.0,
            burst_on: rng.unit() < 0.55,
            burst_amp: rng.range(0.6, 1.1),
            next_switch: rng.range(0.25, 1.0),
            started: false,
        }
    }

    fn sample(&mut self, t: f64, rng: &mut SplitMix64) -> (f64, f64) {
        if !self.started {
            self.started = true;
            self.last_t = t;
        }
        let dt = (t - self.last_t).clamp(0.0, 0.05);
        self.last_t = t;
        if t >= self.next_switch {
            self.burst_on = !self.burst_on;
            self.burst_amp = rng.range(0.6, 1.1);
            self.next_switch = t
                + if self.burst_on {
                    rng.range(0.22, 1.1)
                } else {
                    rng.range(0.8, 3.0)
                };
        }
        let target = if self.burst_on { self.burst_amp } else { 0.0 };
        let k = 1.0 - (-dt * 5.0).exp();
        self.strength += (target - self.strength) * k;
        if dt > 0.0 {
            let theta = 9.0;
            let step = (2.0 * theta * dt).sqrt() * 0.55;
            self.x = (self.x - theta * self.x * dt + step * rng.normal()).clamp(-2.2, 2.2);
            self.y = (self.y - theta * self.y * dt + step * rng.normal()).clamp(-2.2, 2.2);
        }
        (self.x * self.strength, self.y * self.strength)
    }
}

// ─────────────────────────── Human-like movement ─────────────────────────────

/// Speed ceiling for the human-like cursor movement (screen px per ms, i.e.
/// 10 000 px/s). Fast professional flicks reach this, but the cursor never
/// teleports across the screen.
pub const HUMAN_MAX_SPEED_PX_MS: f64 = 10.0;
/// Fast chains with at most this much free move time glide through their
/// waypoints instead of stopping on every note. Covers 190 bpm jumps
/// (about 157 ms between notes) and streams, not relaxed long jumps.
pub const FLOW_MAX_AVAIL_MS: f64 = 205.0;
/// Samples in the velocity profile table.
pub const HUMAN_PROFILE_STEPS: usize = 64;

/// Cumulative distance table (`0..=1`) for a minimum-jerk velocity profile
/// capped at `vmax` (screen px/ms) over `dur_ms`. The minimum-jerk speed
/// curve `g(t) = 30 t^2 (1-t)^2` starts and ends at zero speed and peaks at
/// 1.875x the average in the middle. When `dist / dur` would need a higher
/// peak, the profile is flattened to `vmax` (accelerate, cruise, slow down).
pub fn human_profile(dist_px: f64, dur_ms: f64, vmax: f64) -> [f64; HUMAN_PROFILE_STEPS + 1] {
    human_profile_b(dist_px, dur_ms, vmax, 2.0)
}

/// Like [`human_profile`] with a deceleration shape `b`. `b = 2` is the
/// symmetric minimum-jerk curve. Smaller `b` (about 1.0–1.5) keeps more speed
/// until late and stops sharply, so the cursor does not always slow down
/// perfectly before a note.
fn human_profile_b(
    dist_px: f64,
    dur_ms: f64,
    vmax: f64,
    b: f64,
) -> [f64; HUMAN_PROFILE_STEPS + 1] {
    human_profile_dip(dist_px, dur_ms, vmax, b, 0.0, 0.5)
}

/// Like [`human_profile_b`] with an optional mid-move slowdown (`dip` in
/// 0..0.9 around the time fraction `center`), e.g. to read the map during a
/// long jump.
fn human_profile_dip(
    dist_px: f64,
    dur_ms: f64,
    vmax: f64,
    b: f64,
    dip: f64,
    center: f64,
) -> [f64; HUMAN_PROFILE_STEPS + 1] {
    let mut table = [0.0f64; HUMAN_PROFILE_STEPS + 1];
    let dur_ms = dur_ms.max(1e-6);
    let v_avg = (dist_px / dur_ms).max(0.0);
    if v_avg <= 0.0 {
        for (i, v) in table.iter_mut().enumerate() {
            *v = i as f64 / HUMAN_PROFILE_STEPS as f64;
        }
        return table;
    }
    let n = HUMAN_PROFILE_STEPS;
    let b = b.clamp(0.6, 2.4);
    let dip = dip.clamp(0.0, 0.9);
    // Speed density g(t) = t^2 (1-t)^b, normalised over the steps, with an
    // optional Gaussian dip in the middle.
    let mut gv = [0.0f64; HUMAN_PROFILE_STEPS];
    let mut gsum = 0.0;
    for (i, g) in gv.iter_mut().enumerate() {
        let t = (i as f64 + 0.5) / n as f64;
        let dip_mod = if dip > 0.0 {
            1.0 - dip * (-((t - center) / 0.11).powi(2)).exp()
        } else {
            1.0
        };
        *g = t * t * (1.0 - t).powf(b) * dip_mod;
        gsum += *g;
    }
    if gsum <= 0.0 {
        for (i, v) in table.iter_mut().enumerate() {
            *v = i as f64 / n as f64;
        }
        return table;
    }
    for g in gv.iter_mut() {
        *g /= gsum;
    }
    // Max progress allowed in one step by the speed ceiling.
    let cap_step = vmax * dur_ms / (dist_px.max(1e-9) * n as f64);
    let max_step = gv.iter().cloned().fold(0.0f64, f64::max);
    let mut acc = 0.0;
    if max_step <= cap_step {
        for i in 0..n {
            acc += gv[i];
            table[i + 1] = acc;
        }
    } else {
        // Capped: progress step = min(cap_step, lambda * gv[i]); pick lambda
        // so the steps sum to 1.
        let total = |lambda: f64| -> f64 {
            gv.iter().map(|&g| cap_step.min(lambda * g)).sum()
        };
        let (mut lo, mut hi) = (0.0f64, 1.0f64 / cap_step.max(1e-9) + 1.0);
        for _ in 0..60 {
            let mid = 0.5 * (lo + hi);
            if total(mid) < 1.0 {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let lambda = 0.5 * (lo + hi);
        for i in 0..n {
            acc += cap_step.min(lambda * gv[i]);
            table[i + 1] = acc;
        }
        let norm = acc.max(1e-9);
        for v in table.iter_mut() {
            *v /= norm;
        }
    }
    table
}

/// Look up the cumulative progress at `phase` (0..=1) in a profile table.
#[inline]
pub fn profile_at(table: &[f64; HUMAN_PROFILE_STEPS + 1], phase: f64) -> f64 {
    let x = phase.clamp(0.0, 1.0) * HUMAN_PROFILE_STEPS as f64;
    let i = (x.floor() as usize).min(HUMAN_PROFILE_STEPS - 1);
    let f = x - i as f64;
    table[i] + (table[i + 1] - table[i]) * f
}

/// Point on a cubic Bezier curve at `u` in 0..=1.
#[inline]
pub fn bezier3(p0: (f64, f64), p1: (f64, f64), p2: (f64, f64), p3: (f64, f64), u: f64) -> (f64, f64) {
    let v = 1.0 - u;
    let b0 = v * v * v;
    let b1 = 3.0 * v * v * u;
    let b2 = 3.0 * v * u * u;
    let b3 = u * u * u;
    (
        b0 * p0.0 + b1 * p1.0 + b2 * p2.0 + b3 * p3.0,
        b0 * p0.1 + b1 * p1.1 + b2 * p2.1 + b3 * p3.1,
    )
}

/// Small unnecessary cursor movement while waiting for the next note to
/// appear: a random flick or drift away from the current spot, like pro
/// players fidgeting between notes. Always finishes before `until`.
fn idle_fidget(
    cur: &mut Option<(f64, f64)>,
    from_now: Instant,
    until: Instant,
    pf: &Playfield,
    rng: &mut SplitMix64,
    stop: &AtomicBool,
    shift: &AtomicI64,
    shift_snapshot: i64,
) {
    let total_ms = until.saturating_duration_since(from_now).as_secs_f64() * 1000.0;
    if total_ms < 90.0 {
        return;
    }
    let (cx, cy) = match *cur {
        Some(p) => p,
        None => match input::cursor_pos() {
            Some(p) => {
                *cur = Some(p);
                p
            }
            None => return,
        },
    };
    let budget_ms = total_ms - 12.0;
    let moves_n = if budget_ms > 700.0 && rng.unit() < 0.45 {
        2
    } else {
        1
    };
    let mut t = from_now;
    let (mut px, mut py) = (cx, cy);
    let mut start_ang = rng.range(0.0, TAU);
    for k in 0..moves_n {
        let remain_ms = until.saturating_duration_since(t).as_secs_f64() * 1000.0 - 12.0;
        if remain_ms < 45.0 {
            break;
        }
        // A flick (short, quick) or a lazy drift (longer).
        let flick = rng.unit() < 0.55;
        let (lo, hi): (f64, f64) = if flick { (55.0, 140.0) } else { (130.0, 280.0) };
        let hi_eff = (remain_ms * 0.75).clamp(lo, hi);
        let dur_ms = rng.range(lo, hi_eff).min(remain_ms).max(30.0);
        let mut ang = start_ang + rng.range(-1.9, 1.9);
        if rng.unit() < 0.25 {
            // Sometimes a little loop instead of a single line.
            ang = start_ang + rng.range(1.4, 2.6);
            start_ang += TAU * rng.range(0.35, 0.75);
        } else {
            start_ang = ang;
        }
        let dist = rng.range(32.0, 150.0);
        let ex = (px + dist * ang.cos()).clamp(pf.left - 30.0, pf.left + pf.width + 30.0);
        let ey = (py + dist * ang.sin()).clamp(pf.top - 30.0, pf.top + pf.height + 30.0);
        let (ux, uy) = (ex - px, ey - py);
        let dlen = ux.hypot(uy).max(1e-6);
        let bow = rng.range(-0.16, 0.16) * dlen;
        let mx = px + ux * 0.5 - uy / dlen * bow;
        let my = py + uy * 0.5 + ux / dlen * bow;
        let t0 = t;
        let frames = ((dur_ms / 4.0) as u32).max(4);
        for f in 1..=frames {
            if stop.load(Ordering::Relaxed) || shift.load(Ordering::Relaxed) != shift_snapshot {
                return;
            }
            let ph = f as f64 / frames as f64;
            let u = smooth_easing(ph);
            let v = 1.0 - u;
            let x = v * v * px + 2.0 * v * u * mx + u * u * ex;
            let y = v * v * py + 2.0 * v * u * my + u * u * ey;
            input::mouse_move(x, y);
            *cur = Some((x, y));
            if f < frames {
                let target_t = t0 + Duration::from_secs_f64(dur_ms * ph / 1000.0);
                if !sleep_until(target_t, stop) {
                    return;
                }
            }
        }
        t = t0 + Duration::from_secs_f64(dur_ms / 1000.0);
        px = ex;
        py = ey;
        if k + 1 < moves_n {
            let left = until.saturating_duration_since(t).as_secs_f64() * 1000.0 - 40.0;
            let pause_ms = rng.range(20.0, 110.0).min(left);
            if pause_ms > 5.0 {
                let wake = t + Duration::from_secs_f64(pause_ms / 1000.0);
                if !sleep_until(wake, stop) {
                    return;
                }
                if shift.load(Ordering::Relaxed) != shift_snapshot {
                    return;
                }
                t = Instant::now();
            }
        }
    }
}

fn cursor_worker(
    sched: &Schedule,
    pf: Playfield,
    cfg: &BotTiming,
    stop: &AtomicBool,
    seed: u64,
    shift: &AtomicI64,
) {
    let mut rng = SplitMix64::new(seed | 1);
    let t_origin = Instant::now();

    // Random, bursty hand tremor instead of a fixed sine wave.
    let mut tremor = Tremor::new(&mut rng);

    let mut cur: Option<(f64, f64)> = input::cursor_pos();
    let emit = |x: f64, y: f64, cur: &mut Option<(f64, f64)>| {
        input::mouse_move(x, y);
        *cur = Some((x, y));
    };

    let path = &sched.path;
    if path.len() < 2 {
        for pt in path {
            if !sleep_until(pt.wall, stop) {
                return;
            }
            cur = input::cursor_pos().or(cur);
            emit(pt.x, pt.y, &mut cur);
        }
        return;
    }

    // Movement segments from consecutive waypoints.
    // (start_wall, end_wall, x1, y1, x2, y2, react_at, overshoot_px)
    type Seg = (Instant, Instant, f64, f64, f64, f64, Option<Instant>, Option<f64>);
    let mut segments: Vec<Seg> = Vec::with_capacity(path.len());
    for w in path.windows(2) {
        let (sw, x1, y1) = (w[0].wall, w[0].x, w[0].y);
        let (ew, x2, y2) = (w[1].wall, w[1].x, w[1].y);
        if ew > sw + Duration::from_micros(1) {
            segments.push((sw, ew, x1, y1, x2, y2, w[1].react_at, w[1].overshoot_px));
        }
    }

    // Lead-in: slide from wherever the cursor currently is to the first
    // waypoint, so the first note is aimed at like every other note.
    let mut segs: Vec<Seg> = Vec::with_capacity(segments.len() + 1);
    let now0 = Instant::now();
    if let (Some((cx, cy)), Some(first)) = (cur, path.first()) {
        if first.wall > now0 + Duration::from_millis(2) {
            segs.push((now0, first.wall, cx, cy, first.x, first.y, first.react_at, first.overshoot_px));
        }
    }
    segs.extend(segments);

    let frame_dur = Duration::from_secs_f64(cfg.move_frame_ms / 1000.0);
    let cw_start = Instant::now();
    debug::log(format!(
        "cursor_worker: segs={} path={} first_seg_rel_now_ms={:.1}",
        segs.len(),
        path.len(),
        segs.first()
            .map(|s| (s.0.saturating_duration_since(cw_start)).as_secs_f64() * 1000.0)
            .unwrap_or(0.0)
    ));
    let mut late_logs = 0usize;
    let mut late_segs = 0usize;
    let mut instant_segs = 0usize;
    let mut seg_index = 0usize;
    // Point before the start of the current flow-aim segment (None when not
    // gliding). Gives the tangent at the start note for a smooth speed match
    // with the segment that ended there.
    let mut flow_prev: Option<(f64, f64)> = None;
    let mut flow_segs = 0usize;
    let mut last_drift_log = Instant::now();
    let mut drift_logs = 0usize;

    // Periodically compare the real OS cursor with where we think it is.
    // A large, growing gap means the game is not following our moves.
    let drift_check = |x: f64, y: f64, last: &mut Instant, logs: &mut usize| {
        if *logs < 20 && last.elapsed() >= Duration::from_millis(700) {
            *last = Instant::now();
            if let Some((ax, ay)) = input::cursor_pos() {
                let err = (ax - x).hypot(ay - y);
                if err > 25.0 {
                    *logs += 1;
                    debug::log(format!(
                        "cursor drift: commanded=({x:.0},{y:.0}) actual=({ax:.0},{ay:.0}) err={err:.0}px after_worker_start_ms={:.0}",
                        cw_start.elapsed().as_secs_f64() * 1000.0
                    ));
                }
            }
        }
    };

    let mut seg_iter = segs.into_iter().peekable();
    while let Some((mut start_wall, mut end_wall_raw, x1, y1, mut x2, mut y2, react_at, overshoot_px)) =
        seg_iter.next()
    {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        // Skip ahead when the worker has fallen behind: go straight to the
        // newest waypoint that is already due. Walking through every missed
        // segment would cost a move per segment, so the lag would keep
        // growing and presses would land before the cursor reaches the note.
        let skip_now = Instant::now();
        let skip_shift = shift.load(Ordering::Relaxed);
        while let Some(&(_, ew2, _, _, nx2, ny2, _, _)) = seg_iter.peek() {
            if shifted(ew2, skip_shift) <= skip_now {
                seg_iter.next();
                start_wall = ew2;
                end_wall_raw = ew2;
                x2 = nx2;
                y2 = ny2;
            } else {
                break;
            }
        }
        let mut now = Instant::now();
        if now < shifted(start_wall, shift.load(Ordering::Relaxed)) {
            if !sleep_until_shifted(start_wall, shift, stop) {
                return;
            }
            now = Instant::now();
        }
        // Apply the current clock shift (a resync may have happened while waiting).
        let shift_us = shift.load(Ordering::Relaxed);
        let start_wall = shifted(start_wall, shift_us);
        let mut end_wall = shifted(end_wall_raw, shift_us);
        let seg_lag_ms = if now > start_wall {
            now.duration_since(start_wall).as_secs_f64() * 1000.0
        } else {
            0.0
        };
        if now >= end_wall {
            instant_segs += 1;
        }
        if seg_lag_ms > 15.0 {
            late_segs += 1;
            if late_logs < 14 {
                late_logs += 1;
                debug::log(format!(
                    "cursor: LATE seg#{seg_index} lag_ms={seg_lag_ms:.1} seg_dur_ms={:.1} after_worker_start_ms={:.1} to=({x2:.1},{y2:.1})",
                    end_wall.saturating_duration_since(start_wall).as_secs_f64() * 1000.0,
                    now.duration_since(cw_start).as_secs_f64() * 1000.0,
                ));
            }
        }
        seg_index += 1;

        // Spinner is driven by the key worker; pick the real cursor back up
        // afterwards so we do not jump from a stale position. Only segments
        // that lie wholly inside a spinner period are skipped: a missed
        // spinner has no waypoints, so the move to the next object starts
        // inside the spinner period and must still be played.
        if let Some(spin_end) = sched.spinner_end_at(now) {
            if end_wall <= spin_end {
                if let Some(p) = input::cursor_pos() {
                    cur = Some(p);
                }
                continue;
            }
        }

        // Always ease from where the cursor ACTUALLY is.
        let (sx0, sy0) = match cur {
            Some(p) => p,
            None => {
                let p = input::cursor_pos().unwrap_or((x1, y1));
                cur = Some(p);
                p
            }
        };
        let dx = x2 - sx0;
        let dy = y2 - sy0;
        let dist = dx.hypot(dy);
        let (o1x, o1y) = pf.screen_to_osu(sx0, sy0);
        let (o2x, o2y) = pf.screen_to_osu(x2, y2);
        let dist_osu = (o2x - o1x).hypot(o2y - o1y);

        // ── Human-like mode ────────────────────────────────────────────────
        // Every free move (anything that is not slider tracking) follows a
        // curved Bezier path with eased, speed-capped motion, a small
        // overshoot + settle on long jumps and light hand tremor. Moves never
        // exceed the human speed ceiling, so the cursor never teleports.
        if cfg.human_like && !sched.in_slider_or_spinner(now) && (dist > 0.05 || end_wall > now) {
            // Holding on the same spot (e.g. a late press waypoint): keep the
            // stream flow state and simply stay put until the deadline.
            if dist <= 0.05 && react_at.is_none() {
                if end_wall > now && !sleep_until_shifted(end_wall_raw, shift, stop) {
                    return;
                }
                let nowh = Instant::now();
                if !sched.in_spinner(nowh) {
                    emit(x2, y2, &mut cur);
                }
                drift_check(x2, y2, &mut last_drift_log, &mut drift_logs);
                continue;
            }
            // Reactive movement: wait until the note has appeared and a human
            // reaction delay has passed. The wait follows game-clock resyncs
            // so a load stall never leaves the cursor behind the key worker.
            if let Some(rt) = react_at {
                let mut idled_at: Option<i64> = None;
                loop {
                    let s = shift.load(Ordering::Relaxed);
                    let rw = shifted(rt, s);
                    if rw <= now {
                        break;
                    }
                    let wait_ms = rw.duration_since(now).as_secs_f64() * 1000.0;
                    if wait_ms >= 110.0 && idled_at != Some(s) {
                        idled_at = Some(s);
                        idle_fidget(&mut cur, now, rw, &pf, &mut rng, stop, shift, s);
                    }
                    if !sleep_until_shifted(rt, shift, stop) {
                        return;
                    }
                    now = Instant::now();
                }
                // A resync during the wait moves the segment deadline too.
                end_wall = shifted(end_wall_raw, shift.load(Ordering::Relaxed));
            }
            if sched.in_spinner(now) {
                if let Some(p) = input::cursor_pos() {
                    cur = Some(p);
                }
                continue;
            }
            // Idle moves changed the cursor position: recompute from where it
            // actually is now.
            let (sx0, sy0) = match cur {
                Some(p) => p,
                None => {
                    let p = input::cursor_pos().unwrap_or((x1, y1));
                    cur = Some(p);
                    p
                }
            };
            let dx = x2 - sx0;
            let dy = y2 - sy0;
            let dist = dx.hypot(dy);
            let (o1x, o1y) = pf.screen_to_osu(sx0, sy0);
            let (o2x, o2y) = pf.screen_to_osu(x2, y2);
            let dist_osu = (o2x - o1x).hypot(o2y - o1y);
            // Flow aim: dense notes (streams, stacked notes in a line) are
            // glided through instead of stopping on every note. A cubic
            // Hermite curve through the stream keeps the speed continuous
            // while still passing through each note exactly on time.
            let avail_now = end_wall.saturating_duration_since(now).as_secs_f64() * 1000.0;
            // An overshoot note is handled by the normal branch so its swing
            // past the note and micro-adjust back still happen; the glide
            // picks up again on the following note.
            let flow = react_at.is_some()
                && overshoot_px.is_none()
                && avail_now <= FLOW_MAX_AVAIL_MS
                && avail_now > 0.5
                && dist > 0.02
                && end_wall > now;
            if flow {
                flow_segs += 1;
                let next_info = seg_iter.peek().map(|&(nsw, new, _, _, nx2, ny2, nreact, nover)| {
                    (
                        new.saturating_duration_since(nsw).as_secs_f64() * 1000.0,
                        nx2,
                        ny2,
                        nreact.is_some(),
                        nover.is_some(),
                    )
                });
                let (nx2, ny2, next_flow) = match next_info {
                    Some((nd, nx, ny, nn, nover)) => {
                        (nx, ny, nn && !nover && nd <= FLOW_MAX_AVAIL_MS)
                    }
                    None => (x2, y2, false),
                };
                let p_prev = flow_prev.unwrap_or((sx0, sy0));
                let m0 = if flow_prev.is_some() {
                    ((x2 - p_prev.0) * 0.5, (y2 - p_prev.1) * 0.5)
                } else {
                    ((x2 - sx0) * 0.15, (y2 - sy0) * 0.15)
                };
                let m1 = if next_flow {
                    ((nx2 - sx0) * 0.5, (ny2 - sy0) * 0.5)
                } else {
                    (0.0, 0.0)
                };
                let f_start = now;
                let mut next_t = f_start;
                while !stop.load(Ordering::Relaxed) {
                    let nowf = Instant::now();
                    if sched.in_spinner(nowf) {
                        break;
                    }
                    let ph = nowf.saturating_duration_since(f_start).as_secs_f64() * 1000.0
                        / avail_now;
                    if ph >= 1.0 {
                        break;
                    }
                    let u = ph.clamp(0.0, 1.0);
                    let u2 = u * u;
                    let u3 = u2 * u;
                    let h00 = 2.0 * u3 - 3.0 * u2 + 1.0;
                    let h10 = u3 - 2.0 * u2 + u;
                    let h01 = -2.0 * u3 + 3.0 * u2;
                    let h11 = u3 - u2;
                    let mut x = h00 * sx0 + h10 * m0.0 + h01 * x2 + h11 * m1.0;
                    let mut y = h00 * sy0 + h10 * m0.1 + h01 * y2 + h11 * m1.1;
                    let tsec = (nowf - t_origin).as_secs_f64();
                    let amp = cfg.move_tremor_px.max(0.8) * 1.2;
                    let (nx, ny) = tremor.sample(tsec, &mut rng);
                    x += amp * nx;
                    y += amp * ny;
                    emit(x, y, &mut cur);
                    // Steady frame pacing: after a late wake, re-anchor to the
                    // current time instead of sending a burst of catch-up moves.
                    next_t += frame_dur;
                    let after = Instant::now();
                    if next_t < after {
                        next_t = after + frame_dur;
                    }
                    if next_t >= end_wall {
                        if !sleep_until(end_wall, stop) {
                            return;
                        }
                        break;
                    }
                    if !sleep_until(next_t, stop) {
                        return;
                    }
                }
                let nowf = Instant::now();
                if !sched.in_spinner(nowf) {
                    emit(x2, y2, &mut cur);
                }
                // Keep the start point: on the next glide segment it gives
                // the true tangent through this note (central difference).
                flow_prev = Some((sx0, sy0));
                drift_check(x2, y2, &mut last_drift_log, &mut drift_logs);
                continue;
            }
            flow_prev = None;
            let mut t_start = now;
            let avail_ms = end_wall.saturating_duration_since(t_start).as_secs_f64() * 1000.0;
            // Speed ceiling: 10 px/ms is the normal limit. Fast maps need
            // more; there the ceiling follows the segment (15% above its
            // average speed) so the cursor still arrives on time, and the
            // move stays an eased curve instead of a teleport. A segment
            // that is already overdue gets a short bounded catch-up move.
            let mut vmax = HUMAN_MAX_SPEED_PX_MS;
            let mut t_end = if dist <= 0.05 {
                // No real travel (holding on target): just wait for the waypoint.
                if end_wall > t_start {
                    end_wall
                } else {
                    t_start
                }
            } else if end_wall <= t_start {
                // Already overdue: get there at once with a short catch-up
                // move. Short (2 ms) path segments are not stretched: the
                // eased loop below finishes any move shorter than one frame
                // at once, so dense streams never build up a lag.
                let catch_ms = (dist / (HUMAN_MAX_SPEED_PX_MS * 0.92)).max(1.0);
                t_start + Duration::from_secs_f64(catch_ms / 1000.0)
            } else {
                vmax = vmax.max(dist / avail_ms * 1.15);
                end_wall
            };
            // Human timing is not uniform: sometimes the cursor leaves a bit
            // late and flicks faster, sometimes it moves slower and settles
            // early on the note. It is still on target in time for the press.
            if t_end == end_wall && avail_ms >= 60.0 && dist > 25.0 {
                let roll = rng.unit();
                if roll < 0.32 {
                    let delay = rng.range(6.0, (avail_ms * 0.18).min(26.0));
                    let wake = t_start + Duration::from_secs_f64(delay / 1000.0);
                    if !sleep_until(wake, stop) {
                        return;
                    }
                    t_start = Instant::now();
                    if !sched.in_spinner(t_start) && end_wall > t_start {
                        if let Some(p) = input::cursor_pos() {
                            cur = Some(p);
                        }
                    }
                } else if roll < 0.72 {
                    let early = rng.range(5.0, (avail_ms * 0.22).min(34.0));
                    t_end = shift_ms(end_wall, -early);
                }
                if t_end > t_start {
                    let tot = t_end.saturating_duration_since(t_start).as_secs_f64() * 1000.0;
                    vmax = vmax.max(dist / tot.max(1e-6) * 1.15);
                } else {
                    t_end = t_start + Duration::from_millis(1);
                }
            }
            let total_ms = t_end.saturating_duration_since(t_start).as_secs_f64() * 1000.0;
            let (ux, uy) = if dist > 1e-6 {
                (dx / dist, dy / dist)
            } else {
                (1.0, 0.0)
            };
            let (px, py) = (-uy, ux);
            // Lateral bow: every move is curved, never a plain straight line.
            // Long jumps get wide arcs; some moves take an S-shape or hook in
            // diagonally from the side instead of entering straight on.
            let side = if rng.unit() < 0.5 { 1.0 } else { -1.0 };
            let (bow_mag, cap) = if dist_osu < 8.0 {
                (rng.range(1.2, 4.0), 6.0)
            } else if dist > 260.0 {
                (rng.range(0.055, 0.15) * dist, 140.0)
            } else {
                (rng.range(0.035, 0.10) * dist, 75.0)
            };
            let bow = (bow_mag * side).clamp(-cap, cap);
            let shape_roll = rng.unit();
            let (b1, b2) = if shape_roll < 0.30 {
                // S-shaped path.
                (bow, -bow * rng.range(0.35, 0.85))
            } else if shape_roll < 0.62 {
                // Hook / diagonal entry: enters the note from the side.
                (bow * rng.range(0.25, 0.55), bow * rng.range(1.0, 1.6))
            } else {
                (bow * rng.range(0.75, 1.15), bow * rng.range(0.45, 1.0))
            };
            // Notes marked for it overshoot past the aim point, then make a
            // quick micro-adjust back to it (the edge-near point).
            let ov_amt = overshoot_px.unwrap_or(0.0).clamp(0.0, dist * 0.65 + 8.0);
            let overshoot = if ov_amt > 2.0 && t_end == end_wall && total_ms >= 55.0 {
                Some(ov_amt)
            } else {
                None
            };
            let split = match overshoot {
                Some(_) => rng.range(0.68, 0.82),
                None => 1.0,
            };
            let (ex, ey) = match overshoot {
                Some(ov) => (
                    x2 + ux * ov + px * rng.range(-4.0, 4.0),
                    y2 + uy * ov + py * rng.range(-4.0, 4.0),
                ),
                None => (x2, y2),
            };
            let p0 = (sx0, sy0);
            let p3 = (ex, ey);
            let mdx = ex - sx0;
            let mdy = ey - sy0;
            let p1 = (sx0 + mdx * 0.30 + px * b1, sy0 + mdy * 0.30 + py * b1);
            let p2 = (sx0 + mdx * 0.70 + px * b2, sy0 + mdy * 0.70 + py * b2);
            let main_dist = mdx.hypot(mdy);
            // Deceleration varies per move: sharper stops (b about 1.0-1.7)
            // instead of always the perfect slow-in of minimum jerk.
            let shape_b = rng.range(1.0, 2.0);
            // Sometimes slow down in the middle of a long move to read the map.
            let (dip, dip_center) =
                if total_ms >= 140.0 && dist > 140.0 && rng.unit() < 0.40 {
                    (rng.range(0.45, 0.82), rng.range(0.40, 0.62))
                } else {
                    (0.0, 0.5)
                };
            let table = human_profile_dip(
                main_dist,
                total_ms * split,
                vmax,
                shape_b,
                dip,
                dip_center,
            );
            let mut next_t = t_start;
            while !stop.load(Ordering::Relaxed) {
                let now = Instant::now();
                if sched.in_spinner(now) {
                    break;
                }
                let phase =
                    now.saturating_duration_since(t_start).as_secs_f64() * 1000.0 / total_ms;
                if phase >= 1.0 {
                    break;
                }
                let (mut x, mut y) = if phase < split {
                    let u = profile_at(&table, phase / split);
                    bezier3(p0, p1, p2, p3, u)
                } else {
                    let cs = smooth_easing((phase - split) / (1.0 - split));
                    (ex + (x2 - ex) * cs, ey + (y2 - ey) * cs)
                };
                // Hand tremor, a little lighter as the cursor settles.
                let tsec = (now - t_origin).as_secs_f64();
                let amp = cfg.move_tremor_px.max(0.8) * 1.5 * (1.15 - 0.55 * phase);
                let (nx, ny) = tremor.sample(tsec, &mut rng);
                x += amp * nx;
                y += amp * ny;
                emit(x, y, &mut cur);
                // Steady frame pacing: after a late wake, re-anchor to the
                // current time instead of sending a burst of catch-up moves.
                next_t += frame_dur;
                let after = Instant::now();
                if next_t < after {
                    next_t = after + frame_dur;
                }
                if next_t >= t_end {
                    if !sleep_until(t_end, stop) {
                        return;
                    }
                    break;
                }
                if !sleep_until(next_t, stop) {
                    return;
                }
            }
            let now = Instant::now();
            if !sched.in_spinner(now) {
                emit(x2, y2, &mut cur);
            }
            drift_check(x2, y2, &mut last_drift_log, &mut drift_logs);
            continue;
        }
        flow_prev = None;

        // Arc only on relaxed, long moves. Fast jumps and streams go straight.
        let dur = end_wall.saturating_duration_since(now);
        if dur.is_zero() {
            if !sched.in_spinner(now) {
                emit(x2, y2, &mut cur);
            }
            continue;
        }
        let seg_ms = dur.as_secs_f64() * 1000.0;
        let seg_speed = dist / seg_ms.max(1e-6);
        let fast_jump =
            seg_ms < cfg.fast_jump_threshold_ms || seg_speed > cfg.max_jump_speed_px_ms;
        let curve_on = cfg.arc_mode
            && dist_osu >= cfg.arc_stream_thresh_px
            && !fast_jump
            && !sched.in_slider_or_spinner(start_wall);
        let mut bow_amp = 0.0;
        let mut perp_x = 0.0;
        let mut perp_y = 0.0;
        if curve_on && dist > 1e-6 {
            bow_amp = cfg.arc_amplitude.min(4.0 + dist * 0.020);
            bow_amp *= rng.range(0.40, 0.85) * if rng.unit() < 0.5 { 1.0 } else { -1.0 };
            perp_x = -dy / dist;
            perp_y = dx / dist;
        }

        // Arrive by end_wall. If we started late, phase runs 0->1 quickly.
        let t_start = now;
        let t_end = end_wall;
        let total_dur = (t_end - t_start).as_secs_f64();
        let mut frame: u32 = 0;
        while !stop.load(Ordering::Relaxed) {
            now = Instant::now();
            if sched.in_spinner(now) {
                break;
            }
            let phase = ((now - t_start).as_secs_f64() / total_dur).clamp(0.0, 1.0);
            if phase >= 1.0 {
                break;
            }
            let eased = smooth_easing(phase);
            let mut x = sx0 + dx * eased;
            let mut y = sy0 + dy * eased;
            if curve_on {
                let wobble = bow_amp * (PI * phase).sin();
                x += perp_x * wobble;
                y += perp_y * wobble;
            }
            if cfg.human_move && !sched.in_slider_or_spinner(now) {
                let tsec = (now - t_origin).as_secs_f64();
                let amp = cfg.move_tremor_px * 1.4 * (1.0 - 0.75 * phase);
                let (nx, ny) = tremor.sample(tsec, &mut rng);
                x += amp * nx;
                y += amp * ny;
            }
            emit(x, y, &mut cur);
            frame += 1;
            let target_t = t_start + frame_dur * frame;
            if target_t >= t_end {
                break;
            }
            if !sleep_until(target_t, stop) {
                return;
            }
        }

        // Land exactly unless the spinner took over.
        let now = Instant::now();
        if !sched.in_spinner(now) {
            emit(x2, y2, &mut cur);
        }
        drift_check(x2, y2, &mut last_drift_log, &mut drift_logs);
    }
    debug::log(format!(
        "cursor_worker done: segs={seg_index} flow_segs={flow_segs} late_segs={late_segs} instant_segs={instant_segs} drift_logs={drift_logs} elapsed_ms={:.1}",
        cw_start.elapsed().as_secs_f64() * 1000.0
    ));
}

fn key_worker(
    sched: &Schedule,
    pf: Playfield,
    rate: f64,
    cfg: &BotTiming,
    stop: &AtomicBool,
    shift: &AtomicI64,
    seed: u64,
) {
    let (cx_spin, cy_spin) = pf.osu_to_screen(OSU_W / 2.0, OSU_H / 2.0);
    let mut rng = SplitMix64::new(seed | 1);
    let kw_start = Instant::now();
    let mut key_index = 0usize;
    for ev in &sched.keys {
        if stop.load(Ordering::Relaxed) {
            debug::log(format!("key_worker: stop before key#{key_index}"));
            return;
        }
        if !sleep_until_shifted(ev.press, shift, stop) {
            debug::log(format!("key_worker: stop sleeping for key#{key_index}"));
            return;
        }
        let scan = cfg.click_scancodes[ev.key % 2];
        // Apply the clock shift that is active at the press.
        let shift_us = shift.load(Ordering::Relaxed);
        let press = shifted(ev.press, shift_us);
        let end = ev.end.map(|e| shifted(e, shift_us));
        {
            let due_ms = if press >= kw_start {
                press.duration_since(kw_start).as_secs_f64() * 1000.0
            } else {
                -kw_start.duration_since(press).as_secs_f64() * 1000.0
            };
            let late_ms = Instant::now().saturating_duration_since(press).as_secs_f64() * 1000.0;
            let actual = input::cursor_pos();
            let (err, act) = match actual {
                Some((ax, ay)) => (
                    ((ax - ev.target.0).powi(2) + (ay - ev.target.1).powi(2)).sqrt(),
                    format!("({ax:.0},{ay:.0})"),
                ),
                None => (-1.0, "(none)".to_owned()),
            };
            // Log the first 400 keys plus any key that fires late or with the
            // cursor off target (keeps the log small but catches problems).
            if key_index < 400 || late_ms > 2.0 || err > 22.0 {
                debug::log(format!(
                    "key#{key_index}: due_rel_start_ms={due_ms:.1} late_ms={late_ms:.1} key={scan:#x} kind={:?} target=({:.0},{:.0}) actual={} err={err:.1}px",
                    ev.kind, ev.target.0, ev.target.1, act
                ));
            }
        }
        key_index += 1;
        input::key_down(scan);
        let mut stopped = false;
        match ev.kind {
            KeyKind::Spinner => {
                if let Some(end) = end {
                    do_spinner(cx_spin, cy_spin, end, rate, cfg, stop, &mut rng);
                    stopped = stop.load(Ordering::Relaxed);
                }
            }
            KeyKind::Slider => {
                if let Some(end) = end {
                    if !sleep_until(end, stop) {
                        stopped = true;
                    }
                }
            }
            KeyKind::Circle { hold } => {
                if !sleep_until(press + hold, stop) {
                    stopped = true;
                }
            }
        }
        input::key_up(scan);
        if stopped {
            return;
        }
    }
}

/// Play the schedule on a background-friendly blocking call. Spawns the
/// cursor and key workers and returns once both have finished.
pub fn run_play(objects: Arc<Vec<HitObject>>, params: PlayParams, stop: Arc<AtomicBool>) {
    input::ensure_timer_resolution();
    let now = Instant::now();
    let sync_in_ms = if params.sync_wall >= now {
        params.sync_wall.duration_since(now).as_secs_f64() * 1000.0
    } else {
        -now.duration_since(params.sync_wall).as_secs_f64() * 1000.0
    };
    let pf_dbg = Playfield::from_timing(&params.timing);
    debug::log(format!(
        "run_play: objects={} first_note_ms={:.1} sync_wall_rel_now_ms={:.1} rate={:.3} hw=({:.1},{:.1},{:.1}) plan={} classic={} human_like={} screen={}x{} pf=(l={:.1},t={:.1},w={:.1},h={:.1})",
        objects.len(),
        params.first_note_ms,
        sync_in_ms,
        params.rate,
        params.hit_window.great,
        params.hit_window.ok,
        params.hit_window.meh,
        if params.plan.is_some() { "target" } else { "perfect" },
        params.classic,
        params.timing.human_like,
        params.timing.screen_w,
        params.timing.screen_h,
        pf_dbg.left,
        pf_dbg.top,
        pf_dbg.width,
        pf_dbg.height,
    ));
    for (i, o) in objects.iter().take(6).enumerate() {
        let (tx, ty) = pf_dbg.osu_to_screen(o.x as f64, o.y as f64);
        debug::log(format!(
            "  obj[{i}] t={} end={:?} osu=({},{}) screen=({:.1},{:.1}) kind={}",
            o.time_ms, o.end_time_ms, o.x, o.y, tx, ty, o.kind
        ));
    }
    let sched = build_schedule(&objects, &params);
    {
        let n = Instant::now();
        let rel = |t: Instant| -> f64 {
            if t >= n {
                t.duration_since(n).as_secs_f64() * 1000.0
            } else {
                -n.duration_since(t).as_secs_f64() * 1000.0
            }
        };
        debug::log(format!(
            "schedule: path={} keys={} spinners={} sliders={} first_point_rel_now_ms={:.1} first_key_rel_now_ms={:.1} last_key_rel_now_ms={:.1}",
            sched.path.len(),
            sched.keys.len(),
            sched.spinner_periods.len(),
            sched.slider_periods.len(),
            sched.path.first().map(|p| rel(p.wall)).unwrap_or(0.0),
            sched.keys.first().map(|k| rel(k.press)).unwrap_or(0.0),
            sched.keys.last().map(|k| rel(k.press)).unwrap_or(0.0),
        ));
    }
    let pf = Playfield::from_timing(&params.timing);
    let timing = params.timing.clone();
    let rate = if params.rate > 0.0 { params.rate } else { 1.0 };
    let seed = params.seed;

    // Clock shift (microseconds) applied to every pending deadline; the sync
    // worker moves it when Tosu's live clock jumps away from the schedule.
    let shift = AtomicI64::new(0);
    let done = AtomicBool::new(false);
    let sync_wall = params.sync_wall;
    let first_note_ms = params.first_note_ms;
    std::thread::scope(|scope| {
        let stop_c = Arc::clone(&stop);
        let sched_ref = &sched;
        let timing_ref = &timing;
        let shift_c = &shift;
        let cursor = scope.spawn(move || {
            cursor_worker(
                sched_ref,
                pf,
                timing_ref,
                &stop_c,
                seed ^ 0x9E37_79B9_7F4A_7C15,
                shift_c,
            );
        });
        let stop_k = Arc::clone(&stop);
        let shift_k = &shift;
        let key = scope.spawn(move || {
            key_worker(
                sched_ref,
                pf,
                rate,
                timing_ref,
                &stop_k,
                shift_k,
                seed ^ 0xA5A5_5A5A_C3C3_3C3C,
            );
        });
        let shift_s = &shift;
        let done_s = &done;
        let stop_s: &AtomicBool = &stop;
        let sync = scope.spawn(move || {
            sync_worker(sync_wall, first_note_ms, rate, shift_s, done_s, stop_s);
        });
        let _ = cursor.join();
        let _ = key.join();
        done.store(true, Ordering::Relaxed);
        let _ = sync.join();
    });
}

// ─────────────────────────── Tests ───────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osu::parse_osu_text;

    fn circle(t: i64, x: i64, y: i64) -> HitObject {
        HitObject {
            time_ms: t,
            end_time_ms: None,
            x,
            y,
            end_x: x,
            end_y: y,
            is_slider: false,
            is_spinner: false,
            slider_repeats: 1,
            curve: Vec::new(),
            arc_cum: Vec::new(),
            arc_total: 0.0,
            kind: "c",
        }
    }

    fn test_cfg() -> BotTiming {
        BotTiming {
            human_tap: false,
            human_move: false,
            ..BotTiming::default()
        }
    }

    fn params(sync_wall: Instant, plan: Option<Vec<Judgement>>, cfg: BotTiming) -> PlayParams {
        PlayParams {
            sync_wall,
            first_note_ms: 1000.0,
            rate: 1.0,
            ar: 9.0,
            cs: 5.0,
            hit_window: HitWindow {
                great: 30.0,
                ok: 60.0,
                meh: 90.0,
            },
            plan,
            classic: false,
            timing: cfg,
            seed: 7,
        }
    }

    fn ms_from(base: Instant, t: Instant) -> f64 {
        t.saturating_duration_since(base).as_secs_f64() * 1000.0
    }

    #[test]
    fn playfield_mapping_roundtrips() {
        let pf = Playfield::new(1920.0, 1080.0, 0.80, 0.095, 15.0);
        assert!((pf.height - 864.0).abs() < 1e-9);
        assert!((pf.width - 1152.0).abs() < 1e-9);
        assert!((pf.left - 384.0).abs() < 1e-9);
        assert!((pf.top - 117.6).abs() < 1e-9);
        let (sx, sy) = pf.osu_to_screen(256.0, 192.0);
        assert!((sx - 960.0).abs() < 1e-9);
        assert!((sy - (117.6 + 432.0)).abs() < 1e-9);
        let (ox, oy) = pf.screen_to_osu(sx, sy);
        assert!((ox - 256.0).abs() < 1e-9);
        assert!((oy - 192.0).abs() < 1e-9);
    }

    #[test]
    fn perfect_schedule_taps_every_object() {
        let objs = vec![circle(1000, 100, 100), circle(1500, 200, 100), circle(2000, 300, 100)];
        let base = Instant::now();
        let sched = build_schedule(&objs, &params(base, None, test_cfg()));
        assert_eq!(sched.keys.len(), 3);
        assert_eq!(sched.keys[0].key, 0);
        assert_eq!(sched.keys[1].key, 1);
        assert_eq!(sched.keys[2].key, 0);
        // First note wall = sync_wall (first_note_ms == 1000).
        assert!((ms_from(base, sched.keys[0].press) - 0.0).abs() < 1e-6);
        assert!((ms_from(base, sched.keys[1].press) - 500.0).abs() < 1e-6);
        assert!((ms_from(base, sched.keys[2].press) - 1000.0).abs() < 1e-6);
        assert!(matches!(sched.keys[0].kind, KeyKind::Circle { .. }));
    }

    #[test]
    fn target_counts_are_encoded_in_the_schedule() {
        let objs = vec![
            circle(1000, 100, 100),
            circle(1400, 200, 100),
            circle(1800, 300, 100),
            circle(2200, 400, 100),
            circle(2600, 200, 200),
        ];
        let plan = vec![
            Judgement::Great,
            Judgement::Ok,
            Judgement::Miss,
            Judgement::Meh,
            Judgement::Great,
        ];
        let base = Instant::now();
        let sched = build_schedule(&objs, &params(base, Some(plan), test_cfg()));
        assert_eq!(sched.keys.len(), 4, "missed circle has no tap");
        // Ok on the 1400 ms circle: early midpoint of (30, 60) = -45 ms.
        let t_ok = ms_from(base, sched.keys[1].press);
        assert!((t_ok - (400.0 - 45.0)).abs() < 1e-6, "ok tap at {t_ok}");
        // Meh on the 2200 ms circle: early midpoint of (60, 90) = -75 ms.
        let t_meh = ms_from(base, sched.keys[2].press);
        assert!((t_meh - (1200.0 - 75.0)).abs() < 1e-6, "meh tap at {t_meh}");
        assert!((ms_from(base, sched.keys[3].press) - 1600.0).abs() < 1e-6);
    }

    #[test]
    fn anchor_after_missed_circle_uses_late_side() {
        // Circle at 1000 is missed; next circle at 1030 wants Ok.
        // Early tap (1030 - 45 = 985) would be before the missed circle's
        // start (1000) and swallowed by note lock -> must use +45 instead.
        let objs = vec![circle(1000, 100, 100), circle(1030, 200, 100)];
        let plan = vec![Judgement::Miss, Judgement::Ok];
        let base = Instant::now();
        let sched = build_schedule(&objs, &params(base, Some(plan), test_cfg()));
        assert_eq!(sched.keys.len(), 1);
        let t = ms_from(base, sched.keys[0].press);
        assert!((t - (30.0 + 45.0)).abs() < 1e-6, "tap at {t}");
    }

    #[test]
    fn resync_converges_and_does_not_run_away() {
        // Game clock 26 ms behind the schedule: shift the deadlines +26 ms
        // once, then the same drift needs no further correction.
        let want = shift_from_mean_offset(0, -26.0, 1.0, RESYNC_MIN_DELTA_US).expect("correction");
        assert_eq!(want, 26_000);
        assert_eq!(shift_from_mean_offset(want, -26.0, 1.0, RESYNC_MIN_DELTA_US), None);
        // Small noise (2 ms) never moves the clocks.
        assert_eq!(shift_from_mean_offset(0, 2.5, 1.0, RESYNC_MIN_DELTA_US), None);
        // Game clock 5 s ahead (loading stall): shift 5 s earlier, then steady.
        let want = shift_from_mean_offset(0, 5_000.0, 1.0, RESYNC_MIN_DELTA_US).expect("jump correction");
        assert_eq!(want, -5_000_000);
        assert_eq!(shift_from_mean_offset(want, 5_000.0, 1.0, RESYNC_MIN_DELTA_US), None);
        // Playback rate 1.5: 90 map ms ahead = 60 real ms ahead.
        let want = shift_from_mean_offset(0, 90.0, 1.5, RESYNC_MIN_DELTA_US).expect("rate correction");
        assert_eq!(want, -60_000);
        assert_eq!(shift_from_mean_offset(want, 90.0, 1.5, RESYNC_MIN_DELTA_US), None);
    }

    #[test]
    fn meh_fits_before_a_miss_in_a_stream() {
        // Fast stream (83 ms gaps, hw 30/60/90): a Meh on the second circle
        // has no room before a pressed third circle, but the third circle is
        // a Miss (no tap), so the Meh can be tapped late (+75 ms) and the
        // fourth circle still stays on time.
        let objs = vec![
            circle(1000, 60, 60),
            circle(1083, 200, 60),
            circle(1166, 60, 200),
            circle(1249, 200, 200),
        ];
        let plan = vec![
            Judgement::Great,
            Judgement::Meh,
            Judgement::Miss,
            Judgement::Great,
        ];
        let base = Instant::now();
        let sched = build_schedule(&objs, &params(base, Some(plan.clone()), test_cfg()));
        assert_eq!(sched.planned, plan);
        assert_eq!(sched.keys.len(), 3, "missed circle has no tap");
        let t_meh = ms_from(base, sched.keys[1].press);
        assert!((t_meh - 158.0).abs() < 1e-6, "meh tap at {t_meh}");
        let t_last = ms_from(base, sched.keys[2].press);
        assert!((t_last - 249.0).abs() < 3.0, "last tap at {t_last}");
    }

    #[test]
    fn anchors_never_press_before_previous_press() {
        // 1000 missed; 1030 wants Ok, 1060 wants Meh. There are too few
        // circles for both: the Ok has no room and no donor, so it is played
        // as a Great (30 ms); the Meh still takes its late side (+75 = 135).
        let objs = vec![circle(1000, 100, 100), circle(1030, 200, 100), circle(1060, 300, 100)];
        let plan = vec![Judgement::Miss, Judgement::Ok, Judgement::Meh];
        let base = Instant::now();
        let sched = build_schedule(&objs, &params(base, Some(plan), test_cfg()));
        assert_eq!(sched.keys.len(), 2);
        let t0 = ms_from(base, sched.keys[0].press);
        let t1 = ms_from(base, sched.keys[1].press);
        assert!((t0 - 30.0).abs() < 1e-6, "first tap at {t0}");
        assert!((t1 - 135.0).abs() < 1e-6, "meh tap at {t1}");
        assert!(t1 >= t0 + 2.4, "meh tap {t1} must follow first tap {t0}");
        // Inside the requested windows: Great at 0, Meh (60..90 ms).
        assert!((t1 - 60.0) > 60.0 && (t1 - 60.0) < 90.0);
    }

    #[test]
    fn anchors_never_press_before_previous_press_with_room() {
        // 1000 missed; 1030 wants Ok, 1600 wants Meh (room for a late Ok):
        // the Ok goes late (+45 = 1075) after the miss, the Meh stays early
        // (1600 - 75 = 1525) and the presses never overlap.
        let objs = vec![circle(1000, 100, 100), circle(1030, 200, 100), circle(1600, 300, 100)];
        let plan = vec![Judgement::Miss, Judgement::Ok, Judgement::Meh];
        let base = Instant::now();
        let sched = build_schedule(&objs, &params(base, Some(plan), test_cfg()));
        assert_eq!(sched.keys.len(), 2);
        let t0 = ms_from(base, sched.keys[0].press);
        let t1 = ms_from(base, sched.keys[1].press);
        assert!((t0 - 75.0).abs() < 1e-6, "ok tap at {t0}");
        assert!((t1 - 525.0).abs() < 1e-6, "meh tap at {t1}");
        assert!(t1 >= t0 + 2.4, "meh tap {t1} must follow ok tap {t0}");
    }

    #[test]
    fn ok_after_slider_waits_for_release() {
        // Slider 1000..1500 (held until 1500), circle at 1520 wants Ok
        // (off 45): the early tap (1475) falls inside the slider hold, so the
        // Ok must use the late side (+45 = 1565) and the cursor must stay on
        // the circle until that press.
        let text = "\
osu file format v14

[General]
SliderMultiplier:1.4

[TimingPoints]
0,500,4,2,1,100,1,0

[HitObjects]
100,100,1000,2,0,L|200:100,1,140
200,100,1520,1,0,0:0:0:0:
200,100,1900,1,0,0:0:0:0:
";
        let objs = parse_osu_text(text);
        assert_eq!(objs.len(), 3);
        let plan = vec![Judgement::Great, Judgement::Ok, Judgement::Great];
        let base = Instant::now();
        let sched = build_schedule(&objs, &params(base, Some(plan), test_cfg()));
        assert_eq!(sched.keys.len(), 3);
        let ok_at = ms_from(base, sched.keys[1].press);
        assert!((ok_at - 565.0).abs() < 1e-6, "ok tap at {ok_at}");
        let target = sched.keys[1].target;
        let holds_on_target = sched
            .path
            .iter()
            .any(|p| p.wall == sched.keys[1].press && (p.x - target.0).abs() < 1e-6 && (p.y - target.1).abs() < 1e-6);
        assert!(holds_on_target, "cursor must stay on the circle until the late press");
    }

    #[test]
    fn ok_moves_to_a_free_object_when_no_side_fits() {
        // Circles at 1000, 1040, 1080, 1500. The Ok planned for 1040 cannot
        // be played early (stream gap) nor late (next note 40 ms later), so
        // it moves to 1080 (late side, +45 = 1125). Counts stay the same.
        let objs = vec![
            circle(1000, 100, 100),
            circle(1040, 200, 100),
            circle(1080, 300, 100),
            circle(1500, 400, 100),
        ];
        let plan = vec![
            Judgement::Great,
            Judgement::Ok,
            Judgement::Great,
            Judgement::Great,
        ];
        let base = Instant::now();
        let sched = build_schedule(&objs, &params(base, Some(plan), test_cfg()));
        assert_eq!(sched.keys.len(), 4);
        let presses: Vec<f64> = sched.keys.iter().map(|k| ms_from(base, k.press)).collect();
        assert!((presses[0] - 0.0).abs() < 1e-6, "{presses:?}");
        assert!((presses[1] - 40.0).abs() < 1e-6, "{presses:?}");
        assert!((presses[2] - 125.0).abs() < 1e-6, "{presses:?}");
        assert!((presses[3] - 500.0).abs() < 1e-6, "{presses:?}");
    }

    #[test]
    fn classic_mod_moves_ok_from_slider_to_circle() {
        // Classic mod: a slider head press inside the largest window is only a
        // tick hit, and the slider becomes Great when all nested objects are
        // hit. Timing can't make a slider Ok, so the Ok moves to a circle.
        let text = "\
osu file format v14

[General]
SliderMultiplier:1.4

[TimingPoints]
0,500,4,2,1,100,1,0

[HitObjects]
100,100,1000,2,0,L|200:100,1,70
300,300,1500,1,0,0:0:0:0:
400,300,1800,1,0,0:0:0:0:
";
        let objs = parse_osu_text(text);
        assert_eq!(objs.len(), 3);
        let plan = vec![Judgement::Ok, Judgement::Great, Judgement::Great];
        let base = Instant::now();
        let mut p = params(base, Some(plan.clone()), test_cfg());
        p.classic = true;
        let sched = build_schedule(&objs, &p);
        let presses: Vec<f64> = sched.keys.iter().map(|k| ms_from(base, k.press)).collect();
        // Slider is a normal Great (0), the Ok is played early on the circle
        // at 1500 (1500 - 45 = 1455 -> 455 ms), last circle at 800.
        assert_eq!(presses.len(), 3, "{presses:?}");
        assert!((presses[0] - 0.0).abs() < 1e-6, "{presses:?}");
        assert!((presses[1] - 455.0).abs() < 1e-6, "{presses:?}");
        assert!((presses[2] - 800.0).abs() < 1e-6, "{presses:?}");
        assert!(matches!(sched.keys[0].kind, KeyKind::Slider));
        assert!(matches!(sched.keys[1].kind, KeyKind::Circle { .. }));

        // Without Classic the Ok stays on the slider head (it is the first
        // object, so the early side is in the past and the late side is used).
        let mut p2 = params(base, Some(plan), test_cfg());
        p2.classic = false;
        let sched2 = build_schedule(&objs, &p2);
        let presses2: Vec<f64> = sched2.keys.iter().map(|k| ms_from(base, k.press)).collect();
        assert_eq!(presses2.len(), 3, "{presses2:?}");
        assert!((presses2[0] - 45.0).abs() < 1e-6, "{presses2:?}");
        assert!((presses2[1] - 500.0).abs() < 1e-6, "{presses2:?}");
    }

    #[test]
    fn human_move_profile_is_smooth_and_speed_capped() {
        // Minimum-jerk reach: symmetric, ends at 1, peak speed 1.875x average.
        let t = human_profile(300.0, 150.0, HUMAN_MAX_SPEED_PX_MS);
        assert!((t[HUMAN_PROFILE_STEPS] - 1.0).abs() < 1e-9);
        assert!((t[HUMAN_PROFILE_STEPS / 2] - 0.5).abs() < 1e-9);
        for w in t.windows(2) {
            assert!(w[1] >= w[0] - 1e-12, "profile must never move backwards");
        }
        let step_ms = 150.0 / HUMAN_PROFILE_STEPS as f64;
        let peak = (0..HUMAN_PROFILE_STEPS)
            .map(|i| (t[i + 1] - t[i]) * 300.0 / step_ms)
            .fold(0.0f64, f64::max);
        assert!((peak - 1.875 * 2.0).abs() < 0.05, "peak {peak}");

        // Fast flick (565 px in 75 ms): speed is capped at the human ceiling
        // and the move still covers the full distance.
        let f = human_profile(565.0, 75.0, HUMAN_MAX_SPEED_PX_MS);
        assert!((f[HUMAN_PROFILE_STEPS] - 1.0).abs() < 1e-6);
        let step_ms = 75.0 / HUMAN_PROFILE_STEPS as f64;
        let peak = (0..HUMAN_PROFILE_STEPS)
            .map(|i| (f[i + 1] - f[i]) * 565.0 / step_ms)
            .fold(0.0f64, f64::max);
        assert!(peak <= HUMAN_MAX_SPEED_PX_MS + 0.05, "peak {peak}");
        assert!(peak > HUMAN_MAX_SPEED_PX_MS * 0.9, "peak {peak}");
        let first = (f[1] - f[0]) * 565.0 / step_ms;
        let last = (f[HUMAN_PROFILE_STEPS] - f[HUMAN_PROFILE_STEPS - 1]) * 565.0 / step_ms;
        assert!(
            first < peak * 0.6 && last < peak * 0.6,
            "first {first} last {last} peak {peak}"
        );

        // Curved path helper: passes through both ends and bows off the line.
        let a = bezier3((0.0, 0.0), (10.0, 20.0), (30.0, 20.0), (40.0, 0.0), 0.0);
        let b = bezier3((0.0, 0.0), (10.0, 20.0), (30.0, 20.0), (40.0, 0.0), 1.0);
        let m = bezier3((0.0, 0.0), (10.0, 20.0), (30.0, 20.0), (40.0, 0.0), 0.5);
        assert!(a.0.abs() < 1e-9 && a.1.abs() < 1e-9);
        assert!((b.0 - 40.0).abs() < 1e-9 && b.1.abs() < 1e-9);
        assert!((m.0 - 20.0).abs() < 1e-9 && m.1 > 10.0);
    }

    #[test]
    fn miss_moves_out_of_a_dense_stream() {
        // Four circles in a tight stream (hit areas overlap), then a jump.
        // A Miss on the second circle would take the next press late and
        // turn into an Ok, so it moves to the last circle of the stream.
        let objs = vec![
            circle(1000, 100, 100),
            circle(1062, 104, 116),
            circle(1124, 108, 132),
            circle(1186, 112, 148),
            circle(1400, 300, 300),
            circle(1600, 400, 400),
        ];
        let plan = vec![
            Judgement::Great,
            Judgement::Miss,
            Judgement::Great,
            Judgement::Great,
            Judgement::Great,
            Judgement::Great,
        ];
        let base = Instant::now();
        let sched = build_schedule(&objs, &params(base, Some(plan), test_cfg()));
        let presses: Vec<f64> = sched.keys.iter().map(|k| ms_from(base, k.press)).collect();
        // obj#1 is a Great again (pressed), obj#3 is the Miss (no key).
        assert_eq!(sched.keys.len(), 5, "{presses:?}");
        assert!((presses[0] - 0.0).abs() < 1e-6, "{presses:?}");
        assert!((presses[1] - 62.0).abs() < 1e-6, "{presses:?}");
        assert!((presses[2] - 124.0).abs() < 1e-6, "{presses:?}");
        assert!((presses[3] - 400.0).abs() < 1e-6, "{presses:?}");
        assert!((presses[4] - 600.0).abs() < 1e-6, "{presses:?}");
    }

    #[test]
    fn miss_stays_when_the_next_note_is_far() {
        let objs = vec![
            circle(1000, 100, 100),
            circle(1400, 300, 300),
            circle(1800, 400, 400),
        ];
        let plan = vec![
            Judgement::Great,
            Judgement::Miss,
            Judgement::Great,
        ];
        let base = Instant::now();
        let sched = build_schedule(&objs, &params(base, Some(plan), test_cfg()));
        let presses: Vec<f64> = sched.keys.iter().map(|k| ms_from(base, k.press)).collect();
        assert_eq!(presses.len(), 2, "{presses:?}");
        assert!((presses[0] - 0.0).abs() < 1e-6, "{presses:?}");
        assert!((presses[1] - 800.0).abs() < 1e-6, "{presses:?}");
    }

    #[test]
    fn ok_after_a_missed_slider_head_uses_the_late_side() {
        // Slider head at 1000 is a Miss (still unjudged). The early Ok press
        // for the circle at 1030 (985 ms) is before the missed head's start
        // time, where lazer's note lock shakes and drops the click, so the
        // Ok must use the late side (1030 + 45 = 1075).
        let text = "\
osu file format v14

[General]
SliderMultiplier:1.4

[TimingPoints]
0,500,4,2,1,100,1,0

[HitObjects]
100,100,1000,2,0,L|200:100,1,70
300,300,1030,1,0,0:0:0:0:
";
        let objs = parse_osu_text(text);
        assert_eq!(objs.len(), 2);
        let plan = vec![Judgement::Miss, Judgement::Ok];
        let base = Instant::now();
        let sched = build_schedule(&objs, &params(base, Some(plan), test_cfg()));
        assert_eq!(sched.keys.len(), 1);
        let at = ms_from(base, sched.keys[0].press);
        assert!((at - 75.0).abs() < 1e-6, "press at {at} ms");
    }

    #[test]
    fn slider_gets_curve_waypoints_and_is_held() {
        let text = "\
osu file format v14

[General]
SliderMultiplier:1.4

[TimingPoints]
0,500,4,2,1,100,1,0

[HitObjects]
100,100,1000,1,0,0:0:0:0:
200,150,2000,2,0,B|300:150|300:250,1,140
";
        let objs = parse_osu_text(text);
        assert_eq!(objs.len(), 2);
        let base = Instant::now();
        let sched = build_schedule(&objs, &params(base, None, test_cfg()));
        assert_eq!(sched.keys.len(), 2);
        let slider_key = &sched.keys[1];
        assert!(matches!(slider_key.kind, KeyKind::Slider));
        let end = slider_key.end.expect("slider release");
        assert_eq!(end, slider_key.press + Duration::from_millis(500));
        assert_eq!(sched.slider_periods.len(), 1);
        // Many curve waypoints between the slider head and its end.
        let in_slider = sched
            .path
            .iter()
            .filter(|p| p.wall >= slider_key.press && p.wall <= end)
            .count();
        assert!(in_slider > 40, "only {in_slider} slider waypoints");
    }

    #[test]
    fn spinner_is_held_until_end_and_skipped_when_missed() {
        let text = "\
osu file format v14

[General]
SliderMultiplier:1.4

[TimingPoints]
0,500,4,2,1,100,1,0

[HitObjects]
100,100,1000,1,0,0:0:0:0:
256,192,2000,12,0,4000,0:0:0:0:
";
        let objs = parse_osu_text(text);
        let base = Instant::now();
        let great = build_schedule(&objs, &params(base, None, test_cfg()));
        assert_eq!(great.keys.len(), 2);
        assert!(matches!(great.keys[1].kind, KeyKind::Spinner));
        assert_eq!(great.spinner_periods.len(), 1);
        assert_eq!(
            great.keys[1].end,
            Some(great.keys[1].press + Duration::from_millis(2000))
        );

        let plan = vec![Judgement::Great, Judgement::Miss];
        let missed = build_schedule(&objs, &params(base, Some(plan), test_cfg()));
        assert_eq!(missed.keys.len(), 1, "missed spinner must not be tapped");
    }

    #[test]
    fn sync_wall_math_matches_original_formula() {
        let cfg = BotTiming::default();
        let base = Instant::now();
        // live == first note, so the first note is happening right now.
        let sync = sync_wall_from_tosu_live(2606.0, 2606.0, 1.0, base, &cfg);
        assert!((base.saturating_duration_since(sync).as_secs_f64() * 1000.0
            - cfg.map_delay_compensation_ms)
            .abs()
            < 1e-6);
        // 600 ms into the song at DT (1.5x): first note happened 400 ms ago.
        let sync = sync_wall_from_tosu_live(3206.0, 2606.0, 1.5, base, &cfg);
        let delta = ms_from(sync, base);
        assert!((delta - (400.0 + cfg.map_delay_compensation_ms)).abs() < 1e-6, "{delta}");
        // Stale snapshot: advancing 100 ms of wall time = 150 ms of song clock.
        let sync = sync_wall_at(
            3206.0,
            2606.0,
            1.5,
            base,
            base + Duration::from_millis(100),
            &cfg,
        );
        let delta = ms_from(sync, base);
        // Advancing the clock and the song position together gives the same
        // absolute sync wall time: first note = base - 400 - 16.
        assert!((delta - (400.0 + cfg.map_delay_compensation_ms)).abs() < 1e-6, "{delta}");
    }

    #[test]
    fn intervals_use_bisect_semantics() {
        let base = Instant::now();
        let periods = vec![
            (base + Duration::from_millis(100), base + Duration::from_millis(200)),
            (base + Duration::from_millis(300), base + Duration::from_millis(400)),
        ];
        assert!(!Schedule::in_interval(base + Duration::from_millis(99), &periods));
        assert!(Schedule::in_interval(base + Duration::from_millis(100), &periods));
        assert!(Schedule::in_interval(base + Duration::from_millis(199), &periods));
        assert!(!Schedule::in_interval(base + Duration::from_millis(200), &periods));
        assert!(Schedule::in_interval(base + Duration::from_millis(350), &periods));
        assert!(!Schedule::in_interval(base + Duration::from_millis(400), &periods));
    }
}
