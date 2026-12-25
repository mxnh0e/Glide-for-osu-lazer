//! Low-level OS input helpers (SendInput mouse/keyboard, cursor position,
//! foreground process, key polling). Windows implementation + no-op stubs
//! for other platforms so the crate still builds and tests elsewhere.

pub const SC_Z: u16 = 0x2C;
pub const SC_X: u16 = 0x2D;

pub const VK_Q: i32 = 0x51;
pub const VK_W: i32 = 0x57;
pub const VK_F8: i32 = 0x77;

#[cfg(windows)]
mod imp {
    use std::sync::Once;
    use windows_sys::Win32::Foundation::{CloseHandle, POINT};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
        KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE, MOUSEINPUT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetForegroundWindow, GetSystemMetrics, GetWindowThreadProcessId, SM_CXSCREEN,
        SM_CYSCREEN,
    };

    #[link(name = "winmm")]
    extern "system" {
        fn timeBeginPeriod(uperiod: u32) -> u32;
    }

    static TIMER: Once = Once::new();

    /// Ask Windows for 1 ms timer resolution (needed for accurate sleeps).
    pub fn ensure_timer_resolution() {
        TIMER.call_once(|| unsafe {
            timeBeginPeriod(1);
        });
    }

    pub fn screen_size() -> (f64, f64) {
        unsafe {
            (
                GetSystemMetrics(SM_CXSCREEN) as f64,
                GetSystemMetrics(SM_CYSCREEN) as f64,
            )
        }
    }

    pub fn cursor_pos() -> Option<(f64, f64)> {
        let mut pt = POINT { x: 0, y: 0 };
        let ok = unsafe { GetCursorPos(&mut pt) };
        if ok != 0 {
            Some((pt.x as f64, pt.y as f64))
        } else {
            None
        }
    }

    fn send(input: &INPUT) {
        unsafe {
            SendInput(1, input, std::mem::size_of::<INPUT>() as i32);
        }
    }

    /// Move the mouse with an absolute SendInput event on the primary monitor.
    pub fn mouse_move(x: f64, y: f64) {
        let (span_w, span_h) = screen_size();
        if span_w <= 0.0 || span_h <= 0.0 {
            return;
        }
        let x = x.max(0.0).min(span_w - 1.0);
        let y = y.max(0.0).min(span_h - 1.0);
        let nx = ((x * 65535.0 / span_w).round() as i32).clamp(0, 65535);
        let ny = ((y * 65535.0 / span_h).round() as i32).clamp(0, 65535);
        let mut input: INPUT = unsafe { std::mem::zeroed() };
        input.r#type = INPUT_MOUSE;
        input.Anonymous = INPUT_0 {
            mi: MOUSEINPUT {
                dx: nx,
                dy: ny,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE,
                time: 0,
                dwExtraInfo: 0,
            },
        };
        send(&input);
    }

    fn key_event(scan: u16, up: bool) {
        let mut input: INPUT = unsafe { std::mem::zeroed() };
        input.r#type = INPUT_KEYBOARD;
        input.Anonymous = INPUT_0 {
            ki: KEYBDINPUT {
                wVk: 0,
                wScan: scan,
                dwFlags: if up {
                    KEYEVENTF_SCANCODE | KEYEVENTF_KEYUP
                } else {
                    KEYEVENTF_SCANCODE
                },
                time: 0,
                dwExtraInfo: 0,
            },
        };
        send(&input);
    }

    pub fn key_down(scan: u16) {
        key_event(scan, false);
    }

    pub fn key_up(scan: u16) {
        key_event(scan, true);
    }

    /// File name (lowercase) of the foreground window's process.
    pub fn foreground_exe() -> Option<String> {
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.is_null() {
                return None;
            }
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == 0 {
                return None;
            }
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return None;
            }
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len);
            CloseHandle(handle);
            if ok == 0 {
                return None;
            }
            let path = String::from_utf16_lossy(&buf[..len as usize]);
            let name = path
                .rsplit(['\\', '/'])
                .next()
                .unwrap_or(&path)
                .to_lowercase();
            Some(name)
        }
    }

    /// True while the key is physically down (GetAsyncKeyState high bit).
    pub fn key_pressed(vk: i32) -> bool {
        unsafe { (GetAsyncKeyState(vk) as u16 & 0x8000) != 0 }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        static CURSOR: Cell<(f64, f64)> = const { Cell::new((0.0, 0.0)) };
    }

    pub fn ensure_timer_resolution() {}

    pub fn screen_size() -> (f64, f64) {
        (1920.0, 1080.0)
    }

    pub fn cursor_pos() -> Option<(f64, f64)> {
        Some(CURSOR.with(|c| c.get()))
    }

    pub fn mouse_move(x: f64, y: f64) {
        CURSOR.with(|c| c.set((x, y)));
    }

    pub fn key_down(_scan: u16) {}
    pub fn key_up(_scan: u16) {}

    pub fn foreground_exe() -> Option<String> {
        None
    }

    pub fn key_pressed(_vk: i32) -> bool {
        false
    }
}

pub use imp::*;

/// True when the foreground window belongs to osu!, our own app, or is unknown.
pub fn foreground_allows_hotkeys() -> bool {
    match foreground_exe() {
        Some(name) => name == "osu!.exe" || name.starts_with("glide"),
        // Unknown foreground (locked screen, elevated window, ...): stay quiet.
        None => false,
    }
}
