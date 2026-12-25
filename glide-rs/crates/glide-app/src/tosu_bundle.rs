//! Built-in Tosu. Glide carries the Tosu memory reader (source in `tosu-src/`,
//! engine in `assets/tosu.exe`) and starts it on its own when nothing answers
//! on the Tosu port, so a separate Tosu install is not needed.

use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Tosu engine, version 4.27.0 (built from `tosu-src/`).
const TOSU_EXE: &[u8] = include_bytes!("../assets/tosu.exe");
/// Settings for the bundled Tosu: the same rates as the Tosu setup Glide is
/// tested with, but no auto-update and no dashboard tab. `{PORT}` is replaced.
const TOSU_ENV: &str = "DEBUG_LOG=false\n\
ENABLE_AUTOUPDATE=false\n\
OPEN_DASHBOARD_ON_STARTUP=false\n\
\n\
SHOW_MP_COMMANDS=false\n\
CALCULATE_PP=true\n\
READ_MANIA_SCROLL_SPEED=true\n\
\n\
ENABLE_KEY_OVERLAY=true\n\
ENABLE_INGAME_OVERLAY=false\n\
\n\
POLL_RATE=150\n\
PRECISE_DATA_POLL_RATE=10\n\
\n\
INGAME_OVERLAY_KEYBIND=Control + Shift + Space\n\
INGAME_OVERLAY_MAX_FPS=60\n\
\n\
SERVER_IP=127.0.0.1\n\
SERVER_PORT={PORT}\n\
ALLOWED_IPS=127.0.0.1,localhost,absolute\n\
\n\
STATIC_FOLDER_PATH=./static\n";

/// Tosu port: `GLIDE_TOSU_PORT` environment variable, else 24050.
pub fn tosu_port() -> u16 {
    std::env::var("GLIDE_TOSU_PORT")
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .filter(|p| *p > 0)
        .unwrap_or(24050)
}

fn port_open(port: u16) -> bool {
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok()
}

/// Folder that holds the extracted engine: `%LOCALAPPDATA%\Glide\tosu`.
fn bundle_dir() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)?;
    let dir = local.join("Glide").join("tosu");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// Write the embedded engine (once) and its settings into the data folder and
/// return the path of `tosu.exe`.
fn ensure_extracted(port: u16) -> std::io::Result<PathBuf> {
    let dir = bundle_dir().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "no LOCALAPPDATA folder")
    })?;
    let exe = dir.join("tosu.exe");
    let have = std::fs::metadata(&exe).map(|m| m.len() == TOSU_EXE.len() as u64).unwrap_or(false);
    if !have {
        let tmp = dir.join("tosu.exe.tmp");
        std::fs::write(&tmp, TOSU_EXE)?;
        let _ = std::fs::remove_file(&exe);
        std::fs::rename(&tmp, &exe)?;
    }
    std::fs::write(dir.join("tosu.env"), TOSU_ENV.replace("{PORT}", &port.to_string()))?;
    let _ = std::fs::create_dir_all(dir.join("static"));
    Ok(exe)
}

/// True while this Glide run has already started the built-in Tosu. All four
/// mode views call this at startup, and Tosu needs about a second to open its
/// port, so the flag stops a second copy from being started.
static STARTED: AtomicBool = AtomicBool::new(false);

/// Start the built-in Tosu when nothing is listening on the Tosu port yet.
/// The feed thread keeps retrying and connects as soon as Tosu is up.
pub fn ensure_tosu_running() {
    let port = tosu_port();
    if port_open(port) {
        return;
    }
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    // Unpacking the 100 MB engine can take a while on the first start, and
    // the mode views call this while the window is being set up: do the work
    // off the UI thread. The feeds keep retrying until the port opens.
    let worker = std::thread::Builder::new()
        .name("glide-tosu-start".to_owned())
        .spawn(move || start_bundled(port));
    if worker.is_err() {
        STARTED.store(false, Ordering::SeqCst);
    }
}

fn start_bundled(port: u16) {
    let exe = match ensure_extracted(port) {
        Ok(exe) => exe,
        Err(e) => {
            STARTED.store(false, Ordering::SeqCst);
            glide_core::debug::log(format!("tosu bundle: could not extract tosu.exe: {e}"));
            return;
        }
    };
    let mut cmd = Command::new(&exe);
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    // Glide has no console, so give the child valid null handles and start
    // it without a console window.
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    match cmd.spawn() {
        Ok(child) => glide_core::debug::log(format!(
            "tosu bundle: started {} on port {port} (pid {})",
            exe.display(),
            child.id()
        )),
        Err(e) => {
            STARTED.store(false, Ordering::SeqCst);
            glide_core::debug::log(format!(
                "tosu bundle: failed to start {}: {e}",
                exe.display()
            ));
        }
    }
}
