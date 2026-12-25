//! Application state + control loop for the osu!taiko view of Glide.
//!
//! `logic()` runs before every repaint (even when the window is hidden) and
//! handles everything non-visual: draining the Tosu feed, reacting to map and
//! ruleset changes, asking Tosu's lazer PP calculator for the converted taiko
//! star rating / object totals / PP, polling Q / W / F8, arming and starting
//! the bot. `ui()` only renders the main window and the overlay viewport.

use crate::taiko::controller::BotController;
use crate::taiko::feed::Feed;
use crate::taiko::overlay::{self, OverlayModel};
use crate::taiko::theme;
use eframe::egui;
use glide_core::input;
use glide_core::taiko::bot::{sync_wall_at, BotTiming};
use glide_core::taiko::osu::{parse_osu_file, TaikoBeatmap, TaikoObject};
use glide_core::taiko::plan::{normalize_counts, NormalizeOutput};
use glide_core::taiko::pp::{
    accuracy as calc_accuracy, accuracy_percent, grade as calc_grade, is_silver, Counts,
    TaikoWindows,
};
use glide_core::taiko::tosu::{clock_rate_from_mods, Snapshot};
use glide_core::tosu_api::{calculate_pp, mods_bits, CalcCounts, CalcResult};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Repaint cadence while idle (hotkeys are polled in `logic`).
const FRAME_INTERVAL: Duration = Duration::from_millis(16);
/// How long a transient note such as "Target reset — the map changed." stays.
const NOTE_DURATION_SECS: u64 = 8;

// ─────────────────────────── Play clock tracking ─────────────────────────────

/// Tracks whether Tosu's song clock is a trustworthy gameplay clock.
///
/// osu!lazer reports `state = "play"` while the map is still loading, and
/// during that time `beatmap.time.live` keeps running with the song-select
/// preview position. Only after loading finishes does the clock rewind to
/// roughly 0 and start the real play. This state machine detects that rewind
/// (or a clock sitting at the start of the map) and refuses to auto-start
/// before it.
struct PlayClock {
    prev_state: String,
    last_live: Option<f64>,
    last_change_at: Option<Instant>,
    play_since: Option<Instant>,
    /// The gameplay clock has been identified for the current play session.
    gameplay_clock: bool,
}

impl Default for PlayClock {
    fn default() -> Self {
        Self {
            prev_state: String::new(),
            last_live: None,
            last_change_at: None,
            play_since: None,
            gameplay_clock: false,
        }
    }
}

impl PlayClock {
    fn observe(&mut self, state: &str, live: Option<f64>, now: Instant) {
        if state != self.prev_state {
            self.prev_state = state.to_owned();
            self.last_live = None;
            self.last_change_at = None;
            self.gameplay_clock = false;
            self.play_since = if state == "play" { Some(now) } else { None };
        }
        if state != "play" {
            return;
        }
        let Some(lv) = live.filter(|v| v.is_finite()) else {
            return;
        };
        let mut changed = false;
        if let Some(prev) = self.last_live {
            if lv < prev - 500.0 {
                // Clock rewound (select preview / load carry-over -> real
                // gameplay clock, or a retry). This is the reliable signal.
                self.gameplay_clock = true;
                changed = true;
            } else if (lv - prev).abs() > 0.5 {
                changed = true;
            }
        } else {
            changed = true;
        }
        self.last_live = Some(lv);
        if changed {
            self.last_change_at = Some(now);
        }
        // A clock sitting at the very start of the map can only be gameplay.
        if (-500.0..=250.0).contains(&lv) {
            self.gameplay_clock = true;
        }
    }

    /// True when the song clock is advancing (not paused/frozen on a fail or
    /// loading screen).
    fn running(&self, now: Instant) -> bool {
        self.last_change_at
            .map(|t| now.saturating_duration_since(t) <= Duration::from_millis(700))
            .unwrap_or(false)
    }

    /// True when the clock is a real gameplay clock (not the stale preview
    /// clock during loading). If Glide was opened while a play was already in
    /// progress, a few seconds of advancing clock are accepted as gameplay.
    fn trustworthy_for_manual_start(&self, now: Instant) -> bool {
        self.gameplay_clock
            || self
                .play_since
                .map(|t| now.saturating_duration_since(t) >= Duration::from_secs(4))
                .unwrap_or(false)
    }
}

// ─────────────────────────── View models ─────────────────────────────────────

/// Target prediction for the loaded map: the perfect run by default, or the
/// entered target counts.
#[derive(Clone, Debug)]
pub struct TargetView {
    /// Percent rounded to 2 decimals (as shown in-game).
    pub acc_percent: f64,
    pub pp: f64,
    pub grade: String,
    /// Filled counts (unassigned judgement slots become Greats).
    pub counts: Counts,
    /// True when no custom counts were entered (perfect run).
    pub perfect: bool,
}

/// Current play (live) or final results, used for the HUD and deltas.
#[derive(Clone, Debug)]
pub struct LiveView {
    pub label: &'static str,
    /// Percent, 0..100.
    pub accuracy: f64,
    pub pp: f64,
    pub grade: String,
    pub counts: Counts,
    pub combo: i64,
    pub max_combo: i64,
    pub progress: Option<f32>,
}

#[derive(Clone, Debug, Default)]
pub struct CountInputs {
    pub great: String,
    pub ok: String,
    pub miss: String,
}

impl CountInputs {
    pub fn clear(&mut self) {
        self.great.clear();
        self.ok.clear();
        self.miss.clear();
    }

    pub fn any_text(&self) -> bool {
        [&self.great, &self.ok, &self.miss]
            .iter()
            .any(|s| !s.trim().is_empty())
    }

    pub fn has_nonzero(&self) -> bool {
        [&self.great, &self.ok, &self.miss]
            .iter()
            .any(|s| parse_count_field(s).map(|v| v != 0).unwrap_or(false))
    }
}

pub struct LoadedBg {
    pub tex: egui::TextureHandle,
}

/// Object counts of the parsed taiko beatmap (native or converted).
#[derive(Clone, Copy, Debug, Default)]
pub struct ParsedStats {
    pub hits: i64,
    pub strong: i64,
    pub drumrolls: i64,
    pub swells: i64,
    /// Great/Ok/Miss judgement slots: hits + one extra per strong hit.
    pub slots: i64,
}

/// Everything derived from the latest snapshot + count inputs + Tosu's PP
/// calculator reply. Recomputed every tick.
#[derive(Default)]
pub struct Derived {
    pub requested: Option<Counts>,
    pub input_error: Option<String>,
    pub target_mode: bool,
    pub normalize: Option<NormalizeOutput>,
    /// Friendly validation message when the requested counts can't be played.
    pub error_text: Option<String>,
    pub target: Option<TargetView>,
    pub live: Option<LiveView>,
    pub rate: f64,
    pub mods: Vec<String>,
    /// Taiko hit windows of the loaded map after mods (real-time ms).
    pub windows: Option<TaikoWindows>,
    /// Mod-adjusted taiko star rating (from Tosu's calculator).
    pub stars: f64,
    pub od: f64,
    pub hp: f64,
    /// Active osu! ruleset from Tosu (`osu`, `taiko`, `fruits`, `mania`).
    pub active_ruleset: String,
    /// True when osu! is currently in osu!taiko mode.
    pub ruleset_ok: bool,
    /// True while Tosu's PP calculator reply for the current counts is pending.
    pub pending: bool,
    /// True once the calculator reply for this map/mods has arrived.
    pub oracle_ready: bool,
    /// PP of a perfect (all Great) run, from Tosu's calculator.
    pub perfect_pp: Option<f64>,
    pub hits: i64,
    pub strong_hits: i64,
    pub drumrolls: i64,
    pub swells: i64,
    /// Judgement slots (hits + one extra per strong hit).
    pub slots: i64,
    pub max_combo: i64,
}

// ─────────────────────────── Parsing helpers ─────────────────────────────────

pub fn parse_count_field(s: &str) -> Result<i64, String> {
    let t = s.trim();
    if t.is_empty() {
        return Ok(0);
    }
    if !t.chars().all(|c| c.is_ascii_digit()) {
        return Err("Counts must be whole numbers, 0 or more.".to_owned());
    }
    t.parse::<i64>()
        .map_err(|_| "That number is too large.".to_owned())
}

fn friendly_norm_error(err: &str, norm: &NormalizeOutput) -> String {
    match err {
        "counts exceed judgement count" => format!(
            "Counts add up to {} but the map only has {} judgement slots.",
            norm.requested.total(),
            norm.total
        ),
        "negative count" => "Counts can't be negative.".to_owned(),
        "no judgement slots" => "This map has no objects to hit.".to_owned(),
        other => other.to_owned(),
    }
}

/// Human name of an osu! ruleset short name.
pub fn ruleset_label(ruleset: &str) -> &'static str {
    match ruleset.to_ascii_lowercase().as_str() {
        "osu" | "" => "osu!standard",
        "taiko" => "osu!taiko",
        "fruits" | "catch" => "osu!catch",
        "mania" => "osu!mania",
        _ => "another mode",
    }
}

/// Hint shown when osu! is in a different ruleset than the taiko tab.
pub fn ruleset_hint(ruleset: &str) -> String {
    format!(
        "osu! is in {} mode — switch to osu!taiko in osu!.",
        ruleset_label(ruleset)
    )
}

fn map_key_of(snap: &Snapshot) -> Option<String> {
    let bm = snap.beatmap.as_ref()?;
    let checksum = bm.checksum.trim();
    let base = if !checksum.is_empty() {
        format!("md5:{checksum}")
    } else {
        snap.beatmap_path
            .as_ref()
            .map(|p| format!("path:{}", p.display()))?
    };
    Some(format!("{base}|r:{}", snap.ruleset))
}

/// Build the live/results HUD view from a Tosu snapshot.
pub fn build_live_view(snap: &Snapshot) -> Option<LiveView> {
    match snap.state.as_str() {
        "play" => {
            let p = &snap.play;
            let counts = Counts {
                great: p.hits.great,
                ok: p.hits.ok,
                miss: p.hits.miss,
            };
            let total = counts.total();
            let (accuracy, acc_frac) = if total <= 0 {
                let a = if p.accuracy.is_finite() && p.accuracy > 0.0 {
                    p.accuracy.min(100.0)
                } else {
                    100.0
                };
                (a, a / 100.0)
            } else if p.accuracy.is_finite() && p.accuracy > 0.0 && p.accuracy <= 100.0 {
                (p.accuracy, p.accuracy / 100.0)
            } else {
                let f = calc_accuracy(&counts);
                (f * 100.0, f)
            };
            let mut grade = p.rank_current.trim().to_uppercase();
            if grade.is_empty() {
                grade = calc_grade(&counts, acc_frac, is_silver(&p.mods));
            }
            let max_combo = snap.beatmap.as_ref().map(|b| b.max_combo).unwrap_or(0);
            let last = snap
                .beatmap
                .as_ref()
                .map(|b| b.last_object_ms)
                .unwrap_or(0);
            let live_ms = snap.beatmap.as_ref().and_then(|b| b.live_ms);
            let progress = if last > 0 {
                live_ms.map(|l| (l / last as f64).clamp(0.0, 1.0) as f32)
            } else {
                None
            };
            Some(LiveView {
                label: "LIVE",
                accuracy,
                pp: p.pp_current,
                grade,
                counts,
                combo: p.combo_current,
                max_combo,
                progress,
            })
        }
        "resultScreen" => {
            let r = snap.results.as_ref()?;
            let counts = Counts {
                great: r.hits.great,
                ok: r.hits.ok,
                miss: r.hits.miss,
            };
            let (accuracy, acc_frac) = if r.accuracy.is_finite() && r.accuracy > 0.0 && r.accuracy <= 100.0
            {
                (r.accuracy, r.accuracy / 100.0)
            } else {
                let f = calc_accuracy(&counts);
                (f * 100.0, f)
            };
            let mut grade = r.rank.trim().to_uppercase();
            if grade.is_empty() {
                grade = calc_grade(&counts, acc_frac, is_silver(&r.mods));
            }
            let map_combo = snap.beatmap.as_ref().map(|b| b.max_combo).unwrap_or(0);
            Some(LiveView {
                label: "RESULT",
                accuracy,
                pp: r.pp,
                grade,
                counts,
                combo: r.max_combo,
                max_combo: map_combo.max(r.max_combo),
                progress: Some(1.0),
            })
        }
        _ => None,
    }
}

fn load_background(ctx: &egui::Context, path: &Path) -> Option<LoadedBg> {
    // osu!lazer stores beatmap files in its hashed `files` store with no file
    // extension, so the format has to be sniffed from the content.
    let reader = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let img = reader.decode().ok()?;
    // Thumbnail keeps the texture small; map cards never need full resolution.
    let thumb = img.thumbnail(960, 540).to_rgba8();
    let (w, h) = thumb.dimensions();
    let color =
        egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], thumb.as_raw());
    let tex = ctx.load_texture("glide-map-bg", color, egui::TextureOptions::LINEAR);
    Some(LoadedBg { tex })
}

// ─────────────────────────── Tosu PP calculator cache ────────────────────────

const ORACLE_CACHE_MAX: usize = 128;
/// Do not retry a failed request more often than this.
const ORACLE_RETRY_AFTER: Duration = Duration::from_millis(700);

/// Asynchronous cache in front of Tosu's `/api/calculate/pp`. Requests run on
/// short-lived threads so the UI never blocks; replies are keyed by the exact
/// request (map path + mods + counts) and stale replies are ignored.
struct Oracle {
    cache: HashMap<String, Result<CalcResult, String>>,
    spawned: Option<String>,
    tx: Sender<(String, Result<CalcResult, String>)>,
    rx: Receiver<(String, Result<CalcResult, String>)>,
    last_fail: Option<(Instant, String)>,
}

impl Oracle {
    fn new() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        Self {
            cache: HashMap::new(),
            spawned: None,
            tx,
            rx,
            last_fail: None,
        }
    }

    fn poll(&mut self) {
        while let Ok((key, res)) = self.rx.try_recv() {
            if self.spawned.as_deref() == Some(key.as_str()) {
                self.spawned = None;
            }
            match &res {
                Ok(_) => self.last_fail = None,
                Err(e) => {
                    self.last_fail = Some((Instant::now(), e.clone()));
                    glide_core::debug::log(format!("taiko oracle error: {e}"));
                }
            }
            if self.cache.len() > ORACLE_CACHE_MAX {
                self.cache.clear();
            }
            self.cache.insert(key, res);
        }
    }

    fn peek(&self, key: &str) -> Option<&Result<CalcResult, String>> {
        self.cache.get(key)
    }

    /// Most recent failure, when it is still fresh enough to show the user.
    fn last_error(&self) -> Option<String> {
        self.last_fail
            .as_ref()
            .filter(|(t, _)| t.elapsed() < Duration::from_secs(6))
            .map(|(_, e)| e.clone())
    }

    /// Ask for `key` unless it is cached, already running, or Tosu just
    /// failed (so an offline Tosu is not hammered).
    fn request(&mut self, key: &str, path: &str, mods: u32, counts: CalcCounts) {
        if self.cache.contains_key(key) || self.spawned.as_deref() == Some(key) {
            return;
        }
        if let Some((t, _)) = &self.last_fail {
            if t.elapsed() < ORACLE_RETRY_AFTER {
                return;
            }
        }
        self.spawned = Some(key.to_owned());
        let tx = self.tx.clone();
        let key_owned = key.to_owned();
        let path = path.to_owned();
        let _ = std::thread::Builder::new()
            .name("glide-taiko-pp".to_owned())
            .spawn(move || {
                let res = calculate_pp(&path, 1, mods, &counts);
                let _ = tx.send((key_owned, res));
            });
    }

    fn diff_key(path: &str, mods: u32) -> String {
        format!("d|{path}|{mods}")
    }

    fn target_key(path: &str, mods: u32, c: &Counts) -> String {
        format!("t|{path}|{mods}|{}|{}|{}", c.great, c.ok, c.miss)
    }
}

// ─────────────────────────── Application ─────────────────────────────────────

pub struct GlideApp {
    feed: Feed,
    ws_stop: Arc<AtomicBool>,
    ws_thread: Option<std::thread::JoinHandle<()>>,
    last_seq: u64,

    pub(crate) snap: Option<Snapshot>,
    pub(crate) tosu_connected: bool,

    /// Current map + ruleset identity.
    pub(crate) map_key: Option<String>,
    /// Taiko objects (native or converted from standard) for the bot.
    pub(crate) objects: Option<Arc<Vec<TaikoObject>>>,
    /// Object counts of the parsed beatmap.
    parsed: ParsedStats,
    pub(crate) map_error: Option<String>,
    pub(crate) bg: Option<LoadedBg>,

    pub(crate) inputs: CountInputs,
    /// Transient info note (e.g. "Target reset — the map changed.").
    pub(crate) note: Option<(String, Instant)>,

    pub(crate) overlay_visible: bool,
    /// Selected game-mode row in the sidebar (taiko is row 1).
    pub(crate) ui_mode: usize,
    /// Set when a sidebar tab that belongs to another view is clicked
    /// (osu! = 0, catch = 2, mania = 3); the root app switches views.
    pub switch_to: Option<usize>,
    pub(crate) controller: BotController,
    pub(crate) derived: Derived,
    oracle: Oracle,

    prev_keys: (bool, bool, bool),
    clock: PlayClock,
    /// Q was pressed mid-play while osu! was paused: start as soon as the
    /// gameplay clock runs again.
    arm_resume: bool,
    paused_snaps: u32,
    play_obs_logs: u32,
    dbg_last_state: String,
    dbg_last_play_log: Option<Instant>,
}

impl GlideApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::install_fonts(&cc.egui_ctx);
        theme::apply_style(&cc.egui_ctx);

        let timing = BotTiming::default();

        let ws_stop = Arc::new(AtomicBool::new(false));
        let (feed, ws_thread) = Feed::spawn(Arc::clone(&ws_stop));

        Self {
            feed,
            ws_stop,
            ws_thread,
            last_seq: 0,
            snap: None,
            tosu_connected: false,
            map_key: None,
            objects: None,
            parsed: ParsedStats::default(),
            map_error: None,
            bg: None,
            inputs: CountInputs::default(),
            note: None,
            overlay_visible: true,
            ui_mode: 1,
            switch_to: None,
            controller: BotController::new(timing),
            derived: Derived {
                rate: 1.0,
                ..Default::default()
            },
            oracle: Oracle::new(),
            prev_keys: (false, false, false),
            clock: PlayClock::default(),
            arm_resume: false,
            paused_snaps: 0,
            play_obs_logs: 0,
            dbg_last_state: String::new(),
            dbg_last_play_log: None,
        }
    }

    /// Called by the root app when the user switches to another ruleset tab:
    /// stop any armed/running bot and drop the pending switch request.
    pub fn leave_mode(&mut self) {
        self.switch_to = None;
        if self.controller.is_running() || self.controller.armed || self.controller.auto_started {
            self.controller.stop();
        }
        self.arm_resume = false;
    }

    // ── Feed + snapshot handling ──

    fn pump_tosu(&mut self, ctx: &egui::Context, now: Instant) {
        let (seq, latest, connected) = self.feed.poll();
        self.tosu_connected = connected;
        if seq == self.last_seq {
            return;
        }
        self.last_seq = seq;
        let Some(snap) = latest else {
            return;
        };

        self.controller.poll_finished();
        self.apply_map_change(ctx, &snap, now);
        self.snap = Some(snap.clone());
        self.refresh_derived();

        let state = snap.state.as_str();
        let live_dbg = snap.beatmap.as_ref().and_then(|b| b.live_ms);
        // Feed the running bot's clock resync with the game's live clock.
        // The snapshot is anchored at the time it arrived, not at this poll.
        if state == "play" && !snap.paused {
            match live_dbg {
                Some(live) => {
                    let age_ms =
                        now.saturating_duration_since(snap.received_at).as_secs_f64() * 1000.0;
                    glide_core::taiko::bot::live_clock().set_at(live, age_ms);
                }
                None => glide_core::taiko::bot::live_clock().clear(),
            }
        } else {
            glide_core::taiko::bot::live_clock().clear();
        }
        self.clock.observe(state, live_dbg, now);

        // Trace the lead-in / start window so start-timing problems are visible.
        if state == "play"
            && live_dbg.map(|v| (-4000.0..=2500.0).contains(&v)).unwrap_or(false)
            && self.play_obs_logs < 60
        {
            self.play_obs_logs += 1;
            glide_core::debug::log(format!(
                "snap[play]: live={live_dbg:?} paused={} focused={} age_ms={:.1} clock_gameplay={} clock_running={} armed={} running={}",
                snap.paused,
                snap.focused,
                now.saturating_duration_since(snap.received_at).as_secs_f64() * 1000.0,
                self.clock.gameplay_clock,
                self.clock.running(now),
                self.controller.armed,
                self.controller.is_running(),
            ));
        }
        if state != self.dbg_last_state {
            self.dbg_last_state = state.to_owned();
            glide_core::debug::log(format!(
                "pump_tosu: state -> {state} ruleset={} live={live_dbg:?} age_ms={:.1} objects={} armed={} running={} auto_started={} clock_gameplay={} clock_running={}",
                snap.ruleset,
                now.saturating_duration_since(snap.received_at).as_secs_f64() * 1000.0,
                self.objects.as_ref().map(|o| o.len()).unwrap_or(0),
                self.controller.armed,
                self.controller.is_running(),
                self.controller.auto_started,
                self.clock.gameplay_clock,
                self.clock.running(now),
            ));
        }
        if state == "play"
            && self
                .dbg_last_play_log
                .map(|t| now.saturating_duration_since(t) >= Duration::from_millis(500))
                .unwrap_or(true)
        {
            self.dbg_last_play_log = Some(now);
            glide_core::debug::log(format!(
                "play tick: live={:?} age_ms={:.1} running={} hits={}/{}/{} combo={}",
                live_dbg,
                now.saturating_duration_since(snap.received_at).as_secs_f64() * 1000.0,
                self.controller.is_running(),
                snap.play.hits.great,
                snap.play.hits.ok,
                snap.play.hits.miss,
                snap.play.combo_current,
            ));
        }
        if state != "play" {
            if self.controller.is_running() {
                // The map ended or the player left the play screen.
                self.controller.stop_with_status("Run ended.", false);
            }
            // Keep an arm made in the menus; clear the claimed flag.
            self.controller.auto_started = false;
            self.arm_resume = false;
            self.paused_snaps = 0;
            self.play_obs_logs = 0;
            return;
        }

        // osu!lazer pauses automatically when it loses focus (for example
        // when Glide is clicked). A running bot would keep tapping against a
        // frozen map, so stop it once the pause is confirmed.
        if snap.paused {
            self.paused_snaps += 1;
            if self.paused_snaps >= 2 && self.controller.is_running() {
                glide_core::debug::log(format!(
                    "pump_tosu: game paused, stopping bot (live={live_dbg:?})"
                ));
                self.controller.stop_with_status("Paused — bot stopped.", false);
            }
        } else {
            self.paused_snaps = 0;
        }

        // Auto-start: Q was pressed while not playing (starts at the map
        // start) or while paused (starts when the map resumes). The stale
        // song-select/loading clock must never trigger a start.
        if self.controller.armed && !self.controller.auto_started {
            let live = snap.beatmap.as_ref().and_then(|b| b.live_ms);
            let first = self
                .objects
                .as_ref()
                .and_then(|v| v.first())
                .map(|o| o.time_ms as f64);
            match (live, first) {
                (Some(live), Some(first)) => {
                    let min_live = self.controller.timing.auto_start_min_live_ms;
                    let max_live = self.controller.timing.auto_start_max_live_ms;
                    if !snap.paused
                        && self.clock.gameplay_clock
                        && self.clock.running(now)
                        && live >= min_live
                        && (live <= max_live || self.arm_resume)
                    {
                        glide_core::debug::log(format!(
                            "pump_tosu: AUTO-START live={live:.1} first={first:.1} age_ms={:.1} resume={}",
                            now.saturating_duration_since(snap.received_at).as_secs_f64() * 1000.0,
                            self.arm_resume
                        ));
                        self.arm_resume = false;
                        self.start_from_snapshot(&snap, live, first, now);
                    }
                }
                _ => {
                    if self.map_key.is_some()
                        && self.objects.is_none()
                        && snap.beatmap.is_some()
                        && self.map_error.is_some()
                    {
                        let msg = format!(
                            "Not started — {}.",
                            self.map_error.as_deref().unwrap_or("the .osu file is unavailable")
                        );
                        self.controller.disarm();
                        self.controller.set_status(msg, true);
                    }
                }
            }
        }
    }

    fn apply_map_change(&mut self, ctx: &egui::Context, snap: &Snapshot, now: Instant) {
        let new_key = map_key_of(snap);
        if new_key == self.map_key {
            return;
        }

        let was_running = self.controller.is_running();
        let was_armed = self.controller.armed || self.controller.auto_started;
        let had_target = self.inputs.has_nonzero();

        if was_running {
            self.controller
                .stop_with_status("Stopped — the map changed.", false);
        }
        if was_running || was_armed {
            self.controller.disarm();
            self.arm_resume = false;
            if !was_running && was_armed {
                self.controller
                    .set_status("Disarmed — the map changed.", false);
            }
        }

        self.map_key = new_key.clone();
        self.objects = None;
        self.parsed = ParsedStats::default();
        self.map_error = None;
        self.bg = None;

        if let Some(bm) = snap.beatmap.as_ref() {
            let ruleset_ok = if snap.ruleset.is_empty() {
                bm.is_native_taiko()
            } else {
                snap.is_taiko_ruleset()
            };
            if ruleset_ok {
                match &snap.beatmap_path {
                    Some(path) => match parse_osu_file(path) {
                        Ok(map) if !map.objects.is_empty() => {
                            let stats = stats_of(&map);
                            self.parsed = stats;
                            self.objects = Some(Arc::new(map.objects));
                        }
                        Ok(_) => {
                            self.map_error = Some("the .osu file has no hit objects".to_owned());
                        }
                        Err(e) => {
                            self.map_error = Some(e);
                        }
                    },
                    None => {
                        self.map_error = Some("Tosu has not reported the .osu path".to_owned());
                    }
                }
            } else {
                self.map_error = Some(ruleset_hint(&snap.ruleset));
            }
            if let Some(bg_path) = &snap.background_path {
                self.bg = load_background(ctx, bg_path);
            }
        }

        // Custom target counts belong to the previous map: always clear.
        self.inputs.clear();
        if had_target && new_key.is_some() {
            self.note = Some(("Target reset — the map changed.".to_owned(), now));
        }
    }

    fn start_from_snapshot(&mut self, snap: &Snapshot, live: f64, first: f64, now: Instant) {
        self.refresh_derived();
        let Some(objects) = self.objects.clone() else {
            self.controller.disarm();
            self.controller.set_status(
                format!(
                    "Not started — {}.",
                    self.map_error
                        .as_deref()
                        .unwrap_or("the .osu file is unavailable")
                ),
                true,
            );
            return;
        };
        let Some(target) = self.derived.target.as_ref() else {
            let msg = self
                .derived
                .error_text
                .clone()
                .unwrap_or_else(|| "the prediction is not ready".to_owned());
            self.controller.disarm();
            self.controller.set_status(format!("Not started — {msg}"), true);
            return;
        };
        let Some(windows) = self.derived.windows else {
            let msg = self
                .derived
                .error_text
                .clone()
                .unwrap_or_else(|| "the hit windows are not available".to_owned());
            self.controller.disarm();
            self.controller.set_status(format!("Not started — {msg}"), true);
            return;
        };
        let rate = self.derived.rate;
        let target_mode = self.derived.target_mode;
        let counts = target.counts;
        let sync = sync_wall_at(live, first, rate, snap.received_at, now, &self.controller.timing);
        glide_core::debug::log(format!(
            "start_from_snapshot: live={live:.1} first={first:.1} rate={rate} age_ms={:.1} mods={:?} target_mode={target_mode} counts={counts:?} objects={} windows={windows:?}",
            now.saturating_duration_since(snap.received_at).as_secs_f64() * 1000.0,
            self.derived.mods,
            objects.len(),
        ));
        if let Err(e) = self.controller.start(
            &objects,
            counts,
            target_mode,
            sync,
            rate,
            windows,
        ) {
            self.controller.disarm();
            self.controller.set_status(format!("Not started — {e}."), true);
        }
    }

    fn refresh_derived(&mut self) {
        self.oracle.poll();
        let mut d = Derived {
            rate: 1.0,
            ..Default::default()
        };
        let mut path: Option<String> = None;
        let mut mods = 0u32;
        let mut ruleset = String::new();
        if let Some(s) = self.snap.as_ref() {
            d.rate = clock_rate_from_mods(&s.play.mods, s.play.rate);
            d.mods = s.play.mods.clone();
            d.live = build_live_view(s);
            ruleset = s.ruleset.clone();
            mods = mods_bits(&s.play.mods);
            path = s.beatmap_path.as_ref().map(|p| p.display().to_string());
            if let Some(bm) = s.beatmap.as_ref() {
                d.stars = bm.stars.total;
                d.od = bm.od_converted;
                d.hp = bm.hp_converted;
                d.max_combo = bm.max_combo;
                d.windows = Some(bm.hit_windows(d.rate));
            }
            d.ruleset_ok = if s.ruleset.is_empty() {
                s.beatmap.as_ref().map(|b| b.is_native_taiko()).unwrap_or(false)
            } else {
                s.is_taiko_ruleset()
            };
        }
        d.active_ruleset = ruleset.clone();
        d.hits = self.parsed.hits;
        d.strong_hits = self.parsed.strong;
        d.drumrolls = self.parsed.drumrolls;
        d.swells = self.parsed.swells;
        d.slots = self.parsed.slots;

        // Ask Tosu's calculator for the converted taiko difficulty of this map.
        let mut diff_reply: Option<CalcResult> = None;
        let diff_key = path
            .as_ref()
            .map(|p| Oracle::diff_key(p, mods));
        if d.ruleset_ok {
            if let (Some(p), Some(dk)) = (path.as_ref(), diff_key.as_ref()) {
                self.oracle.request(dk, p, mods, CalcCounts::default());
                if let Some(Ok(r)) = self.oracle.peek(dk) {
                    diff_reply = Some(r.clone());
                }
            }
        }
        if let Some(r) = &diff_reply {
            if r.difficulty.stars > 0.0 {
                d.stars = r.difficulty.stars;
            }
            if r.difficulty.max_combo > 0 {
                d.slots = r.difficulty.max_combo;
                d.max_combo = d.max_combo.max(r.difficulty.max_combo);
            }
            d.oracle_ready = true;
            d.perfect_pp = Some(r.pp);
        }
        if let Some(lv) = d.live.as_mut() {
            if d.max_combo > 0 {
                lv.max_combo = lv.max_combo.max(d.max_combo);
            }
        }

        let parsed = (|| -> Result<Counts, String> {
            Ok(Counts {
                great: parse_count_field(&self.inputs.great)?,
                ok: parse_count_field(&self.inputs.ok)?,
                miss: parse_count_field(&self.inputs.miss)?,
            })
        })();
        match parsed {
            Err(e) => {
                d.input_error = Some(e.clone());
                d.error_text = Some(e);
            }
            Ok(requested) => {
                d.requested = Some(requested);
                d.target_mode = requested != Counts::default();
                if !d.ruleset_ok {
                    if self.snap.as_ref().map(|s| s.beatmap.is_some()).unwrap_or(false) {
                        d.error_text = Some(ruleset_hint(&ruleset));
                    }
                } else if let Some(slots) = if d.slots > 0 { Some(d.slots) } else { None } {
                    let norm = normalize_counts(requested, slots);
                    if norm.valid {
                        let filled = norm.filled();
                        let mut target_reply = diff_reply.clone();
                        if d.target_mode {
                            if let Some(p) = path.as_ref() {
                                let tk = Oracle::target_key(p, mods, &requested);
                                let cc = CalcCounts {
                                    great: requested.great,
                                    ok: requested.ok,
                                    miss: requested.miss,
                                    ..Default::default()
                                };
                                self.oracle.request(&tk, p, mods, cc);
                                target_reply = match self.oracle.peek(&tk) {
                                    Some(Ok(r)) => Some(r.clone()),
                                    _ => None,
                                };
                            }
                        }
                        if let Some(rep) = target_reply {
                            let silver = is_silver(&d.mods);
                            let acc = calc_accuracy(&filled);
                            d.target = Some(TargetView {
                                acc_percent: accuracy_percent(acc),
                                pp: rep.pp,
                                grade: calc_grade(&filled, acc, silver),
                                counts: filled,
                                perfect: !d.target_mode,
                            });
                            d.normalize = Some(norm);
                        } else {
                            d.pending = true;
                            d.normalize = Some(norm);
                        }
                    } else {
                        d.error_text = Some(friendly_norm_error(
                            norm.error.as_deref().unwrap_or("Invalid counts."),
                            &norm,
                        ));
                        d.normalize = Some(norm);
                    }
                } else if self.snap.as_ref().map(|s| s.beatmap.is_some()).unwrap_or(false) {
                    // No object totals yet: either the calculator reply is
                    // still on its way, or Tosu's calculator failed.
                    if let Some(e) = self.oracle.last_error() {
                        d.error_text = Some(format!("Tosu's PP calculator did not answer: {e}"));
                    } else {
                        d.pending = true;
                    }
                }
            }
        }
        self.derived = d;
    }

    // ── Hotkeys / commands ──

    fn poll_hotkeys(&mut self, ctx: &egui::Context, now: Instant) {
        let fg = input::foreground_exe();
        let own = fg
            .as_deref()
            .map(|n| n.starts_with("glide"))
            .unwrap_or(false);
        let osu = fg.as_deref() == Some("osu!.exe");
        // While typing into a count field don't treat Q/W/F8 as hotkeys.
        let typing = own && ctx.memory(|m| m.focused().is_some());
        let allowed = (own || osu) && !typing;

        let q = allowed && input::key_pressed(input::VK_Q);
        let w = allowed && input::key_pressed(input::VK_W);
        let f8 = allowed && input::key_pressed(input::VK_F8);

        if q && !self.prev_keys.0 {
            self.on_q(now);
        }
        if w && !self.prev_keys.1 {
            self.on_w();
        }
        if f8 && !self.prev_keys.2 {
            self.overlay_visible = !self.overlay_visible;
        }
        self.prev_keys = (q, w, f8);
    }

    /// Q: start now if a play is running, otherwise arm for the next start.
    pub fn on_q(&mut self, now: Instant) {
        self.refresh_derived();
        let Some(snap) = self.snap.clone() else {
            self.controller
                .set_status("No Tosu data yet — is Tosu running?", true);
            return;
        };
        if snap.beatmap.is_none() {
            self.controller
                .set_status("No map loaded yet — hover a map in osu!.", true);
            return;
        }
        if !self.derived.ruleset_ok {
            let msg = ruleset_hint(&snap.ruleset);
            self.controller.disarm();
            self.controller.set_status(format!("Can't start — {msg}"), true);
            return;
        }
        let Some(objects) = self.objects.clone() else {
            self.controller.set_status(
                format!(
                    "Can't start — {}.",
                    self.map_error
                        .as_deref()
                        .unwrap_or("the .osu file is unavailable")
                ),
                true,
            );
            return;
        };
        let Some(target) = self.derived.target.as_ref() else {
            let msg = self
                .derived
                .error_text
                .clone()
                .unwrap_or_else(|| "fix the target counts first".to_owned());
            self.controller.set_status(msg, true);
            return;
        };
        let counts = target.counts;
        let Some(windows) = self.derived.windows else {
            self.controller.disarm();
            self.controller
                .set_status("Can't start — the hit windows are not available.", true);
            return;
        };
        let target_mode = self.derived.target_mode;
        let rate = self.derived.rate;
        let first = objects[0].time_ms as f64;

        if snap.state == "play" {
            if let Some(live) = snap.beatmap.as_ref().and_then(|b| b.live_ms) {
                // Immediate start is only safe once Tosu reports a real,
                // advancing gameplay clock (not the loading carry-over).
                if self.clock.trustworthy_for_manual_start(now)
                    && self.clock.running(now)
                    && live >= 0.0
                    && !snap.paused
                {
                    let sync = sync_wall_at(
                        live,
                        first,
                        rate,
                        snap.received_at,
                        now,
                        &self.controller.timing,
                    );
                    glide_core::debug::log(format!(
                        "on_q mid-play: live={live:.1} first={first:.1} rate={rate} age_ms={:.1} paused={} focused={} mods={:?} target_mode={target_mode} counts={counts:?} objects={}",
                        snap.paused,
                        snap.focused,
                        now.saturating_duration_since(snap.received_at).as_secs_f64() * 1000.0,
                        self.derived.mods,
                        objects.len(),
                    ));
                    if let Err(e) =
                        self.controller
                            .start(&objects, counts, target_mode, sync, rate, windows)
                    {
                        self.controller.disarm();
                        self.controller.set_status(format!("Can't start — {e}."), true);
                    }
                    return;
                }
            }
        }
        glide_core::debug::log(format!(
            "on_q arm: state={} live={:?} paused={} focused={} clock_gameplay={} clock_running={} trustworthy={} target_mode={target_mode}",
            snap.state,
            snap.beatmap.as_ref().and_then(|b| b.live_ms),
            snap.paused,
            snap.focused,
            self.clock.gameplay_clock,
            self.clock.running(now),
            self.clock.trustworthy_for_manual_start(now),
        ));
        self.controller.arm(target_mode);
        if snap.state == "play" {
            self.arm_resume = true;
            if snap.paused {
                self.controller.set_status(
                    "Armed — osu! is paused. Resume the map and the bot starts.",
                    false,
                );
            }
        }
    }

    /// W: stop the bot and cancel any arm.
    pub fn on_w(&mut self) {
        glide_core::debug::log(format!(
            "on_w: running={} armed={}",
            self.controller.is_running(),
            self.controller.armed
        ));
        self.arm_resume = false;
        self.controller.stop();
    }

    pub fn on_reset_counts(&mut self) {
        self.inputs.clear();
        self.note = None;
    }

    fn overlay_model(&self) -> OverlayModel {
        let bm = self.snap.as_ref().and_then(|s| s.beatmap.as_ref());
        let map_title = bm
            .map(|b| format!("{} — {}", b.artist, b.title))
            .unwrap_or_default();
        let has_map = bm.is_some();
        OverlayModel {
            connected: self.tosu_connected,
            state: self.snap.as_ref().map(|s| s.state.clone()).unwrap_or_default(),
            map_title,
            map_version: bm.map(|b| b.version.clone()).unwrap_or_default(),
            mods: self.derived.mods.clone(),
            live: self.derived.live.clone(),
            target: self.derived.target.clone(),
            target_error: if has_map && self.derived.target.is_none() {
                Some(
                    self.derived
                        .error_text
                        .clone()
                        .unwrap_or_else(|| "Set valid counts in Glide.".to_owned()),
                )
            } else {
                None
            },
            has_map,
            running: self.controller.is_running(),
            armed: self.controller.armed,
        }
    }
}

/// Object-count summary of a parsed taiko beatmap.
fn stats_of(map: &TaikoBeatmap) -> ParsedStats {
    ParsedStats {
        hits: map.hits as i64,
        strong: map.strong_hits as i64,
        drumrolls: map.drumrolls as i64,
        swells: map.swells as i64,
        slots: map.judgement_slots() as i64,
    }
}

impl Drop for GlideApp {
    fn drop(&mut self) {
        self.ws_stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.ws_thread.take() {
            let _ = h.join();
        }
    }
}

impl eframe::App for GlideApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        theme::BG.to_normalized_gamma_f32()
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let now = Instant::now();
        self.pump_tosu(ctx, now);
        self.controller.poll_finished();
        self.refresh_derived();
        self.poll_hotkeys(ctx, now);
        ctx.request_repaint_after(FRAME_INTERVAL);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(theme::BG))
            .show(ui, |ui| {
                let full = ui.max_rect();
                self.paint_backdrop(ui.painter(), full);
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(full)
                        .layout(egui::Layout::top_down(egui::Align::Min)),
                    |ui| {
                        self.draw_main(ui);
                    },
                );
            });

        // Overlay viewport: transparent, undecorated, always-on-top,
        // click-through; egui diffs the builder and shows/hides the window
        // when `overlay_visible` changes.
        let model = self.overlay_model();
        let visible = self.overlay_visible;
        ctx.show_viewport_immediate(
            overlay::overlay_id(),
            overlay::viewport_builder(visible),
            |ui, class| {
                if class == egui::ViewportClass::EmbeddedWindow || !visible {
                    return;
                }
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ui, |ui| {
                        overlay::draw(ui, &model);
                    });
            },
        );
    }
}

/// Expose the note-freshness helper for the UI module.
pub fn note_is_fresh(note: &Option<(String, Instant)>) -> bool {
    note.as_ref()
        .map(|(_, t)| t.elapsed().as_secs() < NOTE_DURATION_SECS)
        .unwrap_or(false)
}
