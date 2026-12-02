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
    pub m1: bool,
    pub m2: bool,
    pub held: HashSet<u32>, // keys whose key-down we swallowed (so we also swallow key-up / repeats)
    pub paused: bool,
}

pub struct Job {
    pub binding: Arc<Binding>,
    pub ctx: String,
}

pub static RT: Mutex<Option<Runtime>> = Mutex::new(None);
pub static TX: OnceLock<mpsc::Sender<Job>> = OnceLock::new();
pub static CFG_PATH: OnceLock<PathBuf> = OnceLock::new();
pub static TRAY: AtomicIsize = AtomicIsize::new(0);
pub static OVERLAY: AtomicIsize = AtomicIsize::new(0);
pub static OVERLAY_FORCE: AtomicBool = AtomicBool::new(true);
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
pub fn snapshot() -> Option<(Arc<Config>, bool, bool)> {
    let g = RT.lock().ok()?;
    let rt = g.as_ref()?;
    Some((rt.cfg.clone(), rt.m1, rt.m2))
}

pub fn msgbox(text: &str) {
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(text),
            w!("Macropad remapper"),
            MB_OK | MB_ICONERROR,
        );
    }
}
