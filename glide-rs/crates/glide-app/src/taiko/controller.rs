//! Bot lifecycle: arming (Q), starting a run, stopping (W) and reporting
//! status. Scheduling and input playback live in
//! `glide_core::taiko::bot::run_play`.

use glide_core::taiko::bot::{run_play, BotTiming, PlayParams};
use glide_core::taiko::osu::TaikoObject;
use glide_core::taiko::plan::{build_plan, HitMark};
use glide_core::taiko::pp::{Counts, TaikoWindows};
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

    /// Start a play.
    ///
    /// * Perfect mode (`target_mode == false`): every hit is played on time
    ///   (Great) and every drum roll / swell is mashed.
    /// * Target mode: `counts` are the filled Great/Ok/Miss counts; the
    ///   planner spreads Oks and Misses over the Hit objects.
    pub fn start(
        &mut self,
        objects: &Arc<Vec<TaikoObject>>,
        counts: Counts,
        target_mode: bool,
        sync_wall: Instant,
        rate: f64,
        windows: TaikoWindows,
    ) -> Result<(), String> {
        if objects.is_empty() {
            return Err("the loaded map has no hit objects".to_owned());
        }
        if !windows.is_valid() {
            return Err("the hit windows for this map are not available".to_owned());
        }

        let seed = self.next_seed();
        let total_slots: i64 = objects.iter().map(|o| o.judgement_slots() as i64).sum();
        let plan_counts = if target_mode {
            counts
        } else {
            Counts {
                great: total_slots,
                ok: 0,
                miss: 0,
            }
        };
        let out = build_plan(objects, plan_counts, seed);
        let achieved = out.counts.unwrap_or(plan_counts);
        let label = if target_mode {
            format!(
                "Target run · {} Great / {} Ok / {} Miss",
                achieved.great, achieved.ok, achieved.miss
            )
        } else {
            "Perfect run".to_owned()
        };
        let plan: Option<Vec<HitMark>> = if target_mode {
            Some(out.marks)
        } else {
            None
        };

        // Never run two workers at once.
        self.stop_worker();

        let stop = Arc::new(AtomicBool::new(false));
        let stop_worker_flag = Arc::clone(&stop);
        let objects_worker = Arc::clone(objects);
        let timing = self.timing.clone();
        let first_note_ms = objects[0].time_ms as f64;
        let rate = if rate > 0.0 && rate.is_finite() { rate } else { 1.0 };
        let params = PlayParams {
            sync_wall,
            first_note_ms,
            rate,
            windows,
            plan,
            timing,
        };

        let handle = std::thread::Builder::new()
            .name("glide-taiko-play".to_owned())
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
