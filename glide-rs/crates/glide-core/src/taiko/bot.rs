//! Keyboard bot for osu!taiko.
//!
//! Turns a taiko beatmap (plus an optional per-object hit plan) into a single
//! timeline of key taps and plays it with SendInput:
//!
//!   * default lazer keys: centre (don) = F, rim (kat) = D; strong (big)
//!     notes press both keys of their colour (F + J for don, D + K for kat);
//!   * a Great hit is pressed exactly on time, an Ok hit late in the middle of
//!     the Ok window, and a Miss hit is not pressed;
//!   * drum rolls and swells are mashed with alternating don/kat taps (~16 per
//!     second) for their whole duration;
//!   * a resync worker keeps the schedule locked to Tosu's gameplay clock,
//!     the same way the osu!standard and mania bots do.

use crate::debug;
use crate::input;
use crate::taiko::osu::{TaikoKind, TaikoObject};
use crate::taiko::plan::HitMark;
use crate::taiko::pp::TaikoWindows;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

// Set-1 scan codes used by SendInput(KEYEVENTF_SCANCODE).
/// Rim / kat (osu!lazer default taiko key: D).
pub const SC_KAT: u16 = 0x20;
/// Centre / don (osu!lazer default taiko key: F).
pub const SC_DON: u16 = 0x21;
/// Second centre key (J) for strong don notes.
pub const SC_DON2: u16 = 0x24;
/// Second rim key (K) for strong kat notes.
pub const SC_KAT2: u16 = 0x25;

/// Tap length for a normal hit (ms).
pub const TAP_HOLD_MS: f64 = 18.0;
/// Time between mashed taps during a drum roll / swell (ms).
pub const MASH_SPACING_MS: f64 = 60.0;
/// Events more than this far behind are skipped (bot joined mid-play).
const LATE_SKIP_MS: f64 = 80.0;

// ─────────────────────────── Configuration ───────────────────────────────────

/// Bot settings for taiko.
#[derive(Clone, Debug)]
pub struct BotTiming {
    /// Constant added to every map time before converting to wall time (ms).
    pub game_offset_ms: f64,
    /// Extra shift subtracted from the first-note anchor (ms). The resync
    /// worker corrects residual error against Tosu's clock, so 0 is right.
    pub map_delay_compensation_ms: f64,
    /// (Kept for the UI start state machine; scheduling always plays the map.)
    pub auto_start: bool,
    /// Earliest/latest map time (ms) at which an armed bot auto-starts.
    pub auto_start_min_live_ms: f64,
    pub auto_start_max_live_ms: f64,
}

impl Default for BotTiming {
    fn default() -> Self {
        Self {
            game_offset_ms: 0.0,
            map_delay_compensation_ms: 0.0,
            auto_start: true,
            auto_start_min_live_ms: 5.0,
            auto_start_max_live_ms: 5_000.0,
        }
    }
}

// ─────────────────────────── Schedule ────────────────────────────────────────

/// One key press event: press all `keys` together at `at`, hold `hold_ms`.
#[derive(Clone, Debug)]
pub struct TapEvent {
    pub at: Instant,
    pub keys: Vec<u16>,
    pub hold_ms: f64,
}

#[derive(Clone, Debug, Default)]
pub struct TaikoSchedule {
    /// Sorted by press time.
    pub events: Vec<TapEvent>,
    pub warnings: Vec<String>,
}

impl TaikoSchedule {
    pub fn tap_count(&self) -> usize {
        self.events.len()
    }
}

#[derive(Clone, Debug)]
pub struct PlayParams {
    /// Wall time of the first note's map time (unshifted schedule anchor).
    pub sync_wall: Instant,
    pub first_note_ms: f64,
    pub rate: f64,
    pub windows: TaikoWindows,
    /// One mark per object (aligned with `objects`); `None` = perfect run.
    pub plan: Option<Vec<HitMark>>,
    pub timing: BotTiming,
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

fn diff_ms(a: Instant, b: Instant) -> f64 {
    if a >= b {
        a.duration_since(b).as_secs_f64() * 1000.0
    } else {
        -b.duration_since(a).as_secs_f64() * 1000.0
    }
}

/// Wall time of the first note computed from a Tosu song-clock sample.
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

/// New total shift (µs) for the schedule from the averaged clock offset.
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
    let mut logs = 0usize;
    let mut last_recv_us = i64::MIN;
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
        let mean_off = samples.iter().map(|&(_, o)| o).sum::<f64>() / samples.len() as f64;
        let cur = shift.load(Ordering::Relaxed);
        if let Some(new) = shift_from_mean_offset(cur, mean_off, rate, RESYNC_MIN_DELTA_US) {
            shift.store(new, Ordering::Relaxed);
            if logs < 40 {
                logs += 1;
                let delta_ms = (new - cur) as f64 / 1000.0;
                debug::log(format!(
                    "resync: live={live_ms:.0} mean_off={mean_off:+.1} ms -> shift {delta_ms:+.1} ms (total {:.1} ms, n={})",
                    new as f64 / 1000.0,
                    samples.len()
                ));
            }
        }
    }
}

// ─────────────────────────── Schedule builder ────────────────────────────────

/// Keys for a hit: don = F, kat = D; strong notes add the second key of their
/// colour (J / K).
fn keys_for_hit(is_kat: bool, is_strong: bool) -> Vec<u16> {
    match (is_kat, is_strong) {
        (false, false) => vec![SC_DON],
        (true, false) => vec![SC_KAT],
        (false, true) => vec![SC_DON, SC_DON2],
        (true, true) => vec![SC_KAT, SC_KAT2],
    }
}

/// Real-time offset (ms, positive = late) that lands a hit inside its Ok band.
pub fn ok_offset_ms(windows: &TaikoWindows) -> f64 {
    0.5 * (windows.great + windows.ok)
}

/// Build the tap timeline from the objects and the optional plan.
pub fn build_schedule(objects: &[TaikoObject], p: &PlayParams) -> TaikoSchedule {
    let mut out = TaikoSchedule::default();
    let rate = if p.rate > 0.0 && p.rate.is_finite() { p.rate } else { 1.0 };
    let wall_of = |t_ms: f64| -> Instant { shift_ms(p.sync_wall, (t_ms - p.first_note_ms) / rate) };

    for (i, o) in objects.iter().enumerate() {
        match o.kind {
            TaikoKind::Hit => {
                let mark = p
                    .plan
                    .as_ref()
                    .and_then(|plan| plan.get(i).copied())
                    .unwrap_or(HitMark::Great);
                if mark == HitMark::Miss {
                    continue;
                }
                let offset = if mark == HitMark::Ok {
                    ok_offset_ms(&p.windows)
                } else {
                    0.0
                };
                let at = shift_ms(wall_of(o.time_ms as f64), offset);
                out.events.push(TapEvent {
                    at,
                    keys: keys_for_hit(o.is_kat, o.is_strong),
                    hold_ms: TAP_HOLD_MS,
                });
            }
            TaikoKind::DrumRoll | TaikoKind::Swell => {
                if o.end_time_ms <= o.time_ms {
                    continue;
                }
                let mut t = o.time_ms as f64;
                let end = o.end_time_ms as f64;
                let mut don = true;
                while t <= end {
                    out.events.push(TapEvent {
                        at: wall_of(t),
                        keys: vec![if don { SC_DON } else { SC_KAT }],
                        hold_ms: TAP_HOLD_MS,
                    });
                    don = !don;
                    t += MASH_SPACING_MS;
                }
            }
        }
    }
    out.events.sort_by_key(|e| e.at);
    out
}

// ─────────────────────────── Playback ────────────────────────────────────────

/// Play a taiko map. Builds the schedule, then runs the tap loop plus the
/// clock-resync thread until the schedule ends or `stop` is set.
pub fn run_play(objects: Arc<Vec<TaikoObject>>, params: PlayParams, stop: Arc<AtomicBool>) {
    input::ensure_timer_resolution();
    let rate = if params.rate > 0.0 && params.rate.is_finite() {
        params.rate
    } else {
        1.0
    };
    let sched = build_schedule(&objects, &params);
    for w in &sched.warnings {
        debug::log(format!("plan warning: {w}"));
    }
    debug::log(format!(
        "taiko run_play: start objects={} taps={} rate={rate} first_note={:.1} plan={} windows={:?}",
        objects.len(),
        sched.tap_count(),
        params.first_note_ms,
        params.plan.is_some(),
        params.windows
    ));
    if sched.events.is_empty() {
        debug::log("taiko run_play: nothing to play");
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
            .name("glide-taiko-resync".to_owned())
            .spawn(move || sync_worker(sync_wall, first_note_ms, rate, &shift, &done, &stop))
            .ok()
    };

    let mut late_skipped = 0usize;
    let mut played = 0usize;
    for ev in &sched.events {
        if !sleep_until_shifted(ev.at, &shift, &stop) {
            break;
        }
        let target = shifted(ev.at, shift.load(Ordering::Relaxed));
        let late = Instant::now().saturating_duration_since(target).as_secs_f64() * 1000.0;
        if late > LATE_SKIP_MS {
            late_skipped += 1;
            continue;
        }
        for &k in &ev.keys {
            input::key_down(k);
        }
        let released = sleep_until_shifted(shift_ms(ev.at, ev.hold_ms), &shift, &stop);
        for &k in &ev.keys {
            input::key_up(k);
        }
        played += 1;
        if !released {
            break;
        }
    }
    done.store(true, Ordering::Relaxed);
    if let Some(h) = sync_handle {
        let _ = h.join();
    }
    debug::log(format!(
        "taiko run_play: finished (played {played}, late-skipped {late_skipped})"
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w8() -> TaikoWindows {
        TaikoWindows::from_od(8.0, 1.0)
    }

    fn hit(t: i64, kat: bool, strong: bool) -> TaikoObject {
        TaikoObject {
            time_ms: t,
            end_time_ms: t,
            kind: TaikoKind::Hit,
            is_kat: kat,
            is_strong: strong,
        }
    }

    fn roll(t: i64, e: i64) -> TaikoObject {
        TaikoObject {
            time_ms: t,
            end_time_ms: e,
            kind: TaikoKind::DrumRoll,
            is_kat: false,
            is_strong: false,
        }
    }

    fn params(objects: &[TaikoObject], plan: Option<Vec<HitMark>>) -> PlayParams {
        PlayParams {
            sync_wall: Instant::now() + Duration::from_secs(30),
            first_note_ms: objects[0].time_ms as f64,
            rate: 1.0,
            windows: w8(),
            plan,
            timing: BotTiming::default(),
        }
    }

    #[test]
    fn hit_keys_follow_colour_and_strength() {
        assert_eq!(keys_for_hit(false, false), vec![SC_DON]);
        assert_eq!(keys_for_hit(true, false), vec![SC_KAT]);
        assert_eq!(keys_for_hit(false, true), vec![SC_DON, SC_DON2]);
        assert_eq!(keys_for_hit(true, true), vec![SC_KAT, SC_KAT2]);
    }

    #[test]
    fn perfect_schedule_hits_everything_on_time() {
        let objs = vec![
            hit(1000, false, false),
            hit(1300, true, false),
            hit(1600, false, true),
            roll(2000, 2400),
        ];
        let p = params(&objs, None);
        let sched = build_schedule(&objs, &p);
        // Hit events keep their exact times and keys.
        let first: Vec<_> = sched
            .events
            .iter()
            .filter(|e| e.at <= shift_ms(p.sync_wall, 700.0))
            .collect();
        assert_eq!(first.len(), 3, "{:?}", sched.events);
        assert_eq!(first[0].at, shift_ms(p.sync_wall, 0.0));
        assert_eq!(first[0].keys, vec![SC_DON]);
        assert_eq!(first[1].at, shift_ms(p.sync_wall, 300.0));
        assert_eq!(first[1].keys, vec![SC_KAT]);
        assert_eq!(first[2].keys, vec![SC_DON, SC_DON2]);
        // Drum roll: 2000..2400 -> taps at 2000, 2060, ..., 2360 = 7 taps.
        let roll_taps: Vec<_> = sched
            .events
            .iter()
            .filter(|e| e.at >= shift_ms(p.sync_wall, 1000.0))
            .collect();
        assert_eq!(roll_taps.len(), 7, "{:?}", roll_taps);
        assert_eq!(roll_taps[0].keys, vec![SC_DON]);
        assert_eq!(roll_taps[1].keys, vec![SC_KAT]);
        assert!(sched.events.windows(2).all(|w| w[0].at <= w[1].at));
    }

    #[test]
    fn plan_delays_oks_and_skips_misses() {
        let objs = vec![
            hit(1000, false, false),
            hit(1500, true, false),
            hit(2000, false, false),
        ];
        let plan = vec![HitMark::Great, HitMark::Ok, HitMark::Miss];
        let p = params(&objs, Some(plan));
        let sched = build_schedule(&objs, &p);
        assert_eq!(sched.events.len(), 2);
        assert_eq!(sched.events[0].at, p.sync_wall);
        // Ok hit lands in the middle of the Ok band (25.5..61.5 -> +43.5 ms
        // after the object's wall time of 500 ms).
        let want = shift_ms(p.sync_wall, 500.0 + 0.5 * (25.5 + 61.5));
        assert_eq!(sched.events[1].at, want);
        assert_eq!(sched.events[1].keys, vec![SC_KAT]);
        assert_eq!(sched.events[1].hold_ms, TAP_HOLD_MS);
    }

    #[test]
    fn rate_scales_wall_times() {
        let objs = vec![hit(1000, false, false), hit(1600, false, false)];
        let mut p = params(&objs, None);
        p.rate = 2.0;
        let sched = build_schedule(&objs, &p);
        assert_eq!(sched.events[0].at, p.sync_wall);
        assert_eq!(
            sched.events[1].at,
            shift_ms(p.sync_wall, 300.0),
            "600 map ms at 2x is 300 wall ms"
        );
    }

    #[test]
    fn sync_wall_at_compensates_snapshot_age() {
        let now = Instant::now();
        let recv = now - Duration::from_millis(100);
        let cfg = BotTiming::default();
        // At 1.5x, 100 ms of real time is 150 ms of map clock. A live time of
        // 850 is therefore 1000 (the first note) right now.
        let w = sync_wall_at(850.0, 1000.0, 1.5, recv, now, &cfg);
        assert!((diff_ms(w, now)).abs() < 0.01, "{}", diff_ms(w, now));
    }

    #[test]
    fn strong_hit_has_two_accept_keys() {
        let keys = keys_for_hit(false, true);
        assert_eq!(keys.len(), 2);
        assert!(keys.contains(&SC_DON) && keys.contains(&SC_DON2));
    }
}
