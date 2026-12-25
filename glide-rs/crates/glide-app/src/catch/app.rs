//! Application state + control loop for the osu!catch view of Glide.
//!
//! `logic()` runs before every repaint (even when the window is hidden) and
//! handles everything non-visual: draining the Tosu feed, reacting to map
//! changes, asking Tosu's lazer PP calculator for the converted catch stats,
//! polling Q / W / F8, arming and starting the bot. `ui()` only renders the
//! main window and the overlay viewport.

use crate::catch::controller::BotController;
use crate::catch::feed::Feed;
use crate::catch::overlay::{self, OverlayModel};
use crate::catch::theme;
use eframe::egui;
use glide_core::catch::bot::{sync_wall_at, BotTiming};
use glide_core::catch::osu::{parse_osu_file, CatchObject};
use glide_core::catch::plan::{filled_counts, normalize_counts, NormalizeInput, NormalizeOutput};
use glide_core::catch::pp::{
    accuracy as calc_accuracy, accuracy_percent, grade as calc_grade, oracle_counts, Counts,
    ObjectTotals,
};
use glide_core::catch::tosu::{clock_rate_from_mods, Snapshot};
use glide_core::input;
use glide_core::tosu_api::{mods_bits as calc_mods_bits, CalcCounts, CalcDifficulty, CalcResult};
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

/// Target prediction for the hovered map (perfect run by default, or the
/// entered target counts).
#[derive(Clone, Debug)]
pub struct TargetView {
    /// Percent rounded to 2 decimals (as shown in-game).
    pub acc_percent: f64,
    pub pp: f64,
    pub grade: String,
    /// Filled final counts.
    pub counts: Counts,
    /// True when no custom counts were entered (all objects caught).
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
    pub meh: String,
    pub miss: String,
}

impl CountInputs {
    pub fn clear(&mut self) {
        self.great.clear();
        self.ok.clear();
        self.meh.clear();
        self.miss.clear();
    }

    fn all(&self) -> [&String; 4] {
        [&self.great, &self.ok, &self.meh, &self.miss]
    }

    /// True when at least one field has text (a custom target run).
    pub fn any_text(&self) -> bool {
        self.all().iter().any(|s| !s.trim().is_empty())
    }

    pub fn has_nonzero(&self) -> bool {
        self.all()
            .iter()
            .any(|s| parse_count_field(s).map(|v| v != 0).unwrap_or(false))
    }

    /// Which fields were typed (great, ok, meh, miss).
    pub fn specified(&self) -> [bool; 4] {
        let mut out = [false; 4];
        for (i, s) in self.all().iter().enumerate() {
            out[i] = !s.trim().is_empty();
        }
        out
    }
}

pub struct LoadedBg {
    pub tex: egui::TextureHandle,
}

/// Everything derived from the latest snapshot + the count inputs. Recomputed
/// every tick; PP and converted difficulty come from Tosu's lazer calculator.
#[derive(Default)]
pub struct Derived {
    pub requested: Option<Counts>,
    pub input_error: Option<String>,
    pub target_mode: bool,
    pub normalize: Option<NormalizeOutput>,
    /// Friendly validation message when the requested counts can't be played.
    pub error_text: Option<String>,
    pub target: Option<TargetView>,
    /// Predicted PP of a perfect (all objects caught) run of the same map.
    pub perfect_pp: Option<f64>,
    pub live: Option<LiveView>,
    pub rate: f64,
    pub mods: Vec<String>,
    /// Catch star rating of the converted map (Tosu calculator).
    pub stars: f64,
    pub od: f64,
    /// Circle size of the map with the play's mods applied (Tosu).
    pub cs: f64,
    /// Judgeable object counts of the converted map.
    pub totals: ObjectTotals,
    pub totals_known: bool,
    pub max_combo: i64,
    /// True while waiting for the Tosu calculator's reply.
    pub waiting_oracle: bool,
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
        "great exceeds fruits" => format!(
            "Great can't exceed the map's {} fruits.",
            norm.fruits
        ),
        "ok exceeds droplets" => format!(
            "Ok can't exceed the map's {} droplets.",
            norm.droplets
        ),
        "meh exceeds tiny droplets" => format!(
            "Meh can't exceed the map's {} tiny droplets.",
            norm.tiny
        ),
        "miss exceeds fruits and droplets" => format!(
            "Miss can't exceed the map's {} fruits + droplets.",
            norm.fruits + norm.droplets
        ),
        "great and miss exceed fruits" => format!(
            "Great + Miss can't exceed the map's {} fruits.",
            norm.fruits
        ),
        "ok and miss exceed droplets" => format!(
            "Ok + Miss can't exceed the map's {} droplets.",
            norm.droplets
        ),
        "negative count" => "Counts can't be negative.".to_owned(),
        "no objects" => "This map has no objects to catch.".to_owned(),
        other => other.to_owned(),
    }
}

/// Human name of a Tosu ruleset short name.
fn ruleset_label(ruleset: &str) -> &'static str {
    match ruleset.to_ascii_lowercase().as_str() {
        "osu" => "osu! (standard)",
        "taiko" => "osu!taiko",
        "fruits" | "catch" => "osu!catch",
        "mania" => "osu!mania",
        _ => "another ruleset",
    }
}

fn map_key_of(snap: &Snapshot) -> Option<String> {
    let bm = snap.beatmap.as_ref()?;
    let checksum = bm.checksum.trim();
    let ruleset = snap.ruleset.trim();
    if !checksum.is_empty() {
        Some(format!("md5:{checksum}|r:{ruleset}"))
    } else {
        snap.beatmap_path
            .as_ref()
            .map(|p| format!("path:{}|r:{ruleset}", p.display()))
    }
}

fn has_silver_mod(mods: &[String]) -> bool {
    mods.iter()
        .any(|m| m == "HD" || m == "FL" || m == "FI")
}

/// Build the live/results HUD view from a Tosu snapshot. `tiny_total` is the
/// map's tiny-droplet count when known (used for the accuracy fallback).
pub fn build_live_view(snap: &Snapshot, tiny_total: Option<i64>) -> Option<LiveView> {
    match snap.state.as_str() {
        "play" => {
            let p = &snap.play;
            let counts = p.hits.counts();
            let total_hits = counts.total();
            let acc_percent = if total_hits <= 0 {
                // Nothing judged yet: show 100 % until the first object.
                if p.accuracy.is_finite() && p.accuracy > 0.0 && p.accuracy <= 100.0 {
                    p.accuracy
                } else {
                    100.0
                }
            } else if p.accuracy.is_finite() && p.accuracy > 0.0 && p.accuracy <= 100.0 {
                p.accuracy
            } else if let Some(t) = tiny_total {
                accuracy_percent(calc_accuracy(&counts, t))
            } else {
                0.0
            };
            let acc_frac = (acc_percent / 100.0).clamp(0.0, 1.0);
            let mut grade = p.rank_current.trim().to_uppercase();
            if grade.is_empty() && total_hits > 0 {
                grade = calc_grade(acc_frac, has_silver_mod(&p.mods));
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
                accuracy: acc_percent,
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
            let counts = r.hits.counts();
            let acc_percent = if r.accuracy.is_finite() && r.accuracy > 0.0 && r.accuracy <= 100.0
            {
                r.accuracy
            } else if let Some(t) = tiny_total {
                accuracy_percent(calc_accuracy(&counts, t))
            } else {
                0.0
            };
            let acc_frac = (acc_percent / 100.0).clamp(0.0, 1.0);
            let mut grade = r.rank.trim().to_uppercase();
            if grade.is_empty() {
                grade = calc_grade(acc_frac, has_silver_mod(&r.mods));
            }
            let map_combo = snap.beatmap.as_ref().map(|b| b.max_combo).unwrap_or(0);
            Some(LiveView {
                label: "RESULT",
                accuracy: acc_percent,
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
    let tex = ctx.load_texture("glide-catch-bg", color, egui::TextureOptions::LINEAR);
    Some(LoadedBg { tex })
}

// ─────────────────────────── Tosu PP calculator worker ───────────────────────

/// Cache key for one calculator call: beatmap path, mod bits and the oracle
/// count slots `[great, ok, meh, katu, miss]`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct OracleKey {
    path: String,
    mods: u32,
    counts: [i64; 5],
}

struct OracleRequest {
    key: OracleKey,
    counts: CalcCounts,
}

struct OracleReply {
    key: OracleKey,
    result: Result<CalcResult, String>,
}

enum Lookup<T> {
    Ready(T),
    Pending,
    Failed(String),
}

struct OracleState {
    tx: Sender<OracleRequest>,
    rx: Receiver<OracleReply>,
    /// Keys sent to the calculator worker whose reply has not arrived yet.
    pending: Vec<OracleKey>,
    /// Converted difficulty (stars + object counts) of the last successful
    /// reply, tagged with its path + mods.
    difficulty: Option<(String, u32, CalcDifficulty)>,
    pp_cache: Vec<(OracleKey, f64)>,
    failed: Option<(OracleKey, String)>,
}

impl OracleState {
    fn spawn() -> Self {
        let (req_tx, req_rx) = std::sync::mpsc::channel::<OracleRequest>();
        let (res_tx, res_rx) = std::sync::mpsc::channel::<OracleReply>();
        let _ = std::thread::Builder::new()
            .name("glide-catch-oracle".to_owned())
            .spawn(move || {
                while let Ok(req) = req_rx.recv() {
                    let result =
                        glide_core::tosu_api::calculate_pp(&req.key.path, 2, req.key.mods, &req.counts);
                    if res_tx.send(OracleReply { key: req.key, result }).is_err() {
                        break;
                    }
                }
            });
        Self {
            tx: req_tx,
            rx: res_rx,
            pending: Vec::new(),
            difficulty: None,
            pp_cache: Vec::new(),
            failed: None,
        }
    }

    fn request(&mut self, key: OracleKey, counts: CalcCounts) {
        if self.pending.iter().any(|k| k == &key) {
            return;
        }
        if let Some((fk, _)) = &self.failed {
            if fk == &key {
                return;
            }
            self.failed = None;
        }
        self.pending.push(key.clone());
        if self
            .tx
            .send(OracleRequest { key: key.clone(), counts })
            .is_err()
        {
            self.pending.retain(|k| k != &key);
            self.failed = Some((key, "the calculator worker stopped".to_owned()));
        }
    }

    /// Drain finished replies and fold them into the caches.
    fn poll(&mut self) {
        while let Ok(reply) = self.rx.try_recv() {
            self.pending.retain(|k| k != &reply.key);
            match reply.result {
                Ok(res) => {
                    self.difficulty = Some((
                        reply.key.path.clone(),
                        reply.key.mods,
                        res.difficulty.clone(),
                    ));
                    if let Some(slot) = self.pp_cache.iter_mut().find(|(k, _)| k == &reply.key) {
                        slot.1 = res.pp;
                    } else {
                        self.pp_cache.push((reply.key.clone(), res.pp));
                        if self.pp_cache.len() > 96 {
                            self.pp_cache.remove(0);
                        }
                    }
                    if let Some((fk, _)) = &self.failed {
                        if fk == &reply.key {
                            self.failed = None;
                        }
                    }
                }
                Err(e) => {
                    if !self
                        .failed
                        .as_ref()
                        .map(|(fk, _)| fk == &reply.key)
                        .unwrap_or(false)
                    {
                        self.failed = Some((reply.key.clone(), e));
                    }
                }
            }
        }
    }

    fn cached_difficulty(&self, path: &str, mods: u32) -> Option<CalcDifficulty> {
        match &self.difficulty {
            Some((p, m, d)) if p == path && *m == mods => Some(d.clone()),
            _ => None,
        }
    }

    fn difficulty(&mut self, path: &str, mods: u32) -> Lookup<CalcDifficulty> {
        if let Some(d) = self.cached_difficulty(path, mods) {
            return Lookup::Ready(d);
        }
        let key = OracleKey {
            path: path.to_owned(),
            mods,
            counts: [0; 5],
        };
        if let Some((fk, e)) = &self.failed {
            if fk == &key {
                return Lookup::Failed(e.clone());
            }
        }
        self.request(key, CalcCounts::default());
        Lookup::Pending
    }

    fn pp(&mut self, path: &str, mods: u32, counts: &CalcCounts) -> Lookup<f64> {
        let key = OracleKey {
            path: path.to_owned(),
            mods,
            counts: [counts.great, counts.ok, counts.meh, counts.good, counts.miss],
        };
        if let Some((_, pp)) = self.pp_cache.iter().find(|(k, _)| k == &key) {
            return Lookup::Ready(*pp);
        }
        if let Some((fk, e)) = &self.failed {
            if fk == &key {
                return Lookup::Failed(e.clone());
            }
        }
        self.request(key, *counts);
        Lookup::Pending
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

    /// Current map identity (checksum + active ruleset).
    pub(crate) map_key: Option<String>,
    /// Catch objects parsed from the .osu file (standard maps are converted).
    pub(crate) objects: Option<Arc<Vec<CatchObject>>>,
    pub(crate) map_error: Option<String>,
    pub(crate) bg: Option<LoadedBg>,

    pub(crate) inputs: CountInputs,
    /// Transient info note (e.g. "Target reset — the map changed.").
    pub(crate) note: Option<(String, Instant)>,

    pub(crate) overlay_visible: bool,
    /// Selected game-mode row in the sidebar (catch is row 2).
    pub(crate) ui_mode: usize,
    /// Set when a sidebar tab that belongs to another view is clicked
    /// (osu! = 0, taiko = 1, mania = 3); the root app switches views.
    pub switch_to: Option<usize>,
    pub(crate) controller: BotController,
    pub(crate) derived: Derived,
    oracle: OracleState,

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
        // Match the osu! playfield to the real screen size.
        let (sw, sh) = input::screen_size();
        if sw > 0.0 && sh > 0.0 {
            timing.screen_w = sw;
            timing.screen_h = sh;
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
            objects: None,
            map_error: None,
            bg: None,
            inputs: CountInputs::default(),
            note: None,
            overlay_visible: true,
            ui_mode: 2,
            switch_to: None,
            controller: BotController::new(timing),
            derived: Derived {
                rate: 1.0,
                ..Default::default()
            },
            oracle: OracleState::spawn(),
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
                    glide_core::catch::bot::live_clock().set_at(live, age_ms);
                }
                None => glide_core::catch::bot::live_clock().clear(),
            }
        } else {
            glide_core::catch::bot::live_clock().clear();
        }
        self.clock.observe(state, live_dbg, now);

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
                "pump_tosu: state -> {state} ruleset={} live={live_dbg:?} age_ms={:.1} objects={} armed={} running={} auto_started={}",
                snap.ruleset,
                now.saturating_duration_since(snap.received_at).as_secs_f64() * 1000.0,
                self.objects.as_ref().map(|o| o.len()).unwrap_or(0),
                self.controller.armed,
                self.controller.is_running(),
                self.controller.auto_started,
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
                "play tick: live={:?} age_ms={:.1} running={} hits={}/{}/{}/{} combo={}",
                live_dbg,
                now.saturating_duration_since(snap.received_at).as_secs_f64() * 1000.0,
                self.controller.is_running(),
                snap.play.hits.great,
                snap.play.hits.ok,
                snap.play.hits.meh,
                snap.play.hits.miss,
                snap.play.combo_current,
            ));
        }
        if state != "play" {
            if self.controller.is_running() {
                self.controller.stop_with_status("Run ended.", false);
            }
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
        // start) or while paused (starts when the map resumes).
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
                    if self.objects.is_none()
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
        self.map_error = None;
        self.bg = None;

        if snap.beatmap.is_some() {
            if !snap.is_catch_ruleset() {
                // lazer converts standard maps to catch: the file's own mode
                // does not matter, only the ruleset osu! is running.
                self.map_error = Some(format!(
                    "osu! is in {} mode — switch to osu!catch in osu!",
                    ruleset_label(&snap.ruleset)
                ));
            } else {
                match &snap.beatmap_path {
                    Some(path) => match parse_osu_file(path) {
                        Ok(map) if !map.objects.is_empty() => {
                            self.objects = Some(Arc::new(map.objects));
                        }
                        Ok(_) => {
                            self.map_error = Some("the .osu file has no objects to catch".to_owned());
                        }
                        Err(e) => {
                            self.map_error = Some(format!("could not read the .osu file ({e})"));
                        }
                    },
                    None => {
                        self.map_error = Some("Tosu has not reported the .osu path".to_owned());
                    }
                }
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
        let Some(target) = self.derived.target.clone() else {
            let msg = self
                .derived
                .error_text
                .clone()
                .unwrap_or_else(|| "the prediction is not ready yet".to_owned());
            self.controller.disarm();
            self.controller.set_status(format!("Not started — {msg}"), true);
            return;
        };
        let filled = target.counts;
        let target_mode = self.derived.target_mode;
        let rate = self.derived.rate;
        let sync = sync_wall_at(live, first, rate, snap.received_at, now, &self.controller.timing);
        glide_core::debug::log(format!(
            "start_from_snapshot: live={live:.1} first={first:.1} rate={rate} age_ms={:.1} mods={:?} target_mode={target_mode} counts={:?} objects={}",
            now.saturating_duration_since(snap.received_at).as_secs_f64() * 1000.0,
            self.derived.mods,
            filled,
            objects.len(),
        ));
        let cs = self.derived.cs;
        if let Err(e) = self
            .controller
            .start(&objects, filled, target_mode, sync, rate, cs)
        {
            self.controller.disarm();
            self.controller.set_status(format!("Not started — {e}."), true);
        }
    }

    fn refresh_derived(&mut self) {
        let snap = self.snap.clone();
        let mut d = Derived {
            rate: 1.0,
            ..Default::default()
        };
        let mut path: Option<String> = None;
        let mut mods_bits = 0u32;
        let mut ruleset_ok = false;
        let mut has_bm = false;
        if let Some(s) = snap.as_ref() {
            d.rate = clock_rate_from_mods(&s.play.mods, s.play.rate);
            d.mods = s.play.mods.clone();
            mods_bits = calc_mods_bits(&s.play.mods);
            ruleset_ok = s.is_catch_ruleset();
            path = s.beatmap_path.as_ref().map(|p| p.to_string_lossy().to_string());
            if let Some(bm) = s.beatmap.as_ref() {
                has_bm = true;
                d.od = bm.od_converted;
                d.cs = bm.cs_converted;
                d.stars = bm.stars.total;
                d.max_combo = bm.max_combo;
            }
        }

        let silver = d.mods.iter().any(|m| {
            m.eq_ignore_ascii_case("HD") || m.eq_ignore_ascii_case("FL") || m.eq_ignore_ascii_case("FI")
        });

        // ── parse the count inputs ──
        let parsed = (|| -> Result<(Counts, [bool; 4]), String> {
            Ok((
                Counts {
                    great: parse_count_field(&self.inputs.great)?,
                    ok: parse_count_field(&self.inputs.ok)?,
                    meh: parse_count_field(&self.inputs.meh)?,
                    miss: parse_count_field(&self.inputs.miss)?,
                },
                self.inputs.specified(),
            ))
        })();

        // ── converted difficulty from Tosu's calculator ──
        let mut difficulty: Option<CalcDifficulty> = None;
        if has_bm && ruleset_ok {
            if let Some(p) = path.as_deref() {
                match self.oracle.difficulty(p, mods_bits) {
                    Lookup::Ready(diff) => difficulty = Some(diff),
                    Lookup::Pending => d.waiting_oracle = true,
                    Lookup::Failed(e) => {
                        d.error_text = Some(format!("Tosu's PP calculator did not reply ({e})."));
                    }
                }
            }
        }
        if let Some(diff) = difficulty.as_ref() {
            d.stars = diff.stars;
            d.max_combo = diff.max_combo;
            d.totals = ObjectTotals {
                fruits: diff.n_fruits,
                droplets: diff.n_droplets,
                tiny: diff.n_tiny_droplets,
            };
            d.totals_known = d.totals.total() > 0;
        }

        // ── live / results view (accuracy fallback uses the tiny count) ──
        if let Some(s) = snap.as_ref() {
            let tiny_hint = if ruleset_ok && d.totals_known {
                Some(d.totals.tiny)
            } else {
                None
            };
            d.live = build_live_view(s, tiny_hint);
        }

        // ── prediction ──
        match parsed {
            Err(e) => {
                d.input_error = Some(e.clone());
                d.error_text = Some(e);
            }
            Ok((requested, specified)) => {
                d.requested = Some(requested);
                d.target_mode = self.inputs.any_text();
                if has_bm && !ruleset_ok {
                    let rs = snap.as_ref().map(|s| s.ruleset.as_str()).unwrap_or("");
                    d.error_text = Some(format!(
                        "osu! is in {} mode — switch to osu!catch in osu!.",
                        ruleset_label(rs)
                    ));
                } else if has_bm && ruleset_ok && d.error_text.is_none() && !d.totals_known {
                    // Waiting for the Tosu calculator (probe in flight).
                    d.waiting_oracle = true;
                } else if has_bm && ruleset_ok && d.totals_known {
                    if let Some(p) = path.as_deref() {
                        let norm = normalize_counts(&NormalizeInput {
                            counts: requested,
                            specified,
                            totals: d.totals,
                        });
                        if !norm.valid {
                            d.error_text = Some(friendly_norm_error(
                                norm.error.as_deref().unwrap_or("Invalid counts."),
                                &norm,
                            ));
                            d.normalize = Some(norm);
                        } else {
                            let filled = filled_counts(&norm);
                            let oc = oracle_counts(&filled, d.totals.tiny);
                            let perfect_counts = Counts {
                                great: d.totals.fruits,
                                ok: d.totals.droplets,
                                meh: d.totals.tiny,
                                miss: 0,
                            };
                            let perfect_oc = oracle_counts(&perfect_counts, d.totals.tiny);
                            let acc = calc_accuracy(&filled, d.totals.tiny);
                            let acc_pct = accuracy_percent(acc);
                            let gr = calc_grade(acc, silver);

                            // Perfect-run PP (maximum PP of the map).
                            match self.oracle.pp(p, mods_bits, &perfect_oc) {
                                Lookup::Ready(pp) => d.perfect_pp = Some(pp),
                                Lookup::Pending => d.waiting_oracle = true,
                                Lookup::Failed(e) => {
                                    d.error_text = Some(format!(
                                        "Tosu's PP calculator did not reply ({e})."
                                    ));
                                }
                            }

                            // Target PP.
                            let same_as_perfect = oc == perfect_oc;
                            let target_pp = if same_as_perfect {
                                d.perfect_pp.clone()
                            } else {
                                match self.oracle.pp(p, mods_bits, &oc) {
                                    Lookup::Ready(pp) => Some(pp),
                                    Lookup::Pending => {
                                        d.waiting_oracle = true;
                                        None
                                    }
                                    Lookup::Failed(e) => {
                                        d.error_text = Some(format!(
                                            "Tosu's PP calculator did not reply ({e})."
                                        ));
                                        None
                                    }
                                }
                            };

                            d.normalize = Some(norm);
                            if let Some(pp) = target_pp {
                                d.target = Some(TargetView {
                                    acc_percent: acc_pct,
                                    pp,
                                    grade: gr,
                                    counts: filled,
                                    perfect: !d.target_mode,
                                });
                            } else if !d.target_mode && d.perfect_pp.is_some() {
                                // Target mode off but target lookup pending;
                                // fall through to the waiting hint.
                                d.waiting_oracle = true;
                            }
                        }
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
                .set_status("No map loaded yet — hover a catch map in osu!.", true);
            return;
        }
        if !snap.is_catch_ruleset() {
            self.controller.set_status(
                format!(
                    "Can't start — osu! is in {} mode. Switch to osu!catch in osu!.",
                    ruleset_label(&snap.ruleset)
                ),
                true,
            );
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
        let Some(target) = self.derived.target.clone() else {
            let msg = self
                .derived
                .error_text
                .clone()
                .unwrap_or_else(|| "the prediction is still loading — try again in a moment".to_owned());
            self.controller.disarm();
            self.controller.set_status(format!("Can't start — {msg}"), true);
            return;
        };
        let filled = target.counts;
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
                        "on_q mid-play: live={live:.1} first={first:.1} rate={rate} age_ms={:.1} paused={} focused={} mods={:?} target_mode={target_mode} counts={:?} objects={}",
                        snap.paused,
                        snap.focused,
                        now.saturating_duration_since(snap.received_at).as_secs_f64() * 1000.0,
                        self.derived.mods,
                        filled,
                        objects.len(),
                    ));
                    let cs = self.derived.cs;
                    if let Err(e) = self
                        .controller
                        .start(&objects, filled, target_mode, sync, rate, cs)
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
                Some(if self.derived.waiting_oracle {
                    "Calculating prediction…".to_owned()
                } else {
                    self.derived
                        .error_text
                        .clone()
                        .unwrap_or_else(|| "Set valid counts in Glide.".to_owned())
                })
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
        self.oracle.poll();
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
