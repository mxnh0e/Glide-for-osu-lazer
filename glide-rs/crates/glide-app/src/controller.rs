//! Bot lifecycle: arming (Q), starting a run, stopping (W) and reporting
//! status. The actual scheduling and input playback live in
//! `glide_core::bot::run_play`.

use glide_core::bot::{run_play, BotTiming, PlayParams};
use glide_core::osu::HitObject;
use glide_core::plan::{build_plan, Judgement};
use glide_core::pp::{Counts, HitWindow};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub struct RunningBot {
    pub stop: Arc<AtomicBool>,
    pub handle: Option<JoinHandle<()>>,
    pub label: String,
}

pub struct BotController {
    pub timing: BotTiming,
    pub running: Option<RunningBot>,
    /// Q was pressed and we are waiting for the map to actually start.
    pub armed: bool,
    /// The current/previous run was claimed by auto-start (prevents doubles).
    pub auto_started: bool,
    pub status: String,
    pub is_error: bool,
    seed: u64,
}

impl BotController {
    pub fn new(timing: BotTiming) -> Self {
        Self {
            timing,
            running: None,
            armed: false,
            auto_started: false,
            status: "Ready. Press Q to start, W to stop.".to_owned(),
            is_error: false,
            seed: 0x51_7C_C1_B7_27_22_0A_95,
        }
    }

    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    pub fn set_status(&mut self, message: impl Into<String>, is_error: bool) {
        self.status = message.into();
        self.is_error = is_error;
    }

    fn next_seed(&mut self) -> u64 {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        self.seed = self.seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        (now ^ self.seed.rotate_left(17)) | 1
    }

    /// Stop the worker (if any) without touching arm state or status.
    fn stop_worker(&mut self) {
        if let Some(mut r) = self.running.take() {
            r.stop.store(true, Ordering::SeqCst);
            if let Some(h) = r.handle.take() {
                let _ = h.join();
            }
        }
    }

    /// W / stop button: cancel the arm and stop a running play.
    pub fn stop(&mut self) {
        self.stop_worker();
        self.armed = false;
        self.auto_started = false;
        self.set_status("Stopped.", false);
    }

    /// Stop the worker while leaving armed/auto_started untouched, then set a
    /// status message (used when the map changes or play leaves the screen).
    pub fn stop_with_status(&mut self, message: impl Into<String>, is_error: bool) {
        self.stop_worker();
        self.set_status(message, is_error);
    }

    pub fn disarm(&mut self) {
        self.armed = false;
        self.auto_started = false;
    }

    /// Called by the UI loop to notice a naturally finished run.
    pub fn poll_finished(&mut self) {
        let finished = self
            .running
            .as_ref()
            .and_then(|r| r.handle.as_ref())
            .map(|h| h.is_finished())
            .unwrap_or(false);
        if finished {
            if let Some(mut r) = self.running.take() {
                if let Some(h) = r.handle.take() {
                    let _ = h.join();
                }
                self.set_status(format!("Run finished — {}.", r.label), false);
            }
        }
    }

    /// Q pressed but the map is not running yet.
    pub fn arm(&mut self, target_mode: bool) {
        self.armed = true;
        self.auto_started = false;
        let mode = if target_mode { "target" } else { "perfect" };
        self.set_status(
            format!("Armed in {mode} mode — waiting for the map to start. Press Q to sync now, W to cancel."),
            false,
        );
    }

    /// Start a play. In perfect mode every object is hit Great; in target
    /// mode the plan reproduces the requested counts exactly (unfilled
    /// objects are Greats, spinners are Great unless misses spill onto them).
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        &mut self,
        objects: &Arc<Vec<HitObject>>,
        requested: Counts,
        target_mode: bool,
        sync_wall: Instant,
        rate: f64,
        ar: f64,
        cs: f64,
        hit_window: HitWindow,
        classic: bool,
    ) -> Result<(), String> {
        if objects.is_empty() {
            return Err("the loaded map has no hit objects".to_owned());
        }

        let mut plan: Option<Vec<Judgement>> = None;
        let mut label = "Perfect run".to_owned();
        if target_mode {
            let kinds: Vec<String> = objects
                .iter()
                .map(|o| {
                    if o.is_spinner {
                        "p"
                    } else if o.is_slider {
                        "s"
                    } else {
                        "c"
                    }
                    .to_owned()
                })
                .collect();
            let plan_seed = self.next_seed();
            let out = build_plan(&kinds, requested, plan_seed);
            if !out.ok {
                return Err(out
                    .error
                    .unwrap_or_else(|| "invalid target counts".to_owned()));
            }
            let judgements: Vec<Judgement> = out
                .judgements
                .iter()
                .map(|code| match code.as_str() {
                    "o" => Judgement::Ok,
                    "m" => Judgement::Meh,
                    "x" => Judgement::Miss,
                    _ => Judgement::Great,
                })
                .collect();
            let counts = out.counts.unwrap_or(requested);
            label = format!(
                "Target run · {} G / {} O / {} M / {} X",
                counts.great, counts.ok, counts.meh, counts.miss
            );
            plan = Some(judgements);
        }

        // Never run two workers at once.
        self.stop_worker();

        let stop = Arc::new(AtomicBool::new(false));
        let stop_worker_flag = Arc::clone(&stop);
        let objects_worker = Arc::clone(objects);
        let timing = self.timing.clone();
        let seed = self.next_seed();
        let first_note_ms = objects[0].time_ms as f64;
        let rate = if rate > 0.0 { rate } else { 1.0 };
        let params = PlayParams {
            sync_wall,
            first_note_ms,
            rate,
            ar,
            cs,
            hit_window,
            plan,
            classic,
            timing,
            seed,
        };

        let handle = std::thread::Builder::new()
            .name("glide-play".to_owned())
            .spawn(move || {
                run_play(objects_worker, params, stop_worker_flag);
            })
            .map_err(|e| format!("could not start the bot thread ({e})"))?;

        self.running = Some(RunningBot {
            stop,
            handle: Some(handle),
            label: label.clone(),
        });
        self.armed = false;
        self.auto_started = true;
        self.set_status(format!("Playing — {label}."), false);
        Ok(())
    }
}

impl Drop for BotController {
    fn drop(&mut self) {
        self.stop_worker();
    }
}
