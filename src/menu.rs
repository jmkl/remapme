//! Tray icon, its popup menu, and the hidden main window's message handler.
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

use crate::{config, overlay, state::*};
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

pub const WM_TRAY: u32 = WM_APP + 1;
pub const ID_RELOAD: usize = 1001;
pub const ID_OPEN: usize = 1002;
pub const ID_PAUSE: usize = 1003;
pub const ID_EXIT: usize = 1004;
pub const ID_OVERLAY: usize = 1005;

fn base_nid(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    }
}

fn fill_tip(dst: &mut [u16; 128], s: &str) {
    *dst = [0; 128];
    for (i, u) in s.encode_utf16().take(127).enumerate() {
        dst[i] = u;
    }
}

pub fn tray_tip(text: &str) {
    let Some(hwnd) = tray_hwnd() else { return };
    let mut nid = base_nid(hwnd);
    nid.uFlags = NIF_TIP;
    fill_tip(&mut nid.szTip, text);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

pub unsafe fn add_tray(hwnd: HWND) {
    let mut nid = base_nid(hwnd);
    nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY;
    nid.hIcon = LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
    fill_tip(&mut nid.szTip, "Macropad remapper");
    let _ = Shell_NotifyIconW(NIM_ADD, &nid);
}

pub unsafe fn remove_tray(hwnd: HWND) {
    let nid = base_nid(hwnd);
    let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
}

pub fn reload() {
    let Some(path) = CFG_PATH.get() else { return };
    match config::load_with(path, &crate::user::names()) {
        Ok((c, warnings)) => {
            if let Ok(mut g) = RT.lock() {
                if let Some(rt) = g.as_mut() {
                    rt.cfg = Arc::new(c);
                    rt.held.clear();
                    rt.mo.clear();
                    rt.layers = 0;
                    rt.latch = 0;
                }
            }
            if warnings.is_empty() {
                tray_tip("Config reloaded");
            } else {
                tray_tip(&format!("Config reloaded ({} warnings)", warnings.len()));
                warnbox(&format!(
                    "Some settings or bindings were ignored:\n\n{}",
                    warnings.join("\n")
                ));
            }
            post_overlay(0);
        }
        Err(e) => msgbox(&e),
    }
}

pub fn toggle_pause() -> bool {
    let paused = {
        let Ok(mut g) = RT.lock() else {
            return false;
        };
        let Some(rt) = g.as_mut() else {
            return false;
        };
        rt.paused = !rt.paused;
        rt.held.clear();
        rt.mo.clear();
        rt.layers = 0;
        rt.latch = 0;
        rt.paused
    };
    tray_tip(if paused {
        "Paused"
    } else {
        "Macropad remapper"
    });
    paused
}

pub unsafe fn show_menu(hwnd: HWND) {
    let paused = RT
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|r| r.paused))
        .unwrap_or(false);
    let forced = OVERLAY_FORCE.load(Ordering::Relaxed);
    let Ok(menu) = CreatePopupMenu() else { return };
    let _ = AppendMenuW(menu, MF_STRING, ID_RELOAD, w!("Reload config"));
    let _ = AppendMenuW(menu, MF_STRING, ID_OPEN, w!("Open config"));
    let f = if forced {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING
    };
    let _ = AppendMenuW(menu, f, ID_OVERLAY, w!("Always show overlay"));
    let f = if paused {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING
    };
    let _ = AppendMenuW(menu, f, ID_PAUSE, w!("Pause"));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    let _ = AppendMenuW(menu, MF_STRING, ID_EXIT, w!("Exit"));

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd); // required or the menu never closes on outside click
    let _ = TrackPopupMenu(menu, TPM_RIGHTBUTTON, pt.x, pt.y, Some(0), hwnd, None);
    let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(menu);
}

pub fn open_config() {
    if let Some(p) = CFG_PATH.get() {
        let _ = std::process::Command::new("notepad.exe").arg(p).spawn();
    }
}

pub unsafe extern "system" fn wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let tb = TASKBAR_MSG.load(Ordering::Relaxed);
    if tb != 0 && msg == tb {
        add_tray(hwnd); // explorer restarted
        return LRESULT(0);
    }
    match msg {
        WM_TRAY => {
            match lparam.0 as u32 {
                WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(hwnd),
                WM_LBUTTONDBLCLK => open_config(),
                _ => {}
            }
            LRESULT(0)
        }
        WM_OVERLAY => {
            overlay::on_overlay(hwnd, wparam.0 as u32);
            LRESULT(0)
        }
        WM_TIMER => {
            overlay::on_timer(hwnd, wparam.0);
            LRESULT(0)
        }
        WM_COMMAND => {
            match wparam.0 & 0xFFFF {
                ID_RELOAD => reload(),
                ID_OPEN => open_config(),
                ID_PAUSE => {
                    toggle_pause();
                }
                ID_OVERLAY => {
                    crate::toggle_always_overlay();
                }
                ID_EXIT => {
                    remove_tray(hwnd);
                    let _ = DestroyWindow(hwnd);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
