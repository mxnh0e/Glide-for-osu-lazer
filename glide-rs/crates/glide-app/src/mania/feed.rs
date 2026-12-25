//! Background Tosu v2 WebSocket reader. The reader thread stores the latest
//! snapshot in a small mutex-protected mailbox; the UI thread polls it.

use glide_core::mania::tosu::{run_ws_client_with_status, Snapshot};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

/// Default Tosu port (24050).
const DEFAULT_TOSU_PORT: u16 = 24050;

/// Tosu port: `GLIDE_TOSU_PORT` environment variable, else 24050.
pub fn tosu_port() -> u16 {
    std::env::var("GLIDE_TOSU_PORT")
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .filter(|p| *p > 0)
        .unwrap_or(DEFAULT_TOSU_PORT)
}

/// Tosu v2 WebSocket URL for the configured port.
pub fn tosu_ws_url() -> String {
    format!("ws://127.0.0.1:{}/websocket/v2", tosu_port())
}

/// Candidate places for osu!.exe, most likely first.
fn osu_candidates() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut push = |p: PathBuf| {
        if p.is_file() && !out.contains(&p) {
            out.push(p);
        }
    };
    // 1. Explicit override.
    for var in ["GLIDE_OSU_EXE", "OSU_EXE"] {
        if let Ok(v) = std::env::var(var) {
            push(PathBuf::from(v.trim().trim_matches('"')));
        }
    }
    // 2. osu!lazer's default per-user install; `current` holds the live game.
    if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        for rel in ["osulazer/current/osu!.exe", "osulazer/osu!.exe"] {
            push(local.join(rel));
        }
    }
    // 3. Next to Glide or the project folders, in case of a portable copy.
    if let Ok(exe) = std::env::current_exe() {
        let mut dir = exe.parent().map(Path::to_path_buf);
        for _ in 0..5 {
            let Some(d) = dir else { break };
            push(d.join("osu!.exe"));
            push(d.join("osulazer/current/osu!.exe"));
            dir = d.parent().map(Path::to_path_buf);
        }
    }
    out
}

/// True when a process named `osu!.exe` is running.
#[cfg(windows)]
fn osu_is_running() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap.is_null() || snap == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut found = false;
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                if name.eq_ignore_ascii_case("osu!.exe") {
                    found = true;
                    break;
                }
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
        found
    }
}

#[cfg(not(windows))]
fn osu_is_running() -> bool {
    false
}

/// Start osu!lazer at Glide startup when it is not already running.
pub fn ensure_osu_running() {
    if osu_is_running() {
        glide_core::debug::log("osu auto-start: osu! is already running".to_owned());
        return;
    }
    let Some(exe) = osu_candidates().into_iter().next() else {
        glide_core::debug::log("osu auto-start: osu!.exe not found".to_owned());
        return;
    };
    let mut cmd = Command::new(&exe);
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    // Glide has no console, so give the child valid null handles.
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match cmd.spawn() {
        Ok(child) => glide_core::debug::log(format!(
            "osu auto-start: started {} (pid {})",
            exe.display(),
            child.id()
        )),
        Err(e) => glide_core::debug::log(format!(
            "osu auto-start: failed to start {}: {e}",
            exe.display()
        )),
    }
}

/// Start the built-in Tosu when nothing is listening on the Tosu port yet.
/// The feed thread keeps retrying and connects as soon as Tosu is up.
pub fn ensure_tosu_running() {
    crate::tosu_bundle::ensure_tosu_running();
}

#[derive(Default)]
pub struct FeedState {
    pub seq: u64,
    pub latest: Option<Snapshot>,
    pub connected: bool,
}

#[derive(Clone)]
pub struct Feed {
    state: Arc<Mutex<FeedState>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Feed {
    /// Start the reconnect loop on a background thread.
    pub fn spawn(stop: Arc<AtomicBool>) -> (Feed, Option<JoinHandle<()>>) {
        ensure_osu_running();
        ensure_tosu_running();
        let state = Arc::new(Mutex::new(FeedState::default()));
        let feed = Feed {
            state: Arc::clone(&state),
        };
        let st = Arc::clone(&state);
        let ws_url = tosu_ws_url();
        let handle = std::thread::Builder::new()
            .name("glide-mania-tosu-ws".to_owned())
            .spawn(move || {
                let st_snap = Arc::clone(&st);
                let st_status = Arc::clone(&st);
                run_ws_client_with_status(
                    &ws_url,
                    &stop,
                    move |snap| {
                        let mut g = lock(&st_snap);
                        g.seq = g.seq.wrapping_add(1);
                        g.latest = Some(snap);
                        g.connected = true;
                    },
                    move |connected| {
                        let mut g = lock(&st_status);
                        g.connected = connected;
                    },
                );
            })
            .ok();
        (feed, handle)
    }

    /// (sequence number, latest snapshot, connected flag)
    pub fn poll(&self) -> (u64, Option<Snapshot>, bool) {
        let g = lock(&self.state);
        (g.seq, g.latest.clone(), g.connected)
    }
}
