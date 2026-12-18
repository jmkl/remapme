//! Tray icon, its popup menu, and the hidden main window's message handler.
#![allow(unused_imports)]

use std::{
    collections::HashSet,
    ffi::c_void,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicUsize, Ordering},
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
pub const ID_TOGGLE_APP_ONLY: usize = 1006;

/// True while `TrackPopupMenu` is running. Command handlers must not run while
/// the menu's modal loop is active: reload can show a dialog, and a dialog
/// inside that loop leaves the tray menu stuck.
static MENU_OPEN: AtomicBool = AtomicBool::new(false);
/// A command that arrived while the menu was open; run after it closes.
static PENDING_CMD: AtomicUsize = AtomicUsize::new(0);
/// Serialises `Shell_NotifyIcon`: both the worker and the window thread tip.
static TRAY_LOCK: Mutex<()> = Mutex::new(());
/// Guards against a second reload starting while one is showing its warnings.
static RELOADING: AtomicBool = AtomicBool::new(false);

/// Clears [`RELOADING`] when the reload finishes, including on early returns.
struct ReloadGuard;
impl Drop for ReloadGuard {
    fn drop(&mut self) {
        RELOADING.store(false, Ordering::Release);
    }
}

/// Clears [`MENU_OPEN`] when `show_menu` leaves, even on an early return.
struct MenuGuard;
impl Drop for MenuGuard {
    fn drop(&mut self) {
        MENU_OPEN.store(false, Ordering::Release);
    }
}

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
    // Hosts that own the tray (remapme started with `.tray(false)`) never added
    // this icon. Skipping avoids a pointless Shell_NotifyIcon round-trip, which
    // can stall the calling thread — and on the window thread that is also the
    // keyboard-hook thread.
    if !TRAY_ENABLED.load(Ordering::Relaxed) {
        return;
    }
    // Touching the icon while its popup menu is open can wedge the shell's
    // menu. The tip is cosmetic, so skip it until the menu closes.
    if MENU_OPEN.load(Ordering::Relaxed) {
        return;
    }
    // Never wait for the worker's tip: a slow shell call must not block the
    // window thread (that would freeze the tray menu).
    let Ok(_guard) = TRAY_LOCK.try_lock() else {
        return;
    };
    let Some(hwnd) = tray_hwnd() else { return };
    let mut nid = base_nid(hwnd);
    nid.uFlags = NIF_TIP;
    fill_tip(&mut nid.szTip, text);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

pub unsafe fn add_tray(hwnd: HWND) {
    let _guard = TRAY_LOCK.lock();
    let mut nid = base_nid(hwnd);
    nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY;
    nid.hIcon = LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
    fill_tip(&mut nid.szTip, "Macropad remapper");
    let added = Shell_NotifyIconW(NIM_ADD, &nid).as_bool();
    TRAY_ENABLED.store(added, Ordering::Relaxed);
}

pub unsafe fn remove_tray(hwnd: HWND) {
    let _guard = TRAY_LOCK.lock();
    let nid = base_nid(hwnd);
    let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    TRAY_ENABLED.store(false, Ordering::Relaxed);
}

pub fn reload() {
    // Coalesce overlapping requests: a reload can be posted again while this
    // one is still reading the file, and the newest request would be redundant.
    if RELOADING.swap(true, Ordering::AcqRel) {
        return;
    }
    let _guard = ReloadGuard;
    let Some(path) = CFG_PATH.get() else { return };
    match crate::load_config(path) {
        Ok((c, warnings)) => {
            if let Ok(mut g) = RT.lock() {
                if let Some(rt) = g.as_mut() {
                    rt.cfg = Arc::new(c);
                    // Do NOT clear `held`: these keys were swallowed on key-down,
                    // so their key-up still has to be swallowed, and keeping them
                    // stops auto-repeat from treating a still-held key as a fresh
                    // press (which would reload the config in a tight loop).
                    rt.mo.clear();
                    rt.layers = 0;
                    rt.latch = 0;
                }
            }
            if warnings.is_empty() {
                tray_tip("Config reloaded");
            } else {
                tray_tip(&format!("Config reloaded ({} warnings)", warnings.len()));
                alert(&format!(
                    "Some settings or bindings were ignored:\n\n{}",
                    warnings.join("\n")
                ));
            }
            post_overlay(0);
        }
        Err(e) => alert(&e),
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

/// Flip `overlay_app_only` on the live config (a reload resets it to the
/// file's value) and return the new state. The overlay is republished so
/// an already-visible one rescopes at once.
pub fn toggle_app_only() -> bool {
    let on = {
        let Ok(mut g) = RT.lock() else {
            return false;
        };
        let Some(rt) = g.as_mut() else {
            return false;
        };
        let mut cfg = (*rt.cfg).clone();
        let on = !cfg.overlay_app_only;
        cfg.overlay_app_only = on;
        rt.cfg = Arc::new(cfg);
        on
    };
    tray_tip(if on {
        "Overlay: app keys only"
    } else {
        "Overlay: all keys"
    });
    post_overlay(0);
    on
}

pub unsafe fn show_menu(hwnd: HWND) {
    // Never open a second popup from inside the first menu's modal loop.
    if MENU_OPEN.swap(true, Ordering::AcqRel) {
        return;
    }
    let cmd;
    {
        let _guard = MenuGuard;
        let paused = RT
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|r| r.paused))
            .unwrap_or(false);
        let app_only = RT
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|r| r.cfg.overlay_app_only))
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
        let f = if app_only {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        let _ = AppendMenuW(menu, f, ID_TOGGLE_APP_ONLY, w!("Overlay: app keys only"));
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
        // Return the selected id instead of letting TrackPopupMenu send WM_COMMAND
        // while its modal loop is still running. A command handler that reloads the
        // config can show a dialog or block; doing that inside the menu loop leaves
        // the tray menu stuck. Post the command after the menu has closed.
        cmd = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        )
        .0 as usize;
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
    }
    // The menu loop is gone; a command that arrived while it was open (for
    // example a reload key pressed while the menu was up) can run now.
    let pending = PENDING_CMD.swap(0, Ordering::AcqRel);
    if pending != 0 {
        let _ = PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(pending), LPARAM(0));
    }
    if cmd != 0 {
        let _ = PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(cmd), LPARAM(0));
    }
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
            let id = wparam.0 & 0xFFFF;
            if MENU_OPEN.load(Ordering::Relaxed) {
                // Run it once TrackPopupMenu's modal loop has unwound.
                PENDING_CMD.store(id, Ordering::Release);
                return LRESULT(0);
            }
            match id {
                ID_RELOAD => reload(),
                ID_OPEN => open_config(),
                ID_PAUSE => {
                    toggle_pause();
                }
                ID_OVERLAY => {
                    crate::toggle_always_overlay();
                }
                ID_TOGGLE_APP_ONLY => {
                    toggle_app_only();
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
