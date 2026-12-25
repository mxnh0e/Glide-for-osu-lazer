//! Application state + control loop for the osu!mania view of Glide.
//!
//! `logic()` runs before every repaint (even when the window is hidden) and
//! handles everything non-visual: draining the Tosu feed, reacting to map
//! changes, polling Q / W / F8, arming and starting the bot. `ui()` only
//! renders the main window and the overlay viewport.

use crate::mania::controller::BotController;
use crate::mania::feed::Feed;
use crate::mania::overlay::{self, OverlayModel};
use crate::mania::theme;
use eframe::egui;
use glide_core::mania::bot::{sync_wall_at, BotTiming, MAX_KEYS};
use glide_core::input;
use glide_core::mania::osu::{parse_any_osu_file, ManiaObject};
use glide_core::mania::plan::{filled_counts, normalize_counts, NormalizeInput, NormalizeOutput};
use glide_core::mania::pp::{
    accuracy as calc_accuracy, compute_pp, grade as calc_grade, Counts, ManiaWindows,
    PredictInput, PredictOutput,
};
use glide_core::mania::tosu::{clock_rate_from_mods, Snapshot};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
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
                // Clock rewound (loading carry-over -> real gameplay clock, or
                // a retry). This is the reliable signal.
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

/// Target prediction for the hovered map (Perfect run by default, or the
/// entered target counts).
#[derive(Clone, Debug)]
pub struct TargetView {
    /// Percent rounded to 2 decimals (as shown in-game).
    pub acc_percent: f64,
    pub pp: f64,
    pub grade: String,
    /// Normalised counts (unfilled judgement slots filled as Perfect).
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
    pub perfect: String,
    pub great: String,
    pub good: String,
    pub ok: String,
    pub meh: String,
    pub miss: String,
}

impl CountInputs {
    pub fn clear(&mut self) {
        self.perfect.clear();
        self.great.clear();
        self.good.clear();
        self.ok.clear();
        self.meh.clear();
        self.miss.clear();
    }

    fn all(&self) -> [&String; 6] {
        [
            &self.perfect,
            &self.great,
            &self.good,
            &self.ok,
            &self.meh,
            &self.miss,
        ]
    }

    pub fn any_text(&self) -> bool {
        self.all().iter().any(|s| !s.trim().is_empty())
    }

    pub fn has_nonzero(&self) -> bool {
        self.all()
            .iter()
            .any(|s| parse_count_field(s).map(|v| v != 0).unwrap_or(false))
    }
}

pub struct LoadedBg {
    pub tex: egui::TextureHandle,
}

/// Everything derived from the latest snapshot + the count inputs. Recomputed
/// every tick; cheap enough (one PP calculation) and keeps the UI stateless.
#[derive(Default)]
pub struct Derived {
    pub requested: Option<Counts>,
    pub input_error: Option<String>,
    pub target_mode: bool,
    pub normalize: Option<NormalizeOutput>,
    /// Friendly validation message when the requested counts can't be played.
    pub error_text: Option<String>,
    pub prediction: Option<PredictOutput>,
    /// Predicted output for a Perfect run (all slots Perfect) of the same map.
    pub perfect_prediction: Option<PredictOutput>,
    pub target: Option<TargetView>,
    pub live: Option<LiveView>,
    pub rate: f64,
    pub mods: Vec<String>,
    /// Mania hit windows of the loaded map after mods (one-sided, real-time ms).
    pub windows: Option<ManiaWindows>,
    pub stars: f64,
    pub keys: usize,
    pub od: f64,
    pub notes: i64,
    pub holds: i64,
    /// Judgement slots: notes + 2 * holds.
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
            "Counts add up to {} but the map only has {} judgement slots (notes + 2 per hold).",
            norm.requested, norm.total
        ),
        "negative count" => "Counts can't be negative.".to_owned(),
        "no judgement slots" => "This map has no objects to hit.".to_owned(),
        other => other.to_owned(),
    }
}

/// True when osu! is currently in the osu!mania ruleset.
///
/// This uses Tosu's active ruleset (`settings.mode`), not the .osu file's own
/// mode: osu!lazer converts standard maps to mania on the fly, and those maps
/// are playable in the mania view too.
///
pub fn ruleset_is_mania(snap: &Snapshot) -> bool {
    let r = snap.ruleset.trim();
    if r.is_empty() {
        return snap.beatmap.as_ref().map(|b| b.is_mania()).unwrap_or(false);
    }
    r.eq_ignore_ascii_case("mania")
}

/// Friendly name for a Tosu ruleset string.
pub fn ruleset_label(ruleset: &str) -> &'static str {
    match ruleset.trim().to_ascii_lowercase().as_str() {
        "taiko" => "osu!taiko",
        "fruits" | "catch" => "osu!catch",
        "mania" => "osu!mania",
        "osu" | "" => "osu!standard",
        _ => "another ruleset",
    }
}

fn map_key_of(snap: &Snapshot) -> Option<String> {
    let bm = snap.beatmap.as_ref()?;
    let checksum = bm.checksum.trim();
    let active_mania = ruleset_is_mania(snap);
    let keys = if active_mania { bm.mania_keys() } else { 0 };
    let ruleset = snap.ruleset.trim().to_ascii_lowercase();
    if !checksum.is_empty() {
        Some(format!("md5:{checksum}|m:{}|r:{ruleset}|k:{keys}", bm.mode))
    } else {
        snap.beatmap_path.as_ref().map(|p| {
            format!("path:{}|m:{}|r:{ruleset}|k:{keys}", p.display(), bm.mode)
        })
    }
}

fn has_silver_mod(mods: &[String]) -> bool {
    mods.iter().any(|m| m == "HD" || m == "FL" || m == "FI")
}

fn live_counts(perfect: i64, great: i64, good: i64, ok: i64, meh: i64, miss: i64) -> Counts {
    Counts {
        perfect,
        great,
        good,
        ok,
        meh,
        miss,
    }
}

/// Build the live/results HUD view from a Tosu snapshot.
pub fn build_live_view(snap: &Snapshot) -> Option<LiveView> {
    match snap.state.as_str() {
        "play" => {
            let p = &snap.play;
            let counts = live_counts(
                p.hits.perfect,
                p.hits.great,
                p.hits.good,
                p.hits.ok,
                p.hits.meh,
                p.hits.miss,
            );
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
                grade = calc_grade(&counts, acc_frac, has_silver_mod(&p.mods));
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
            let counts = live_counts(
                r.hits.perfect,
                r.hits.great,
                r.hits.good,
                r.hits.ok,
                r.hits.meh,
                r.hits.miss,
            );
            let (accuracy, acc_frac) = if r.accuracy.is_finite() && r.accuracy > 0.0 && r.accuracy <= 100.0 {
                (r.accuracy, r.accuracy / 100.0)
            } else {
                let f = calc_accuracy(&counts);
                (f * 100.0, f)
            };
            let mut grade = r.rank.trim().to_uppercase();
            if grade.is_empty() {
                grade = calc_grade(&counts, acc_frac, has_silver_mod(&r.mods));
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
    let thumb = img.thumbnail(960, 540).to_rgba8();
    let (w, h) = thumb.dimensions();
    let color =
        egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], thumb.as_raw());
    let tex = ctx.load_texture("glide-map-bg", color, egui::TextureOptions::LINEAR);
    Some(LoadedBg { tex })
}

// ─────────────────────────── Key override file ──────────────────────────────

fn keys_file_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("APPDATA") {
        return PathBuf::from(dir).join("glide").join("keys.txt");
    }
    std::env::temp_dir().join("glide_keys.txt")
}

/// Optional `%APPDATA%/glide/keys.txt`: first non-empty, non-comment
/// line is a list of up to 10 key names in column order (e.g. "d f j k").
fn load_keys_override() -> Option<Vec<u16>> {
    let path = keys_file_path();
    let text = std::fs::read_to_string(&path).ok()?;
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') || l.starts_with("//") {
            continue;
        }
        match glide_core::mania::bot::parse_key_names(l) {
            Ok(keys) => {
                glide_core::debug::log(format!(
                    "keys.txt: {} keys from {} ({:?})",
                    keys.len(),
                    path.display(),
                    keys
                ));
                return Some(keys);
            }
            Err(e) => {
                glide_core::debug::log(format!(
                    "keys.txt: ignoring {} ({e})",
                    path.display()
                ));
                return None;
            }
        }
    }
    None
}

// ─────────────────────────── Application ─────────────────────────────────────

pub struct GlideApp {
    feed: Feed,
    ws_stop: Arc<AtomicBool>,
    ws_thread: Option<std::thread::JoinHandle<()>>,
    last_seq: u64,

    pub(crate) snap: Option<Snapshot>,
    pub(crate) tosu_connected: bool,

    /// Current map identity (checksum + mode + key count).
    pub(crate) map_key: Option<String>,
    /// Mania objects as parsed from the .osu file (no mods applied).
    objects_raw: Option<Arc<Vec<ManiaObject>>>,
    /// Mania objects with the current Mirror mod applied (None when the bot
    /// can't play this map, e.g. Random mod or non-mania beatmap).
    pub(crate) objects: Option<Arc<Vec<ManiaObject>>>,
    /// Key count the objects were parsed with.
    loaded_keys: usize,
    mirror_applied: bool,
    random_blocked: bool,
    pub(crate) map_error: Option<String>,
    pub(crate) bg: Option<LoadedBg>,

    pub(crate) inputs: CountInputs,
    /// Transient info note (e.g. "Target reset — the map changed.").
    pub(crate) note: Option<(String, Instant)>,

    pub(crate) overlay_visible: bool,
    /// Selected game-mode row in the sidebar (mania is row 3).
    pub(crate) ui_mode: usize,
    /// Set when a sidebar tab that belongs to another view is clicked
    /// (osu! = 0, taiko = 1, catch = 2); the root app switches views.
    pub switch_to: Option<usize>,
    pub(crate) controller: BotController,
    pub(crate) derived: Derived,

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

        let mut timing = BotTiming::default();
        if let Some(keys) = load_keys_override() {
            timing.keys_overridden = true;
            for (i, sc) in keys.iter().take(MAX_KEYS).enumerate() {
                timing.key_scan_codes[i] = *sc;
            }
        }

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
            objects_raw: None,
            objects: None,
            loaded_keys: 0,
            mirror_applied: false,
            random_blocked: false,
            map_error: None,
            bg: None,
            inputs: CountInputs::default(),
            note: None,
            overlay_visible: true,
            ui_mode: 3,
            switch_to: None,
            controller: BotController::new(timing),
            derived: Derived {
                rate: 1.0,
                ..Default::default()
            },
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
        if state == "play" && !snap.paused {
            match live_dbg {
                Some(live) => {
                    let age_ms =
                        now.saturating_duration_since(snap.received_at).as_secs_f64() * 1000.0;
                    glide_core::mania::bot::live_clock().set_at(live, age_ms);
                }
                None => glide_core::mania::bot::live_clock().clear(),
            }
        } else {
            glide_core::mania::bot::live_clock().clear();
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
                "pump_tosu: state -> {state} live={live_dbg:?} age_ms={:.1} objects={} armed={} running={} auto_started={} clock_gameplay={} clock_running={}",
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
                "play tick: live={:?} age_ms={:.1} running={} hits={}/{}/{}/{}/{}/{} combo={}",
                live_dbg,
                now.saturating_duration_since(snap.received_at).as_secs_f64() * 1000.0,
                self.controller.is_running(),
                snap.play.hits.perfect,
                snap.play.hits.great,
                snap.play.hits.good,
                snap.play.hits.ok,
                snap.play.hits.meh,
                snap.play.hits.miss,
                snap.play.combo_current,
            ));
        }
        if state != "play" {
            if self.controller.is_running() {
                // The map ended or the player left the play screen. Any still
                // running worker (holding a key) is stopped.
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
        // when Glide is clicked). A running bot would keep moving against a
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
        self.objects_raw = None;
        self.objects = None;
        self.loaded_keys = 0;
        self.mirror_applied = false;
        self.random_blocked = false;
        self.map_error = None;
        self.bg = None;

        if let Some(bm) = snap.beatmap.as_ref() {
            if ruleset_is_mania(snap) {
                let keys = bm.mania_keys();
                self.loaded_keys = keys;
                match &snap.beatmap_path {
                    Some(path) => match parse_any_osu_file(path, Some(keys)) {
                        Ok(map) if !map.objects.is_empty() => {
                            glide_core::debug::log(format!(
                                "mania map loaded: file mode={} keys={} objects={} notes={} holds={}",
                                map.mode,
                                map.keys,
                                map.objects.len(),
                                map.notes,
                                map.holds
                            ));
                            self.objects_raw = Some(Arc::new(map.objects));
                        }
                        Ok(_) => {
                            self.map_error = Some("the .osu file has no hit objects".to_owned());
                        }
                        Err(e) => {
                            self.map_error = Some(format!("could not read the .osu file ({e})"));
                        }
                    },
                    None => {
                        self.map_error = Some("Tosu has not reported the .osu path".to_owned());
                    }
                }
            } else {
                self.map_error = Some(format!(
                    "osu! is in {} mode — switch to osu!mania in osu!",
                    ruleset_label(&snap.ruleset)
                ));
            }
            if let Some(bg_path) = &snap.background_path {
                self.bg = load_background(ctx, bg_path);
            }
        }
        let mods = &snap.play.mods;
        let mirror = mods.iter().any(|m| m.eq_ignore_ascii_case("MR"));
        let random = mods.iter().any(|m| m.eq_ignore_ascii_case("RD"));
        self.rebuild_objects(mirror, random);

        // Custom target counts belong to the previous map: always clear.
        self.inputs.clear();
        if had_target && new_key.is_some() {
            self.note = Some(("Target reset — the map changed.".to_owned(), now));
        }
    }

    /// Build `objects` from the raw mania objects with the given mods applied.
    fn rebuild_objects(&mut self, mirror: bool, random: bool) {
        self.mirror_applied = mirror;
        self.random_blocked = random;
        if random {
            // Random shuffles the columns every play; the bot cannot know the
            // mapping, so it must not start (prediction still works).
            self.objects = None;
            if self.objects_raw.is_some() {
                self.map_error = Some(
                    "the Random mod shuffles the columns every play — turn it off to use the bot"
                        .to_owned(),
                );
            }
            return;
        }
        let keys = self.loaded_keys.max(1);
        self.objects = self.objects_raw.as_ref().map(|raw| {
            let mut v = (**raw).clone();
            if mirror && keys >= 2 {
                for o in &mut v {
                    o.column = keys - 1 - o.column.min(keys - 1);
                }
            }
            Arc::new(v)
        });
        if self.objects.is_some() {
            self.map_error = None;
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
        let Some(requested) = self.derived.requested else {
            let msg = self
                .derived
                .error_text
                .clone()
                .unwrap_or_else(|| "invalid target counts".to_owned());
            self.controller.disarm();
            self.controller.set_status(format!("Not started — {msg}"), true);
            return;
        };
        let (Some(_), Some(windows)) = (self.derived.target.as_ref(), self.derived.windows) else {
            let msg = self
                .derived
                .error_text
                .clone()
                .unwrap_or_else(|| "the map is not ready".to_owned());
            self.controller.disarm();
            self.controller.set_status(format!("Not started — {msg}"), true);
            return;
        };
        let rate = self.derived.rate;
        let keys = self.derived.keys;
        let target_mode = self.derived.target_mode;
        let sync = sync_wall_at(live, first, rate, snap.received_at, now, &self.controller.timing);
        glide_core::debug::log(format!(
            "start_from_snapshot: live={live:.1} first={first:.1} rate={rate} age_ms={:.1} mods={:?} target_mode={target_mode} requested={:?} keys={keys} objects={} windows={windows:?}",
            now.saturating_duration_since(snap.received_at).as_secs_f64() * 1000.0,
            self.derived.mods,
            self.derived.requested,
            objects.len(),
        ));
        if let Err(e) = self.controller.start(
            &objects,
            keys,
            requested,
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
        let mut d = Derived {
            rate: 1.0,
            ..Default::default()
        };
        if let Some(s) = self.snap.as_ref() {
            d.rate = clock_rate_from_mods(&s.play.mods, s.play.rate);
            d.mods = s.play.mods.clone();
            d.live = build_live_view(s);
            if let Some(bm) = s.beatmap.as_ref() {
                if ruleset_is_mania(s) {
                    d.stars = bm.stars.total;
                    d.od = bm.od_converted;
                    d.keys = bm.mania_keys();
                    // Converted maps have no per-note counts in Tosu's beatmap
                    // data, so take notes/holds from the parsed objects. They
                    // match the game's converted map (verified against Tosu's
                    // lazer calculator).
                    if let Some(raw) = &self.objects_raw {
                        let holds = raw.iter().filter(|o| o.is_hold).count() as i64;
                        d.holds = holds;
                        d.notes = raw.len() as i64 - holds;
                    } else {
                        d.notes = bm.circles.max(0);
                        d.holds = bm.holds.max(0);
                    }
                    d.slots = d.notes + 2 * d.holds;
                    // Mania max combo in judgement slots: notes + 2 per hold.
                    d.max_combo = d.slots;
                    let classic = d.mods.iter().any(|m| m.eq_ignore_ascii_case("CL"));
                    let sv2 = d
                        .mods
                        .iter()
                        .any(|m| m.eq_ignore_ascii_case("SV2") || m.eq_ignore_ascii_case("V2"));
                    d.windows = Some(bm.hit_windows(d.rate, classic, sv2));
                }
            }
        }
        if let Some(lv) = d.live.as_mut() {
            if d.slots > 0 {
                lv.max_combo = lv.max_combo.max(d.slots);
            }
        }

        let parsed = (|| -> Result<Counts, String> {
            Ok(Counts {
                perfect: parse_count_field(&self.inputs.perfect)?,
                great: parse_count_field(&self.inputs.great)?,
                good: parse_count_field(&self.inputs.good)?,
                ok: parse_count_field(&self.inputs.ok)?,
                meh: parse_count_field(&self.inputs.meh)?,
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
                if let Some(snap) = self.snap.as_ref() {
                    if snap.beatmap.is_none() {
                        // No map yet: nothing to validate.
                    } else if !ruleset_is_mania(snap) {
                        d.error_text = Some(format!(
                            "osu! is in {} mode — switch to osu!mania in osu!.",
                            ruleset_label(&snap.ruleset)
                        ));
                    } else {
                        let norm = normalize_counts(&NormalizeInput {
                            counts: requested,
                            slots: d.slots,
                        });
                        if norm.valid {
                            let counts = filled_counts(&norm);
                            let pred = compute_pp(&PredictInput {
                                counts,
                                stars: d.stars,
                                mods: d.mods.clone(),
                            });
                            let perfect = compute_pp(&PredictInput {
                                counts: Counts {
                                    perfect: d.slots,
                                    ..Default::default()
                                },
                                stars: d.stars,
                                mods: d.mods.clone(),
                            });
                            d.target = Some(TargetView {
                                acc_percent: pred.accuracy_percent,
                                pp: pred.pp,
                                grade: pred.grade.clone(),
                                counts,
                                perfect: !d.target_mode,
                            });
                            d.prediction = Some(pred);
                            d.perfect_prediction = Some(perfect);
                            d.normalize = Some(norm);
                        } else {
                            d.error_text = Some(match &self.map_error {
                                Some(err) if d.slots <= 0 => err.clone(),
                                _ => friendly_norm_error(
                                    norm.error.as_deref().unwrap_or("Invalid counts."),
                                    &norm,
                                ),
                            });
                            d.normalize = Some(norm);
                        }
                    }
                }
            }
        }
        self.derived = d;
        // Mods can change without a map change (e.g. turning Mirror or Random
        // on in song select); keep the hit objects in line with them.
        let mirror = self.derived.mods.iter().any(|m| m.eq_ignore_ascii_case("MR"));
        let random = self.derived.mods.iter().any(|m| m.eq_ignore_ascii_case("RD"));
        if mirror != self.mirror_applied || random != self.random_blocked {
            self.rebuild_objects(mirror, random);
        }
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
                .set_status("No map loaded yet — hover a mania map in osu!.", true);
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
        let Some(requested) = self.derived.requested else {
            let msg = self
                .derived
                .error_text
                .clone()
                .unwrap_or_else(|| "fix the target counts first".to_owned());
            self.controller.set_status(msg, true);
            return;
        };
        let (Some(_), Some(windows)) = (self.derived.target.as_ref(), self.derived.windows) else {
            let msg = self
                .derived
                .error_text
                .clone()
                .unwrap_or_else(|| "target counts are not valid for this map".to_owned());
            self.controller.disarm();
            self.controller.set_status(format!("Can't start — {msg}"), true);
            return;
        };
        let target_mode = self.derived.target_mode;
        let rate = self.derived.rate;
        let keys = self.derived.keys;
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
                        "on_q mid-play: live={live:.1} first={first:.1} rate={rate} age_ms={:.1} paused={} focused={} mods={:?} target_mode={target_mode} requested={:?} keys={keys} objects={}",
                        snap.paused,
                        snap.focused,
                        now.saturating_duration_since(snap.received_at).as_secs_f64() * 1000.0,
                        self.derived.mods,
                        self.derived.requested,
                        objects.len(),
                    ));
                    if let Err(e) = self.controller.start(
                        &objects,
                        keys,
                        requested,
                        target_mode,
                        sync,
                        rate,
                        windows,
                    ) {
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
