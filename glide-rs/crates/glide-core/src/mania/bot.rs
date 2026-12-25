//! Key-bot engine for osu!mania.
//!
//! The bot turns a mania beatmap (plus an optional per-object judgement plan)
//! into a timeline of key presses per column and plays it with SendInput:
//!
//!   * every object is hit on its own column key using the default lazer keys
//!     for the key count (or a user override from `keys.txt`);
//!   * a note is a short tap (down, up ~14 ms later);
//!   * a hold is held from the head until the tail judgement asks for release;
//!     tail windows are 1.5x wider than head/note windows (lazer lenience);
//!   * "perfect run" hits everything Perfect at the centre of the window;
//!   * target mode hits each slot at the centre of the band of its planned
//!     judgement; judgements that cannot be placed (congested column) are
//!     rebalanced onto the nearest free Perfect slot by re-simulating, and
//!     anything that still cannot be placed falls back to Perfect.
//!
//! Playback uses one thread per column so chords (multiple keys at the same
//! instant) do not queue behind each other, plus a resync worker that keeps
//! the schedule locked to Tosu's gameplay clock.

use crate::debug;
use crate::input;
use crate::mania::osu::ManiaObject;
use crate::mania::plan::Judgement;
use crate::mania::pp::ManiaWindows;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

// ─────────────────────────── Keys ────────────────────────────────────────────

pub const MAX_KEYS: usize = 10;

// Set-1 scan codes used by SendInput(KEYEVENTF_SCANCODE).
pub const SC_A: u16 = 0x1E;
pub const SC_B: u16 = 0x30;
pub const SC_C: u16 = 0x2E;
pub const SC_D: u16 = 0x20;
pub const SC_E: u16 = 0x12;
pub const SC_F: u16 = 0x21;
pub const SC_G: u16 = 0x22;
pub const SC_H: u16 = 0x23;
pub const SC_I: u16 = 0x17;
pub const SC_J: u16 = 0x24;
pub const SC_K: u16 = 0x25;
pub const SC_L: u16 = 0x26;
pub const SC_M: u16 = 0x32;
pub const SC_N: u16 = 0x31;
pub const SC_O: u16 = 0x18;
pub const SC_P: u16 = 0x19;
pub const SC_Q: u16 = 0x10;
pub const SC_R: u16 = 0x13;
pub const SC_S: u16 = 0x1F;
pub const SC_T: u16 = 0x14;
pub const SC_U: u16 = 0x16;
pub const SC_V: u16 = 0x2F;
pub const SC_W: u16 = 0x11;
pub const SC_X: u16 = 0x2D;
pub const SC_Y: u16 = 0x15;
pub const SC_Z: u16 = 0x2C;
pub const SC_SEMICOLON: u16 = 0x27;
pub const SC_SPACE: u16 = 0x39;

/// Default osu!lazer mania keys per key count, in column order (left to right).
/// Matches lazer's variant generator: 4K D F J K, 7K S D F Space J K L, etc.
pub fn default_key_scancodes(keys: usize) -> Vec<u16> {
    match keys {
        1 => vec![SC_SPACE],
        2 => vec![SC_F, SC_J],
        3 => vec![SC_F, SC_SPACE, SC_J],
        4 => vec![SC_D, SC_F, SC_J, SC_K],
        5 => vec![SC_D, SC_F, SC_SPACE, SC_J, SC_K],
        6 => vec![SC_S, SC_D, SC_F, SC_J, SC_K, SC_L],
        7 => vec![SC_S, SC_D, SC_F, SC_SPACE, SC_J, SC_K, SC_L],
        8 => vec![SC_A, SC_S, SC_D, SC_F, SC_J, SC_K, SC_L, SC_SEMICOLON],
        9 => vec![
            SC_A, SC_S, SC_D, SC_F, SC_SPACE, SC_J, SC_K, SC_L, SC_SEMICOLON,
        ],
        _ => vec![
            SC_A, SC_S, SC_D, SC_F, SC_V, SC_N, SC_J, SC_K, SC_L, SC_SEMICOLON,
        ],
    }
}

/// Map a key name (as written in `keys.txt`) to a Set-1 scan code.
pub fn key_name_to_scan(name: &str) -> Option<u16> {
    let n = name.trim().to_ascii_lowercase();
    let sc = match n.as_str() {
        "a" => SC_A,
        "b" => SC_B,
        "c" => SC_C,
        "d" => SC_D,
        "e" => SC_E,
        "f" => SC_F,
        "g" => SC_G,
        "h" => SC_H,
        "i" => SC_I,
        "j" => SC_J,
        "k" => SC_K,
        "l" => SC_L,
        "m" => SC_M,
        "n" => SC_N,
        "o" => SC_O,
        "p" => SC_P,
        "q" => SC_Q,
        "r" => SC_R,
        "s" => SC_S,
        "t" => SC_T,
        "u" => SC_U,
        "v" => SC_V,
        "w" => SC_W,
        "x" => SC_X,
        "y" => SC_Y,
        "z" => SC_Z,
        "1" => 0x02,
        "2" => 0x03,
        "3" => 0x04,
        "4" => 0x05,
        "5" => 0x06,
        "6" => 0x07,
        "7" => 0x08,
        "8" => 0x09,
        "9" => 0x0A,
        "0" => 0x0B,
        "space" | "spacebar" | "spc" => SC_SPACE,
        "semicolon" | ";" => SC_SEMICOLON,
        "apostrophe" | "quote" | "'" => 0x28,
        "comma" | "," => 0x33,
        "period" | "dot" | "." => 0x34,
        "slash" | "/" => 0x35,
        "minus" | "-" => 0x0C,
        "equals" | "equal" | "=" => 0x0D,
        "lbracket" | "[" => 0x1A,
        "rbracket" | "]" => 0x1B,
        "backslash" | "\\" => 0x2B,
        "grave" | "`" => 0x29,
        "tab" => 0x0F,
        "enter" | "return" => 0x1C,
        "lshift" | "shift" => 0x2A,
        "rshift" => 0x36,
        "lctrl" | "ctrl" | "control" => 0x1D,
        "lalt" | "alt" => 0x38,
        _ => return None,
    };
    Some(sc)
}

/// Parse one line of key names ("d f j k") into scan codes (1..=10 keys).
pub fn parse_key_names(line: &str) -> Result<Vec<u16>, String> {
    let mut out = Vec::new();
    for tok in line.split(|c: char| c.is_whitespace() || c == ',').filter(|t| !t.is_empty()) {
        let sc = key_name_to_scan(tok).ok_or_else(|| format!("unknown key name '{tok}'"))?;
        out.push(sc);
    }
    if out.is_empty() {
        return Err("no key names found".to_owned());
    }
    if out.len() > MAX_KEYS {
        return Err(format!("too many keys ({})", out.len()));
    }
    if out.iter().enumerate().any(|(i, &s)| out[..i].contains(&s)) {
        return Err("duplicate key in the key list".to_owned());
    }
    Ok(out)
}

// ─────────────────────────── Configuration ───────────────────────────────────

/// Bot settings. The mania engine only needs timing and key config.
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
    /// Key override from `%APPDATA%/glide/keys.txt`, column order.
    /// Only used when `keys_overridden` is true.
    pub key_scan_codes: [u16; MAX_KEYS],
    pub keys_overridden: bool,
}

impl Default for BotTiming {
    fn default() -> Self {
        Self {
            game_offset_ms: 0.0,
            map_delay_compensation_ms: 0.0,
            auto_start: true,
            auto_start_min_live_ms: 5.0,
            auto_start_max_live_ms: 5_000.0,
            key_scan_codes: [0; MAX_KEYS],
            keys_overridden: false,
        }
    }
}

impl BotTiming {
    /// Number of keys in the override list (0 when not overridden).
    pub fn override_key_count(&self) -> usize {
        if !self.keys_overridden {
            return 0;
        }
        self.key_scan_codes.iter().filter(|&&s| s != 0).count()
    }

    /// Scan codes for a `keys`-column map: the override when it has exactly
    /// enough keys, else the lazer defaults.
    pub fn key_scancodes_for(&self, keys: usize) -> Vec<u16> {
        let keys = keys.clamp(1, MAX_KEYS);
        if self.keys_overridden {
            let v: Vec<u16> = self
                .key_scan_codes
                .iter()
                .copied()
                .filter(|&s| s != 0)
                .take(keys)
                .collect();
            if v.len() == keys {
                return v;
            }
        }
        default_key_scancodes(keys)
    }
}

// ─────────────────────────── Schedule types ──────────────────────────────────

/// Planned judgements for one object: head (or the only judgement of a note)
/// and the tail judgement of a hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotePlan {
    pub head: Judgement,
    pub tail: Option<Judgement>,
}

/// A single key press in a column: press at `down`, release at `up`.
#[derive(Clone, Copy, Debug)]
pub struct KeyTap {
    pub down: Instant,
    pub up: Instant,
}

#[derive(Clone, Debug, Default)]
pub struct ManiaSchedule {
    /// One tap list per column, sorted by press time, non-overlapping.
    pub columns: Vec<Vec<KeyTap>>,
    /// Judgements that could not be placed as planned (best effort notes).
    pub warnings: Vec<String>,
}

impl ManiaSchedule {
    pub fn tap_count(&self) -> usize {
        self.columns.iter().map(|c| c.len()).sum()
    }
}

#[derive(Clone, Debug)]
pub struct PlayParams {
    /// Wall time of the first note's map time (unshifted schedule anchor).
    pub sync_wall: Instant,
    pub first_note_ms: f64,
    pub rate: f64,
    pub windows: ManiaWindows,
    pub keys: usize,
    /// One plan per object (aligned with `objects`). `None` = perfect run.
    pub plan: Option<Vec<NotePlan>>,
    pub timing: BotTiming,
    #[allow(dead_code)]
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

/// Sleep until `deadline`, busy-waiting the last ~1.5 ms. Returns `false`
/// early when `stop` gets set.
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
/// the median/average offset near zero. Runs until `done` or `stop`.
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

/// Tail windows are 1.5x wider than head/note windows in lazer.
pub const TAIL_LENIENCE: f64 = 1.5;
/// Minimum gap between a key release and the next press in the same column.
const MIN_GAP_MS: f64 = 3.0;
/// Shortest meaningful press (ms) for a hold/tail tap.
const MIN_HOLD_MS: f64 = 6.0;
/// Default tap length (ms) for a normal note.
const DEFAULT_TAP_HOLD_MS: f64 = 14.0;
/// Objects more than this far in the past are skipped (joined mid-play).
const SKIP_BEFORE_MS: f64 = 3.0;

/// Signed real-time offsets (ms, negative = early) to try for a press with
/// judgement `j`. The first entry is preferred. Perfect hits the centre;
/// other judgements aim at the middle of their band so jitter cannot push the
/// result into a neighbouring band.
fn press_offsets(j: Judgement, w: &ManiaWindows) -> Vec<f64> {
    match j {
        Judgement::Perfect => vec![0.0, -0.5 * w.perfect, 0.5 * w.perfect],
        Judgement::Great => vec![-0.5 * (w.perfect + w.great), 0.5 * (w.perfect + w.great)],
        Judgement::Good => vec![-0.5 * (w.great + w.good), 0.5 * (w.great + w.good)],
        Judgement::Ok => vec![-0.5 * (w.good + w.ok), 0.5 * (w.good + w.ok)],
        Judgement::Meh => vec![-0.5 * (w.ok + w.meh), 0.5 * (w.ok + w.meh)],
        Judgement::Miss => Vec::new(),
    }
}

/// Signed effective offsets (map-relative to the tail time) to try for a tail
/// release with judgement `j`. Multiply by [`TAIL_LENIENCE`] for real time.
fn tail_offsets(j: Judgement, w: &ManiaWindows, tight_next: bool) -> Vec<f64> {
    match j {
        Judgement::Perfect => {
            if tight_next {
                vec![-0.5 * w.perfect, 0.0, 0.5 * w.perfect]
            } else {
                vec![0.0, -0.5 * w.perfect, 0.5 * w.perfect]
            }
        }
        _ => press_offsets(j, w),
    }
}

/// First press instant for a head/note judgement that is allowed by the
/// column's clear time (previous release + gap, or the auto-miss of an
/// unjudged earlier object) and by the note lock (next top-level object).
fn pick_press(
    j: Judgement,
    t0: Instant,
    col_clear: Option<Instant>,
    next_start: Option<Instant>,
    skip_before: Instant,
    w: &ManiaWindows,
) -> Option<Instant> {
    for off_ms in press_offsets(j, w) {
        let press = shift_ms(t0, off_ms);
        if press < skip_before {
            continue;
        }
        if let Some(c) = col_clear {
            if press < c {
                continue;
            }
        }
        if let Some(ns) = next_start {
            if press >= shift_ms(ns, -0.25) {
                continue;
            }
        }
        return Some(press);
    }
    None
}

struct SimCtx<'a> {
    objects: &'a [ManiaObject],
    head_slot: &'a [usize],
    tail_slot: &'a [Option<usize>],
    next_obj: &'a [Option<usize>],
    #[allow(dead_code)]
    slot_owner: &'a [usize],
    p: &'a PlayParams,
    rate: f64,
    skip_before: Instant,
}

impl SimCtx<'_> {
    fn wall_of(&self, ms: i64) -> Instant {
        shift_ms(
            self.p.sync_wall,
            (ms as f64 + self.p.timing.game_offset_ms - self.p.first_note_ms) / self.rate,
        )
    }
}

/// Simulate the whole map for a slot-level judgement list. On the first
/// infeasible tap returns `Err(slot)` (or records it and skips when `lossy`).
///
/// lazer rules modelled here (osu!mania, current lazer):
///   * a note / head is hit while |offset| <= its window; it auto-misses when
///     the clock passes its Meh window (`HitWindows.CanBeHit`);
///   * a held hold's tail result is decided at release with a 1.5x window
///     lenience, capped at Meh when the head was missed or the hold broke;
///   * a hold whose head was missed can still be pressed during the tail window
///     (tail capped at Meh), or not pressed at all (both Miss);
///   * note lock: an object is only hittable before the next top-level object
///     in the same column starts;
///   * an early press for the next object is evaluated against the next object
///     first (newest-first input queue). To keep the column free of lingering
///     unjudged objects, the next press in a column waits for the column
///     "clear" time: previous release + gap, or the auto-miss of a missed
///     note/tail.
fn simulate(ctx: &SimCtx, jug: &[Judgement], lossy: bool) -> (ManiaSchedule, Option<usize>) {
    let p = ctx.p;
    let w = &p.windows;
    let keys = p.keys.clamp(1, MAX_KEYS);
    let mut cols: Vec<Vec<KeyTap>> = vec![Vec::new(); keys];
    let mut col_clear: Vec<Option<Instant>> = vec![None; keys];
    let mut first_fail: Option<usize> = None;

    let advance_clear = |slot: &mut Option<Instant>, t: Instant| {
        *slot = Some(match *slot {
            Some(cur) if cur >= t => cur,
            _ => t,
        });
    };

    for (i, o) in ctx.objects.iter().enumerate() {
        let col = o.column.min(keys - 1);
        let t0 = ctx.wall_of(o.time_ms);
        if t0 < ctx.skip_before {
            continue;
        }
        let end_wall = ctx.wall_of(o.end_time_ms.max(o.time_ms));
        let next_start = ctx.next_obj[i].map(|j| ctx.wall_of(ctx.objects[j].time_ms));
        let clear = col_clear[col];
        let jh = jug[ctx.head_slot[i]];
        let jt = ctx.tail_slot[i].map(|t| jug[t]);

        // A missed note or hold head auto-misses once the clock passes its
        // Meh window; `+4 ms` covers frame granularity.
        let head_auto_miss = shift_ms(t0, w.meh + 4.0);

        let fail = |slot: usize, first_fail: &mut Option<usize>| -> bool {
            if first_fail.is_none() {
                *first_fail = Some(slot);
            }
            lossy
        };

        if !o.is_hold {
            if jh == Judgement::Miss {
                advance_clear(&mut col_clear[col], head_auto_miss);
                continue;
            }
            let Some(press) = pick_press(jh, t0, clear, next_start, ctx.skip_before, w) else {
                if !fail(ctx.head_slot[i], &mut first_fail) {
                    return (ManiaSchedule { columns: cols, warnings: Vec::new() }, first_fail);
                }
                continue;
            };
            let gap_ms = next_start
                .map(|ns| diff_ms(ns, t0).max(0.0))
                .unwrap_or(f64::INFINITY);
            let hold = if gap_ms.is_finite() {
                DEFAULT_TAP_HOLD_MS.min((gap_ms * 0.35).max(1.0))
            } else {
                DEFAULT_TAP_HOLD_MS
            };
            let release = shift_ms(press, hold);
            cols[col].push(KeyTap {
                down: press,
                up: release,
            });
            advance_clear(&mut col_clear[col], shift_ms(release, MIN_GAP_MS));
            continue;
        }

        // ── hold note ──
        let tail_j = jt.unwrap_or(Judgement::Perfect);
        if jh == Judgement::Miss {
            match tail_j {
                Judgement::Miss => {
                    // Both judgements Miss. Prefer a silent "ghost" tap whose
                    // release lands in the tail's miss band: it changes no
                    // judgement but finalises the hold early, so the column is
                    // free again before the tail time.
                    let release = shift_ms(end_wall, -0.75 * (w.meh + w.miss));
                    let press = shift_ms(release, -MIN_HOLD_MS);
                    let ghost_ok = press >= head_auto_miss
                        && clear.map(|c| press >= c).unwrap_or(true)
                        && press >= ctx.skip_before
                        && next_start.map(|ns| press < shift_ms(ns, -0.25)).unwrap_or(true);
                    if ghost_ok {
                        cols[col].push(KeyTap {
                            down: press,
                            up: release,
                        });
                        advance_clear(&mut col_clear[col], shift_ms(release, MIN_GAP_MS));
                    } else {
                        // No tap at all: the hold stays alive until the tail
                        // auto-misses (1.5x Meh window after the tail).
                        advance_clear(
                            &mut col_clear[col],
                            shift_ms(end_wall, TAIL_LENIENCE * w.meh + 5.0),
                        );
                    }
                }
                Judgement::Meh => {
                    // Missed head + Meh tail: tap during the tail window; the
                    // result is capped at Meh because the head was missed. The
                    // press must be after the head auto-missed (otherwise it
                    // would hit the head) and before the hold stops being
                    // hittable (a press at/after tail + Meh window is refused).
                    let mid_meh = 0.5 * (w.ok + w.meh);
                    let mut placed: Option<(Instant, Instant)> = None;
                    // Early tap (long holds with room before the tail).
                    let rel_e = shift_ms(end_wall, -TAIL_LENIENCE * mid_meh);
                    let press_e = shift_ms(rel_e, -MIN_HOLD_MS);
                    if press_e >= head_auto_miss
                        && press_e >= ctx.skip_before
                        && clear.map(|c| press_e >= c).unwrap_or(true)
                        && next_start.map(|ns| press_e < shift_ms(ns, -0.25)).unwrap_or(true)
                    {
                        placed = Some((press_e, rel_e));
                    } else {
                        // Late tap: press just inside the hold's late hittable
                        // window, release a few ms later (tail Meh band).
                        let press_l = shift_ms(end_wall, w.meh - 3.0);
                        let rel_l = shift_ms(press_l, MIN_HOLD_MS);
                        if press_l >= head_auto_miss
                            && press_l >= ctx.skip_before
                            && clear.map(|c| press_l >= c).unwrap_or(true)
                            && next_start.map(|ns| press_l < shift_ms(ns, -0.25)).unwrap_or(true)
                        {
                            placed = Some((press_l, rel_l));
                        }
                    }
                    match placed {
                        Some((press, release)) => {
                            cols[col].push(KeyTap {
                                down: press,
                                up: release,
                            });
                            advance_clear(&mut col_clear[col], shift_ms(release, MIN_GAP_MS));
                        }
                        None => {
                            if !fail(ctx.tail_slot[i].unwrap_or(ctx.head_slot[i]), &mut first_fail) {
                                return (ManiaSchedule { columns: cols, warnings: Vec::new() }, first_fail);
                            }
                        }
                    }
                }
                _ => {
                    // Should have been repaired: a Miss head only pairs with a
                    // Miss or Meh tail.
                    if !fail(ctx.tail_slot[i].unwrap_or(ctx.head_slot[i]), &mut first_fail) {
                        return (ManiaSchedule { columns: cols, warnings: Vec::new() }, first_fail);
                    }
                }
            }
            continue;
        }

        // Head is hit; the key stays down until the tail release.
        let Some(press) = pick_press(jh, t0, clear, next_start, ctx.skip_before, w) else {
            if !fail(ctx.head_slot[i], &mut first_fail) {
                return (ManiaSchedule { columns: cols, warnings: Vec::new() }, first_fail);
            }
            continue;
        };
        let release = match tail_j {
            Judgement::Miss => {
                // Release in the middle of the tail's miss band (1.5x
                // lenience): the release judges the tail Miss right away and
                // frees the column.
                let r = shift_ms(end_wall, -0.75 * (w.meh + w.miss));
                if r >= shift_ms(press, MIN_HOLD_MS) {
                    Some(r)
                } else {
                    None
                }
            }
            _ => {
                let tight_next = next_start
                    .map(|ns| diff_ms(ns, end_wall) < MIN_GAP_MS + TAIL_LENIENCE * 0.5 * w.perfect + 2.0)
                    .unwrap_or(false);
                let mut chosen = None;
                for off in tail_offsets(tail_j, w, tight_next) {
                    let r = shift_ms(end_wall, TAIL_LENIENCE * off);
                    if r >= shift_ms(press, MIN_HOLD_MS) {
                        chosen = Some(r);
                        break;
                    }
                }
                chosen
            }
        };
        let Some(release) = release else {
            if !fail(ctx.tail_slot[i].unwrap_or(ctx.head_slot[i]), &mut first_fail) {
                return (ManiaSchedule { columns: cols, warnings: Vec::new() }, first_fail);
            }
            continue;
        };
        cols[col].push(KeyTap {
            down: press,
            up: release,
        });
        advance_clear(&mut col_clear[col], shift_ms(release, MIN_GAP_MS));
    }

    (
        ManiaSchedule { columns: cols, warnings: Vec::new() },
        first_fail,
    )
}

fn pair_ok(jug: &[Judgement], head_slot: &[usize], tail_slot: &[Option<usize>], obj: usize) -> bool {
    match tail_slot[obj] {
        Some(t) => {
            let h = jug[head_slot[obj]];
            let tl = jug[t];
            !(h == Judgement::Miss && tl != Judgement::Miss && tl != Judgement::Meh)
        }
        None => true,
    }
}

fn swap_keeps_pairs(
    jug: &mut [Judgement],
    head_slot: &[usize],
    tail_slot: &[Option<usize>],
    slot_owner: &[usize],
    a: usize,
    b: usize,
) -> bool {
    if a == b {
        return false;
    }
    jug.swap(a, b);
    let ok = pair_ok(jug, head_slot, tail_slot, slot_owner[a])
        && pair_ok(jug, head_slot, tail_slot, slot_owner[b]);
    jug.swap(a, b);
    ok
}

/// Build the full key timeline for a play. Never fails: judgements that cannot
/// be placed are rebalanced onto nearby Perfect slots, and anything still
/// unplaceable falls back to Perfect with a warning.
pub fn build_schedule(objects: &[ManiaObject], p: &PlayParams) -> ManiaSchedule {
    if objects.is_empty() {
        return ManiaSchedule {
            columns: vec![Vec::new(); p.keys.clamp(1, MAX_KEYS)],
            warnings: vec!["the map has no objects".to_owned()],
        };
    }
    let keys = p.keys.clamp(1, MAX_KEYS);
    let rate = if p.rate > 0.0 && p.rate.is_finite() { p.rate } else { 1.0 };
    let n = objects.len();

    // ── slots and judgements ──
    let mut head_slot = Vec::with_capacity(n);
    let mut tail_slot: Vec<Option<usize>> = Vec::with_capacity(n);
    let mut slot_owner = Vec::with_capacity(n * 2);
    let mut slot_time = Vec::with_capacity(n * 2);
    let mut jug: Vec<Judgement> = Vec::with_capacity(n * 2);
    for (i, o) in objects.iter().enumerate() {
        let (h, t) = match p.plan.as_ref().and_then(|v| v.get(i)).copied() {
            Some(plan) if o.is_hold => (plan.head, Some(plan.tail.unwrap_or(Judgement::Perfect))),
            Some(plan) => (plan.head, None),
            None if o.is_hold => (Judgement::Perfect, Some(Judgement::Perfect)),
            None => (Judgement::Perfect, None),
        };
        head_slot.push(slot_owner.len());
        slot_owner.push(i);
        slot_time.push(o.time_ms);
        jug.push(h);
        if o.is_hold {
            tail_slot.push(Some(slot_owner.len()));
            slot_owner.push(i);
            slot_time.push(o.end_time_ms.max(o.time_ms));
            jug.push(t.unwrap_or(Judgement::Perfect));
        } else {
            tail_slot.push(None);
        }
    }
    // Pair rule: a missed hold head can only be followed by a Meh or Miss tail.
    for i in 0..n {
        if let Some(t) = tail_slot[i] {
            let h = head_slot[i];
            if jug[h] == Judgement::Miss && jug[t] != Judgement::Miss && jug[t] != Judgement::Meh {
                jug.swap(h, t);
            }
        }
    }

    // ── next top-level object in the same column ──
    let mut next_obj: Vec<Option<usize>> = vec![None; n];
    let mut next_in_col: Vec<Option<usize>> = vec![None; keys];
    for i in (0..n).rev() {
        let col = objects[i].column.min(keys - 1);
        next_obj[i] = next_in_col[col];
        next_in_col[col] = Some(i);
    }

    // ── slot order for nearest-donor search ──
    let m = jug.len();
    let mut order: Vec<usize> = (0..m).collect();
    order.sort_by(|&a, &b| slot_time[a].cmp(&slot_time[b]).then(a.cmp(&b)));
    let mut rank = vec![0usize; m];
    for (r, &s) in order.iter().enumerate() {
        rank[s] = r;
    }

    let skip_before = shift_ms(Instant::now(), -SKIP_BEFORE_MS);
    let ctx = SimCtx {
        objects,
        head_slot: &head_slot,
        tail_slot: &tail_slot,
        next_obj: &next_obj,
        slot_owner: &slot_owner,
        p,
        rate,
        skip_before,
    };

    // ── simulate + repair ──
    let max_attempts = (n * 3 + 48).max(64);
    let mut seen: HashSet<u64> = HashSet::new();

    for _attempt in 0..max_attempts {
        // Hash the current judgement list for cycle detection.
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for j in &jug {
            h ^= j.index() as u64 + 1;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        if !seen.insert(h) {
            break;
        }

        let (sched, fail) = simulate(&ctx, &jug, false);
        if fail.is_none() {
            let warnings = count_warnings(&sched, &jug, &head_slot, &tail_slot, objects, p);
            let mut out = sched;
            out.warnings = warnings;
            return out;
        }
        let s = fail.unwrap();
        let j = jug[s];

        // Nearest swap donor that keeps hold pairs valid: a Perfect slot for a
        // non-Perfect judgement that does not fit here, or a non-Perfect slot
        // for a Perfect that cannot be pressed here.
        let want_perfect_donor = j != Judgement::Perfect;
        let fail_rank = rank[s];
        let mut donors: Vec<usize> = Vec::new();
        for d in 1..m {
            if fail_rank >= d {
                let c = order[fail_rank - d];
                if (jug[c] == Judgement::Perfect) == want_perfect_donor {
                    donors.push(c);
                }
            }
            if fail_rank + d < m {
                let c = order[fail_rank + d];
                if (jug[c] == Judgement::Perfect) == want_perfect_donor {
                    donors.push(c);
                }
            }
            if donors.len() >= 64 {
                break;
            }
        }

        // Try complete repairs first: a single swap that makes the whole map
        // feasible.
        let mut solved: Option<ManiaSchedule> = None;
        for &cand in &donors {
            if !swap_keeps_pairs(&mut jug, &head_slot, &tail_slot, &slot_owner, s, cand) {
                continue;
            }
            jug.swap(s, cand);
            let (sch2, fail2) = simulate(&ctx, &jug, false);
            if fail2.is_none() {
                solved = Some(sch2);
                break;
            }
            jug.swap(s, cand);
        }
        if let Some(mut sch) = solved {
            sch.warnings = count_warnings(&sch, &jug, &head_slot, &tail_slot, objects, p);
            return sch;
        }

        // Otherwise take the nearest valid swap and keep repairing (chains).
        let mut swapped = false;
        for &cand in &donors {
            if !swap_keeps_pairs(&mut jug, &head_slot, &tail_slot, &slot_owner, s, cand) {
                continue;
            }
            jug.swap(s, cand);
            swapped = true;
            break;
        }
        if swapped {
            continue;
        }
        // No donor: a non-Perfect judgement that cannot be placed falls back
        // to Perfect; a Perfect that cannot be placed ends the repair loop.
        if j != Judgement::Perfect {
            jug[s] = Judgement::Perfect;
            continue;
        }
        break;
    }

    // ── last resort: best-effort schedule, skip what cannot be placed ──
    let (mut sched, _) = simulate(&ctx, &jug, true);
    sched.warnings = count_warnings(&sched, &jug, &head_slot, &tail_slot, objects, p);
    sched
}

/// Compare the slot judgements with the requested plan and describe any that
/// had to be dropped (rebalanced slots keep the totals; only downgrades to
/// Perfect change them).
fn count_warnings(
    _sched: &ManiaSchedule,
    jug: &[Judgement],
    head_slot: &[usize],
    tail_slot: &[Option<usize>],
    objects: &[ManiaObject],
    p: &PlayParams,
) -> Vec<String> {
    let Some(plan) = p.plan.as_ref() else {
        return Vec::new();
    };
    let mut wanted = [0i64; 6];
    let mut got = [0i64; 6];
    for (i, o) in objects.iter().enumerate() {
        let want = plan.get(i).copied().unwrap_or(NotePlan {
            head: Judgement::Perfect,
            tail: if o.is_hold { Some(Judgement::Perfect) } else { None },
        });
        wanted[want.head.index()] += 1;
        got[jug[head_slot[i]].index()] += 1;
        if let Some(t) = tail_slot[i] {
            wanted[want.tail.unwrap_or(Judgement::Perfect).index()] += 1;
            got[jug[t].index()] += 1;
        }
    }
    let mut out = Vec::new();
    for j in Judgement::ALL {
        if got[j.index()] != wanted[j.index()] {
            out.push(format!(
                "{}: planned {}, played {}",
                j.label(),
                wanted[j.index()],
                got[j.index()]
            ));
        }
    }
    if !out.is_empty() {
        out.insert(
            0,
            "some target judgements could not be placed in congested columns and were rebalanced/fallback to Perfect".to_owned(),
        );
    }
    out
}

// ─────────────────────────── Playback ────────────────────────────────────────

fn run_column(taps: Vec<KeyTap>, scan: u16, shift: &AtomicI64, stop: &AtomicBool) {
    for tap in taps {
        if !sleep_until_shifted(tap.down, shift, stop) {
            break;
        }
        let target = shifted(tap.down, shift.load(Ordering::Relaxed));
        let before = diff_ms(Instant::now(), target);
        input::key_down(scan);
        let after = diff_ms(Instant::now(), target);
        if !sleep_until_shifted(tap.up, shift, stop) {
            input::key_up(scan);
            return;
        }
        input::key_up(scan);
        if debug::enabled() {
            debug::log(format!(
                "tap scan={scan:#x} wake={before:+.2}ms sent={after:+.2}ms hold={:.1}ms",
                diff_ms(tap.up, tap.down)
            ));
        }
    }
}

/// Play a mania map. Builds the schedule, then runs one key thread per column
/// plus the clock-resync thread until the schedule ends or `stop` is set.
pub fn run_play(objects: Arc<Vec<ManiaObject>>, params: PlayParams, stop: Arc<AtomicBool>) {
    input::ensure_timer_resolution();
    let keys = params.keys.clamp(1, MAX_KEYS);
    let rate = if params.rate > 0.0 && params.rate.is_finite() { params.rate } else { 1.0 };
    debug::log(format!(
        "run_play: start objects={} keys={} rate={rate} first_note={:.1} plan={} windows={:?}",
        objects.len(),
        keys,
        params.first_note_ms,
        params.plan.is_some(),
        params.windows
    ));
    let sched = build_schedule(&objects, &params);
    for w in &sched.warnings {
        debug::log(format!("plan warning: {w}"));
    }
    let scans = params.timing.key_scancodes_for(keys);
    debug::log(format!(
        "run_play: taps={} per_column={:?} scans={:?}",
        sched.tap_count(),
        sched.columns.iter().map(|c| c.len()).collect::<Vec<_>>(),
        scans
    ));
    if sched.tap_count() == 0 {
        debug::log("run_play: nothing to play (all objects are in the past or all misses)");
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
            .name("glide-mania-resync".to_owned())
            .spawn(move || sync_worker(sync_wall, first_note_ms, rate, &shift, &done, &stop))
            .ok()
    };

    let mut handles = Vec::new();
    for (col, taps) in sched.columns.iter().enumerate() {
        if taps.is_empty() {
            continue;
        }
        let taps = taps.clone();
        let scan = scans.get(col).copied().unwrap_or(0);
        let shift = Arc::clone(&shift);
        let stop = Arc::clone(&stop);
        if let Ok(h) = std::thread::Builder::new()
            .name(format!("glide-mania-col{col}"))
            .spawn(move || run_column(taps, scan, &shift, &stop))
        {
            handles.push(h);
        }
    }
    for h in handles {
        let _ = h.join();
    }
    done.store(true, Ordering::Relaxed);
    if let Some(h) = sync_handle {
        let _ = h.join();
    }
    debug::log("run_play: finished");
}

// ─────────────────────────── Tests ───────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mania::pp::Counts;
    use crate::mania::plan::{build_plan, PlanObject};

    fn w8() -> ManiaWindows {
        ManiaWindows::from_od(8.0, 1.0, false, false)
    }

    fn note(t: i64, col: usize) -> ManiaObject {
        ManiaObject {
            time_ms: t,
            end_time_ms: t,
            column: col,
            is_hold: false,
        }
    }

    fn hold(t: i64, e: i64, col: usize) -> ManiaObject {
        ManiaObject {
            time_ms: t,
            end_time_ms: e,
            column: col,
            is_hold: true,
        }
    }

    fn params(objects: &[ManiaObject], plan: Option<Vec<NotePlan>>) -> PlayParams {
        PlayParams {
            sync_wall: Instant::now() + Duration::from_secs(30),
            first_note_ms: objects[0].time_ms as f64,
            rate: 1.0,
            windows: w8(),
            keys: 4,
            plan,
            timing: BotTiming::default(),
            seed: 1,
        }
    }

    #[test]
    fn perfect_run_schedule() {
        let objs = vec![
            note(1000, 0),
            note(1100, 1),
            hold(1200, 1600, 2),
            note(2000, 3),
        ];
        let p = params(&objs, None);
        let s = build_schedule(&objs, &p);
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        assert_eq!(s.columns.len(), 4);
        for (col, taps) in s.columns.iter().enumerate() {
            assert_eq!(taps.len(), 1, "column {col}");
            let t0 = shift_ms(p.sync_wall, objs[col].time_ms as f64 - p.first_note_ms);
            assert!(diff_ms(taps[0].down, t0).abs() < 0.01);
            let expect_up = if objs[col].is_hold { 1600.0 } else { objs[col].time_ms as f64 + DEFAULT_TAP_HOLD_MS };
            let up = shift_ms(p.sync_wall, expect_up - p.first_note_ms);
            assert!(diff_ms(taps[0].up, up).abs() < 0.01, "col {col} up");
        }
        // Hold on column 2 goes down at 1200 and comes up at 1600.
        assert!(s.columns[2][0].up > s.columns[2][0].down);
    }

    fn classify(offset_ms: f64, w: &ManiaWindows) -> Judgement {
        let a = offset_ms.abs();
        if a <= w.perfect {
            Judgement::Perfect
        } else if a <= w.great {
            Judgement::Great
        } else if a <= w.good {
            Judgement::Good
        } else if a <= w.ok {
            Judgement::Ok
        } else if a <= w.meh {
            Judgement::Meh
        } else {
            Judgement::Miss
        }
    }

    #[test]
    fn target_plan_hits_requested_counts() {
        // 40 notes + 8 holds with generous spacing (no SameColumn congestion).
        let mut objs = Vec::new();
        let mut t = 1000i64;
        for i in 0..48 {
            let col = (i * 3 + 1) % 4;
            if i % 6 == 2 {
                objs.push(hold(t, t + 260, col));
            } else {
                objs.push(note(t, col));
            }
            t += 300;
        }
        let plan_objs: Vec<PlanObject> = objs
            .iter()
            .map(|o| PlanObject {
                kind: if o.is_hold { "hold" } else { "note" }.to_owned(),
                time_ms: o.time_ms,
                end_time_ms: if o.is_hold { Some(o.end_time_ms) } else { None },
            })
            .collect();
        let target = Counts {
            perfect: 10,
            great: 8,
            good: 5,
            ok: 4,
            meh: 3,
            miss: 6,
        };
        let slots = objs.iter().map(|o| if o.is_hold { 2 } else { 1 }).sum::<i64>();
        assert_eq!(target.total(), 36);
        assert!(slots == 56);
        let out = build_plan(&plan_objs, target, 7);
        assert!(out.ok, "{out:?}");
        // Unfilled slots become Perfects: 56 slots - 26 requested non-Perfect.
        let expected = out.counts.expect("plan counts");
        assert_eq!(expected.perfect, 30);
        assert_eq!(expected.total(), 56);
        // Convert codes to NotePlan.
        let plan: Vec<NotePlan> = out
            .judgements
            .iter()
            .map(|code| {
                let chars: Vec<char> = code.chars().collect();
                let head = Judgement::from_code(&chars[0].to_string()).unwrap();
                let tail = chars.get(1).map(|c| Judgement::from_code(&c.to_string()).unwrap());
                NotePlan { head, tail }
            })
            .collect();
        let p = params(&objs, Some(plan.clone()));
        let w = p.windows;
        let s = build_schedule(&objs, &p);
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);

        // Evaluate every planned slot from the generated timeline.
        let mut got = Counts::default();
        for (i, o) in objs.iter().enumerate() {
            let col = o.column;
            let t0 = shift_ms(p.sync_wall, o.time_ms as f64 - p.first_note_ms);
            let want = plan[i];
            if !o.is_hold {
                // Find the tap at this note time (a planned Miss has none).
                let tap = s.columns[col]
                    .iter()
                    .find(|tap| diff_ms(tap.down, t0).abs() < w.miss);
                match (want.head, tap) {
                    (Judgement::Miss, None) => {
                        got.set(Judgement::Miss, got.get(Judgement::Miss) + 1);
                    }
                    (j, Some(tap)) => {
                        let got_j = classify(diff_ms(tap.down, t0), &w);
                        assert_eq!(got_j, j, "object {i} head");
                        got.set(got_j, got.get(got_j) + 1);
                    }
                    (j, None) => panic!("object {i}: planned {j:?} but no tap found"),
                }
            } else {
                let end = shift_ms(p.sync_wall, o.end_time_ms as f64 - p.first_note_ms);
                let tail = want.tail.unwrap();
                let at_head = |tap: &KeyTap| diff_ms(tap.down, t0).abs() < w.miss;
                let near_tail = |tap: &KeyTap| {
                    tap.up >= t0 && diff_ms(tap.up, end).abs() < TAIL_LENIENCE * w.miss + 12.0
                };
                match (want.head, tail) {
                    (Judgement::Miss, Judgement::Miss) => {
                        assert!(
                            !s.columns[col].iter().any(|t| at_head(t) || near_tail(t)),
                            "hold {i}: a Miss/Miss hold must not have a judging tap"
                        );
                        got.set(Judgement::Miss, got.get(Judgement::Miss) + 2);
                    }
                    (Judgement::Miss, _) => {
                        let tap = s.columns[col]
                            .iter()
                            .find(|t| near_tail(t))
                            .unwrap_or_else(|| panic!("hold {i}: no tail tap for {want:?}"));
                        assert!(!at_head(tap), "hold {i}: a missed head must not be pressed at the head");
                        let off = diff_ms(tap.up, end) / TAIL_LENIENCE;
                        let raw = classify(off, &w);
                        // Lazer caps the tail at Meh when the head was missed.
                        let j = if raw < Judgement::Meh { Judgement::Meh } else { raw };
                        assert_eq!(j, Judgement::Meh, "hold {i}: missed-head tail should be Meh (off {off:.1})");
                        got.set(Judgement::Miss, got.get(Judgement::Miss) + 1);
                        got.set(j, got.get(j) + 1);
                    }
                    (_, tail) => {
                        let tap = s.columns[col]
                            .iter()
                            .find(|t| at_head(t))
                            .unwrap_or_else(|| panic!("hold {i}: head tap missing for {want:?}"));
                        let hj = classify(diff_ms(tap.down, t0), &w);
                        assert_eq!(hj, want.head, "hold {i} head");
                        got.set(hj, got.get(hj) + 1);
                        let off = diff_ms(tap.up, end) / TAIL_LENIENCE;
                        let tj = if tail == Judgement::Miss {
                            assert!(
                                off < -w.meh && off > -w.miss,
                                "hold {i}: tail Miss release should sit in the miss band: {off}"
                            );
                            Judgement::Miss
                        } else {
                            classify(off, &w)
                        };
                        assert_eq!(tj, tail, "hold {i} tail (offset {off:.1})");
                        got.set(tj, got.get(tj) + 1);
                    }
                }
            }
        }
        assert_eq!(got, expected, "realised counts must match the requested target");
    }

    #[test]
    fn congested_target_is_repaired_without_crashing() {
        // Dense same-column jack: 4 notes 25 ms apart; ask for Oks on all of
        // them. Only limited placements are geometrically possible.
        let objs = vec![
            note(1000, 0),
            note(1025, 0),
            note(1050, 0),
            note(1075, 0),
        ];
        let plan = vec![
            NotePlan { head: Judgement::Ok, tail: None },
            NotePlan { head: Judgement::Ok, tail: None },
            NotePlan { head: Judgement::Ok, tail: None },
            NotePlan { head: Judgement::Ok, tail: None },
        ];
        let p = params(&objs, Some(plan));
        let s = build_schedule(&objs, &p);
        // Taps never overlap in a column and are ordered.
        for taps in &s.columns {
            for pair in taps.windows(2) {
                assert!(pair[0].up < pair[1].down, "overlapping taps");
            }
            for tap in taps {
                assert!(tap.down < tap.up);
            }
        }
        // A plan infeasible in full must leave notes for the game (counts are
        // reported through warnings when fallback changed them).
        assert!(s.tap_count() <= 4);
    }

    #[test]
    fn hold_short_cannot_take_tail_miss() {
        // A 40 ms hold: head at 1000, tail at 1040. Tail Miss needs a release
        // at end - 1.5*meh - 4 which is before the head; must rebalance.
        let objs = vec![hold(1000, 1040, 0), note(2000, 0)];
        let plan = vec![
            NotePlan { head: Judgement::Perfect, tail: Some(Judgement::Miss) },
            NotePlan { head: Judgement::Perfect, tail: None },
        ];
        let p = params(&objs, Some(plan));
        let s = build_schedule(&objs, &p);
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        // The Miss moved to the other object's note slot.
        let col0 = &s.columns[0];
        let end = shift_ms(p.sync_wall, 1040.0 - 1000.0);
        // First tap holds to the tail (Perfect tail) instead of releasing early.
        assert!(col0[0].up >= shift_ms(end, -w8().perfect));
    }

    #[test]
    fn keys_and_parsing() {
        assert_eq!(default_key_scancodes(4), vec![SC_D, SC_F, SC_J, SC_K]);
        assert_eq!(
            default_key_scancodes(7),
            vec![SC_S, SC_D, SC_F, SC_SPACE, SC_J, SC_K, SC_L]
        );
        assert_eq!(default_key_scancodes(10).len(), 10);
        for k in 1..=10 {
            let v = default_key_scancodes(k);
            assert_eq!(v.len(), k);
            let mut sorted = v.clone();
            sorted.sort_unstable();
            sorted.dedup();
            assert_eq!(sorted.len(), k, "duplicate default keys for {k}K");
        }
        assert_eq!(
            parse_key_names("d f j k").unwrap(),
            vec![SC_D, SC_F, SC_J, SC_K]
        );
        assert_eq!(parse_key_names("A, S ; Space").unwrap(), vec![SC_A, SC_S, SC_SEMICOLON, SC_SPACE]);
        assert!(parse_key_names("d f nope").is_err());
        assert!(parse_key_names("d d").is_err());
        assert!(parse_key_names("   ").is_err());
        assert!(parse_key_names("a b c d e f g h i j k").is_err());

        let mut t = BotTiming::default();
        assert!(!t.keys_overridden);
        assert_eq!(t.key_scancodes_for(4), default_key_scancodes(4));
        t.keys_overridden = true;
        t.key_scan_codes[..4].copy_from_slice(&[SC_A, SC_S, SC_K, SC_L]);
        assert_eq!(t.override_key_count(), 4);
        assert_eq!(t.key_scancodes_for(4), vec![SC_A, SC_S, SC_K, SC_L]);
        // Not enough override keys for a 7K map -> fall back to default keys.
        assert_eq!(t.key_scancodes_for(7), default_key_scancodes(7));
    }

    #[test]
    fn resync_math() {
        let want = shift_from_mean_offset(0, -26.0, 1.0, RESYNC_MIN_DELTA_US).expect("correction");
        assert_eq!(want, 26_000);
        assert_eq!(shift_from_mean_offset(want, -26.0, 1.0, RESYNC_MIN_DELTA_US), None);
        assert_eq!(shift_from_mean_offset(0, 1.0, 1.0, RESYNC_MIN_DELTA_US), None);
        let want = shift_from_mean_offset(0, 5_000.0, 1.0, RESYNC_MIN_DELTA_US).expect("jump");
        assert_eq!(want, -5_000_000);
        let want = shift_from_mean_offset(0, 90.0, 1.5, RESYNC_MIN_DELTA_US).expect("rate");
        assert_eq!(want, -60_000);
    }

    #[test]
    fn missed_note_keeps_column_clear_until_auto_miss() {
        // A Miss note at 1000 followed by a Great request 60 ms later in the
        // same column: the Great press would land inside the missed note's
        // still-hittable window, so the planner must rebalance (giving the
        // Perfect to the first note and the Miss to the second).
        let objs = vec![note(1000, 0), note(1060, 0)];
        let plan = vec![
            NotePlan { head: Judgement::Miss, tail: None },
            NotePlan { head: Judgement::Great, tail: None },
        ];
        let p = params(&objs, Some(plan));
        let s = build_schedule(&objs, &p);
        // The Great could not be placed, so a warning must say so.
        assert!(
            s.warnings.iter().any(|w| w.contains("Great") && w.contains("played 0")),
            "warnings: {:?}",
            s.warnings
        );
        assert_eq!(s.tap_count(), 1);
        let w = p.windows;
        // The remaining tap is the first note, hit Perfect on time.
        let first = shift_ms(p.sync_wall, 0.0);
        assert!(diff_ms(s.columns[0][0].down, first).abs() < 0.01);
        assert!(diff_ms(s.columns[0][0].down, first).abs() < w.perfect);
    }
}
