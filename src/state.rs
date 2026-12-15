//! Shared state and small helpers used by the hook, the tray/menu and the overlay.
#![allow(unused_imports)]

use std::{
    collections::HashSet,
    ffi::c_void,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering},
        mpsc,
    },
    thread,
};

use std::collections::HashMap;

use crate::config::{Binding, Config};
use windows::{
    Win32::{
        Foundation::{
            COLORREF, CloseHandle, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
        },
        Graphics::Gdi::*,
        System::{
            LibraryLoader::{GetModuleHandleW, GetProcAddress},
            Threading::{
                OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                QueryFullProcessImageNameW,
            },
        },
        UI::{
            Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
            HiDpi::GetDpiForSystem,
            Shell::{
                NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
                Shell_NotifyIconW,
            },
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, Result, s, w},
};

pub struct Runtime {
    pub cfg: Arc<Config>,
    /// bit n set = MO(n) key held right now
    pub layers: u16,
    /// key -> layer it switched on, so key-up releases the right one even when
    /// the key is bound to a different MO() in the layer it just opened
    pub mo: HashMap<u32, u8>,
    /// latched layer set by `call:layer<N>`: 0 or one bit
    pub latch: u16,
    pub held: HashSet<u32>, // keys whose key-down we swallowed (so we also swallow key-up / repeats)
    pub paused: bool,
}

pub struct Job {
    pub binding: Arc<Binding>,
    pub ctx: String,
    pub exe: Option<String>,
    pub layer: u8,
    pub vk: u32,
}

pub static RT: Mutex<Option<Runtime>> = Mutex::new(None);
pub static TX: OnceLock<mpsc::Sender<Job>> = OnceLock::new();
pub static CFG_PATH: OnceLock<PathBuf> = OnceLock::new();
pub static TRAY: AtomicIsize = AtomicIsize::new(0);
/// True only while remapme has registered its own notification-area icon.
/// Hosts that provide their own tray run remapme with `.tray(false)`, and a
/// `Shell_NotifyIcon` call for an icon that was never added is a needless
/// cross-process call that can stall or wedge the shell.
pub static TRAY_ENABLED: AtomicBool = AtomicBool::new(false);
pub static OVERLAY: AtomicIsize = AtomicIsize::new(0);
pub static OVERLAY_FORCE: AtomicBool = AtomicBool::new(false);
pub static TASKBAR_MSG: AtomicU32 = AtomicU32::new(0);

/// posted to the tray window; wparam = vk that just fired (0 = just refresh)
pub const WM_OVERLAY: u32 = WM_APP + 2;

pub fn foreground_exe() -> Option<String> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let r = QueryFullProcessImageNameW(
            h,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(h);
        r.ok()?;
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        Path::new(&full)
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
    }
}

pub fn tray_hwnd() -> Option<HWND> {
    let v = TRAY.load(Ordering::Relaxed);
    (v != 0).then(|| HWND(v as *mut c_void))
}

pub fn overlay_hwnd() -> Option<HWND> {
    let v = OVERLAY.load(Ordering::Relaxed);
    (v != 0).then(|| HWND(v as *mut c_void))
}

pub fn post_overlay(vk: u32) {
    if let Some(h) = tray_hwnd() {
        unsafe {
            let _ = PostMessageW(Some(h), WM_OVERLAY, WPARAM(vk as usize), LPARAM(0));
        }
    }
}

pub fn post_command(id: usize) {
    if let Some(h) = tray_hwnd() {
        unsafe {
            let _ = PostMessageW(Some(h), WM_COMMAND, WPARAM(id), LPARAM(0));
        }
    }
}

/// Copy what we need out of RT and drop the lock before touching any window API
/// (window calls can pump messages -> re-enter the hook -> deadlock on the mutex).
///
/// Returns the config, the active layer bits (held MO keys or the latch) and
/// whether a MO key is actually held — the overlay uses the last one to decide
/// whether to keep itself open.
pub fn snapshot() -> Option<(Arc<Config>, u16, bool)> {
    let g = RT.lock().ok()?;
    let rt = g.as_ref()?;
    Some((rt.cfg.clone(), effective(rt), rt.layers != 0))
}

/// Held MO layers plus the latched layer, as a bitmask.
pub fn effective(rt: &Runtime) -> u16 {
    rt.layers | rt.latch
}

pub fn layer_bit(n: u8) -> u16 {
    1 << (n.min(15) as u16)
}

/// Highest active layer; 0 (base) when nothing is held or latched.
pub fn active_layer(layers: u16) -> u8 {
    (0..16u8)
        .rev()
        .find(|n| layers & layer_bit(*n) != 0)
        .unwrap_or(0)
}

pub fn msgbox(text: &str) {
    unsafe {
        MessageBoxW(
            tray_hwnd(),
            &HSTRING::from(text),
            w!("Macropad remapper"),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND | MB_TOPMOST,
        );
    }
}

/// Non-fatal alert: the app keeps running with the parts that did load.
pub fn warnbox(text: &str) {
    unsafe {
        MessageBoxW(
            tray_hwnd(),
            &HSTRING::from(text),
            w!("Macropad remapper"),
            MB_OK | MB_ICONWARNING | MB_SETFOREGROUND | MB_TOPMOST,
        );
    }
}

/// Shows a topmost, owner-less alert on a separate thread.
///
/// Never call a modal dialog from the window thread: it also hosts the
/// low-level keyboard hook, and a dialog pumping messages there can re-enter
/// the hook and the command handlers. Reload reports its warnings this way so
/// the remapper keeps responding even while the box is up.
pub fn alert(text: &str) {
    let text = text.to_owned();
    thread::spawn(move || unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(text),
            w!("Macropad remapper"),
            MB_OK | MB_ICONWARNING | MB_SETFOREGROUND | MB_TOPMOST,
        );
    });
}
