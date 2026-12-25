//! Application state + control loop for the Glide desktop app.
//!
//! `logic()` runs before every repaint (even when the window is hidden) and
//! handles everything non-visual: draining the Tosu feed, reacting to map
//! changes, polling Q / W / F8, arming and starting the bot. `ui()` only
//! renders the main window and the overlay viewport.

use crate::controller::BotController;
use crate::feed::Feed;
use crate::overlay::{self, OverlayModel};
use crate::theme;
use eframe::egui;
use glide_core::bot::{sync_wall_at, BotTiming};
use glide_core::input;
use glide_core::osu::{apply_playfield_mods, parse_osu_file, HitObject, PlayfieldMods};
use glide_core::plan::{normalize_counts, NormalizeInput, NormalizeOutput, ObjectCounts};
use glide_core::pp::{
    accuracy as calc_accuracy, compute_pp, grade as calc_grade, Counts, Difficulty, HitWindow,
    PredictInput, PredictOutput,
};
use glide_core::tosu::{clock_rate_from_mods, Snapshot};
use std::path::Path;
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
/// preview position (tens of seconds, sometimes minutes). Only after loading
/// finishes does the clock rewind to roughly 0 and start the real play. A bot
/// that trusts the stale value computes a first-note time far in the past and
/// rushes through the whole map. This state machine detects that rewind (or a
/// clock sitting at the start of the map) and refuses to auto-start before it.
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

/// Target prediction for the hovered map (or the perfect run when the user
/// has not entered any custom counts).
#[derive(Clone, Debug)]
pub struct TargetView {
    /// Percent rounded to 2 decimals (as shown in-game).
    pub acc_percent: f64,
    pub pp: f64,
    pub grade: String,
    /// Normalised counts (unfilled objects included as Greats).
    pub counts: Counts,
    /// True when no custom counts were entered (all Greats).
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

    pub fn any_text(&self) -> bool {
        [&self.great, &self.ok, &self.meh, &self.miss]
            .iter()
            .any(|s| !s.trim().is_empty())
    }

    pub fn has_nonzero(&self) -> bool {
        [&self.great, &self.ok, &self.meh, &self.miss]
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
    /// Predicted output for a perfect (all Great) play of the same map/mods.
    pub perfect_prediction: Option<PredictOutput>,
    pub target: Option<TargetView>,
    pub live: Option<LiveView>,
    pub rate: f64,
    /// Approach rate of the loaded map after mods (0.0 when unknown).
    pub ar: f64,
    /// Circle size of the loaded map after mods.
    pub cs: f64,
    pub mods: Vec<String>,
    pub hit_window: Option<HitWindow>,
    pub difficulty: Option<Difficulty>,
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
        "counts exceed object count" => format!(
            "Counts add up to {} but the map only has {} objects.",
            norm.requested, norm.total
        ),
        "ok+meh exceed non-spinner objects" => format!(
            "Ok + Meh can't exceed the map's {} non-spinner objects.",
            norm.eligible
        ),
        "negative count" => "Counts can't be negative.".to_owned(),
        "no objects" => "This map has no objects to hit.".to_owned(),
        other => other.to_owned(),
    }
}

fn map_key_of(snap: &Snapshot) -> Option<String> {
    let bm = snap.beatmap.as_ref()?;
    let checksum = bm.checksum.trim();
    if !checksum.is_empty() {
        Some(format!("md5:{checksum}"))
    } else {
        snap.beatmap_path
            .as_ref()
            .map(|p| format!("path:{}", p.display()))
    }
}

fn has_silver_mod(mods: &[String]) -> bool {
    mods.iter().any(|m| m == "HD" || m == "FL" || m == "FI")
}

/// Build the live/results HUD view from a Tosu snapshot.
pub fn build_live_view(snap: &Snapshot) -> Option<LiveView> {
    match snap.state.as_str() {
        "play" => {
            let p = &snap.play;
            let counts = Counts {
                great: p.hits.great,
                ok: p.hits.ok,
                meh: p.hits.meh,
                miss: p.hits.miss,
            };
            let acc_frac = if p.accuracy > 0.0 && p.accuracy <= 100.0 {
                p.accuracy / 100.0
            } else {
                calc_accuracy(counts.great, counts.ok, counts.meh, counts.miss)
            };
            let mut grade = p.rank_current.trim().to_uppercase();
            if grade.is_empty() {
                grade = calc_grade(acc_frac, counts.miss, has_silver_mod(&p.mods));
            }
            let accuracy = if p.accuracy.is_finite() { p.accuracy } else { 0.0 };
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
                meh: r.hits.meh,
                miss: r.hits.miss,
            };
            let mut grade = r.rank.trim().to_uppercase();
            if grade.is_empty() {
                grade = calc_grade(
                    calc_accuracy(counts.great, counts.ok, counts.meh, counts.miss),
                    counts.miss,
                    has_silver_mod(&r.mods),
                );
            }
            let map_combo = snap.beatmap.as_ref().map(|b| b.max_combo).unwrap_or(0);
            Some(LiveView {
                label: "RESULT",
                accuracy: if r.accuracy.is_finite() { r.accuracy } else { 0.0 },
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

// ─────────────────────────── Application ─────────────────────────────────────

pub struct GlideApp {
    feed: Feed,
    ws_stop: Arc<AtomicBool>,
    ws_thread: Option<std::thread::JoinHandle<()>>,
    last_seq: u64,

    pub(crate) snap: Option<Snapshot>,
    pub(crate) tosu_connected: bool,

    /// Current map identity (checksum, or file path when no checksum).
    pub(crate) map_key: Option<String>,
    /// Hit objects as written in the .osu file, before playfield mods.
    objects_raw: Option<Arc<Vec<HitObject>>>,
    /// Hit objects with the current playfield mods (Hard Rock / Mirror) applied.
    pub(crate) objects: Option<Arc<Vec<HitObject>>>,
    /// Playfield flips currently applied to `objects`.
    object_mods: PlayfieldMods,
    pub(crate) map_error: Option<String>,
    pub(crate) bg: Option<LoadedBg>,

    pub(crate) inputs: CountInputs,
    /// Transient info note (e.g. "Target reset — the map changed.").
    pub(crate) note: Option<(String, Instant)>,

    pub(crate) overlay_visible: bool,
    /// Highlighted game-mode row in the sidebar (osu!standard view).
    pub(crate) ui_mode: usize,
    /// Set when the osu!mania sidebar tab is clicked; the root app then
    /// switches to the mania view.
    pub(crate) mania_request: bool,
    /// Set when the osu!taiko sidebar tab is clicked.
    pub(crate) taiko_request: bool,
    /// Set when the osu!catch sidebar tab is clicked.
    pub(crate) catch_request: bool,
    pub(crate) controller: BotController,
    pub(crate) derived: Derived,

    prev_keys: (bool, bool, bool),
    clock: PlayClock,
    /// Q was pressed mid-play while osu! was paused (e.g. Start button in Glide):
    /// start as soon as the gameplay clock runs again.
    arm_resume: bool,
    paused_snaps: u32,
    play_obs_logs: u32,
    dbg_last_state: String,
    dbg_last_play_log: Option<Instant>,
    /// Last Human-like setting written to disk (so the toggle stays on until
    /// the user turns it off, even across restarts).
    last_saved_human_like: bool,
}

impl GlideApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::install_fonts(&cc.egui_ctx);
        theme::apply_style(&cc.egui_ctx);

        let mut timing = BotTiming::default();
        // The original engine maps the osu! playfield from the primary screen
        // size (1920x1080 in the shipped config). Querying the real size keeps
        // the same percentages on other resolutions.
        let (sw, sh) = input::screen_size();
        if sw > 0.0 && sh > 0.0 {
            timing.screen_w = sw;
            timing.screen_h = sh;
        }
        if let Some(on) = load_human_like_setting() {
            timing.human_like = on;
        }
        let saved_human_like = timing.human_like;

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
            object_mods: PlayfieldMods::default(),
            map_error: None,
            bg: None,
            inputs: CountInputs::default(),
            note: None,
            overlay_visible: true,
            ui_mode: 0,
            mania_request: false,
            taiko_request: false,
            catch_request: false,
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
            last_saved_human_like: saved_human_like,
        }
    }

    /// Called by the root app when the user switches to another ruleset tab:
    /// stop any armed/running bot and drop the pending switch request.
    pub fn leave_mode(&mut self) {
        self.mania_request = false;
        self.taiko_request = false;
        self.catch_request = false;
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
                    glide_core::bot::live_clock().set_at(live, age_ms);
                }
                None => glide_core::bot::live_clock().clear(),
            }
        } else {
            glide_core::bot::live_clock().clear();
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
                // The map ended or the player left the play screen. Any still
                // running worker (e.g. holding the last slider) is stopped.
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
        self.object_mods = PlayfieldMods::default();
        self.map_error = None;
        self.bg = None;

        if snap.beatmap.is_some() {
            match &snap.beatmap_path {
                Some(path) => match parse_osu_file(path) {
                    Ok(objs) if !objs.is_empty() => {
                        self.objects_raw = Some(Arc::new(objs));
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
            if let Some(bg_path) = &snap.background_path {
                self.bg = load_background(ctx, bg_path);
            }
        }
        let pm = PlayfieldMods::from_mods(&snap.play.mods, &snap.play.mirror_reflection);
        self.rebuild_objects(pm);

        // Custom target counts belong to the previous checksum: always clear.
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
        let (Some(_), Some(hw)) = (self.derived.target.as_ref(), self.derived.hit_window) else {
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
        let ar = self.derived.ar;
        let cs = self.derived.cs;
        let target_mode = self.derived.target_mode;
        let classic = self
            .derived
            .mods
            .iter()
            .any(|m| m.eq_ignore_ascii_case("CL"));
        let sync = sync_wall_at(live, first, rate, snap.received_at, now, &self.controller.timing);
        glide_core::debug::log(format!(
            "start_from_snapshot: live={live:.1} first={first:.1} rate={rate} age_ms={:.1} sync_rel_now_ms={:.1} mods={:?} target_mode={target_mode} requested={:?} first_obj_time={} objects={}",
            now.saturating_duration_since(snap.received_at).as_secs_f64() * 1000.0,
            if sync >= now { sync.duration_since(now).as_secs_f64() * 1000.0 } else { -now.duration_since(sync).as_secs_f64() * 1000.0 },
            self.derived.mods,
            self.derived.requested,
            objects[0].time_ms,
            objects.len(),
        ));
        if let Err(e) = self
            .controller
            .start(&objects, requested, target_mode, sync, rate, ar, cs, hw, classic)
        {
            self.controller.disarm();
            self.controller.set_status(format!("Not started — {e}."), true);
        }
    }

    fn refresh_derived(&mut self) {
        let mut d = Derived {
            rate: 1.0,
            ar: 9.0,
            cs: 5.0,
            ..Default::default()
        };
        if let Some(s) = self.snap.as_ref() {
            d.rate = clock_rate_from_mods(&s.play.mods, s.play.rate);
            d.mods = s.play.mods.clone();
            d.live = build_live_view(s);
            if let Some(bm) = s.beatmap.as_ref() {
                if bm.ar_converted > 0.0 {
                    d.ar = bm.ar_converted;
                }
                if bm.cs_converted > 0.0 {
                    d.cs = bm.cs_converted;
                }
            }
        }

        let parsed = (|| -> Result<Counts, String> {
            Ok(Counts {
                great: parse_count_field(&self.inputs.great)?,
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
                if let Some(bm) = self.snap.as_ref().and_then(|s| s.beatmap.as_ref()) {
                    let norm = normalize_counts(&NormalizeInput {
                        counts: requested,
                        objects: ObjectCounts {
                            circles: bm.circles,
                            sliders: bm.sliders,
                            spinners: bm.spinners,
                        },
                    });
                    if norm.valid {
                        let rate = d.rate;
                        let hw = bm.hit_window(rate);
                        let diff = bm.to_pp_difficulty(rate);
                        let counts = Counts {
                            great: norm.total_great,
                            ok: norm.ok,
                            meh: norm.meh,
                            miss: norm.miss,
                        };
                        let pred = compute_pp(&PredictInput {
                            counts,
                            difficulty: diff.clone(),
                            mods: d.mods.clone(),
                            clock_rate: rate,
                            combo: None,
                            slider_tail_hits: None,
                            slider_tick_miss: 0,
                        });
                        let perfect = compute_pp(&PredictInput {
                            counts: Counts {
                                great: norm.total,
                                ok: 0,
                                meh: 0,
                                miss: 0,
                            },
                            difficulty: diff.clone(),
                            mods: d.mods.clone(),
                            clock_rate: rate,
                            combo: None,
                            slider_tail_hits: None,
                            slider_tick_miss: 0,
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
                        d.hit_window = Some(hw);
                        d.difficulty = Some(diff);
                    } else {
                        d.error_text = Some(friendly_norm_error(
                            norm.error.as_deref().unwrap_or("Invalid counts."),
                            &norm,
                        ));
                        d.normalize = Some(norm);
                    }
                }
            }
        }
        self.derived = d;
        // Mods can change without a map change (e.g. turning Hard Rock on in
        // song select); keep the hit objects in line with them.
        let pm = PlayfieldMods::from_mods(
            &self.derived.mods,
            self.snap
                .as_ref()
                .map(|s| s.play.mirror_reflection.as_str())
                .unwrap_or(""),
        );
        self.sync_object_mods(pm);
    }

    /// Build `objects` from the raw .osu objects with the given playfield
    /// mods applied (Hard Rock flips y, Mirror flips x and/or y).
    fn rebuild_objects(&mut self, mods: PlayfieldMods) {
        self.object_mods = mods;
        self.objects = self.objects_raw.as_ref().map(|raw| {
            let mut objs = (**raw).clone();
            apply_playfield_mods(&mut objs, mods);
            Arc::new(objs)
        });
        if !mods.is_identity() {
            glide_core::debug::log(format!(
                "objects: playfield flipped for mods flip_x={} flip_y={} count={}",
                mods.flip_x,
                mods.flip_y,
                self.objects.as_ref().map(|o| o.len()).unwrap_or(0)
            ));
        }
    }

    /// Rebuild the hit objects when the playfield mods change.
    fn sync_object_mods(&mut self, mods: PlayfieldMods) {
        if mods != self.object_mods {
            self.rebuild_objects(mods);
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
                .set_status("No map loaded yet — hover a map in osu!.", true);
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
        let (Some(_), Some(hw)) = (self.derived.target.as_ref(), self.derived.hit_window) else {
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
        let ar = self.derived.ar;
        let cs = self.derived.cs;
        let first = objects[0].time_ms as f64;

        if snap.state == "play" {
            if let Some(live) = snap.beatmap.as_ref().and_then(|b| b.live_ms) {
                // Immediate start is only safe once Tosu reports a real,
                // advancing gameplay clock. During loading osu!lazer already
                // says "play" while live is still the old select/preview
                // clock, so fall through to arming instead.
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
                        "on_q mid-play: live={live:.1} first={first:.1} rate={rate} age_ms={:.1} sync_rel_now_ms={:.1} paused={} focused={} mods={:?} target_mode={target_mode} requested={:?} objects={} first_obj_time={}",
                        snap.paused,
                        snap.focused,
                        now.saturating_duration_since(snap.received_at).as_secs_f64() * 1000.0,
                        if sync >= now { sync.duration_since(now).as_secs_f64() * 1000.0 } else { -now.duration_since(sync).as_secs_f64() * 1000.0 },
                        self.derived.mods,
                        self.derived.requested,
                        objects.len(),
                        objects[0].time_ms,
                    ));
                    let classic = self
                        .derived
                        .mods
                        .iter()
                        .any(|m| m.eq_ignore_ascii_case("CL"));
                    if let Err(e) = self
                        .controller
                        .start(&objects, requested, target_mode, sync, rate, ar, cs, hw, classic)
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
            // Mid-play but not startable right now (paused, loading or the
            // clock is not trusted yet): start as soon as the clock runs.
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
        let human_like = self.controller.timing.human_like;
        if human_like != self.last_saved_human_like {
            self.last_saved_human_like = human_like;
            save_human_like_setting(human_like);
        }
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

        // Overlay viewport: transparent, undecorated, always-on-top, click-through.
        // The builder is passed every frame; egui diffs it and sends the
        // visibility command when `overlay_visible` changes.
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

fn human_like_setting_path() -> std::path::PathBuf {
    if let Some(dir) = std::env::var_os("APPDATA") {
        return std::path::PathBuf::from(dir)
            .join("glide")
            .join("human_like.txt");
    }
    std::env::temp_dir().join("glide_human_like.txt")
}

fn load_human_like_setting() -> Option<bool> {
    let s = std::fs::read_to_string(human_like_setting_path()).ok()?;
    match s.trim() {
        "1" | "true" | "on" => Some(true),
        "0" | "false" | "off" => Some(false),
        _ => None,
    }
}

fn save_human_like_setting(on: bool) {
    let path = human_like_setting_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, if on { "1" } else { "0" });
}

/// Expose the note-freshness helper for the UI module.
pub fn note_is_fresh(note: &Option<(String, Instant)>) -> bool {
    note.as_ref()
        .map(|(_, t)| t.elapsed().as_secs() < NOTE_DURATION_SECS)
        .unwrap_or(false)
}
