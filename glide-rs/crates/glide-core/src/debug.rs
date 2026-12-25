//! Optional file logging for diagnosing timing/behaviour in real plays.
//! Disabled unless the `GLIDE_DEBUG_LOG` environment variable is set to a path.

use std::io::Write;
use std::sync::{Mutex, OnceLock};

fn file() -> Option<&'static Mutex<std::fs::File>> {
    static F: OnceLock<Option<Mutex<std::fs::File>>> = OnceLock::new();
    F.get_or_init(|| {
        let path = std::env::var("GLIDE_DEBUG_LOG").ok()?;
        if path.trim().is_empty() {
            return None;
        }
        let f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .ok()?;
        Some(Mutex::new(f))
    })
    .as_ref()
}

/// True when the debug log file is open (use to skip building log lines).
pub fn enabled() -> bool {
    file().is_some()
}

/// Append a timestamped line to the debug log (no-op when disabled).
pub fn log(msg: impl AsRef<str>) {
    if let Some(f) = file() {
        if let Ok(mut f) = f.lock() {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            let _ = writeln!(f, "{}.{:03} {}", now.as_secs(), now.subsec_millis(), msg.as_ref());
            let _ = f.flush();
        }
    }
}
