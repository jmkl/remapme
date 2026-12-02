#![windows_subsystem = "windows"]
// edition 2024 warns about every unsafe call inside `unsafe fn`; this is a Win32 shell, so silence it
#![allow(unsafe_op_in_unsafe_fn)]
#![allow(unused_imports)]

mod config;
mod menu;
mod overlay;
mod send;
mod state;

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

use config::{Action, BASE, Binding, LAYER_NAMES};
use state::*;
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

// ---------------------------------------------------------- hook / dispatch

fn dispatch(b: Arc<Binding>, exe: &Option<String>, layer: usize, vk: u32) {
    if let Some(tx) = TX.get() {
        let ctx = format!(
            "{} [{}]",
            exe.as_deref().unwrap_or("default"),
            LAYER_NAMES[layer]
        );
        let _ = tx.send(Job { binding: b, ctx });
    }
    post_overlay(vk);
}

/// Returns true if the key event must be swallowed.
fn handle(vk: u32, down: bool) -> bool {
    let Ok(mut guard) = RT.lock() else {
        return false;
    };
    let Some(rt) = guard.as_mut() else {
        return false;
    };
    if rt.paused {
        return false;
    }
    let cfg = rt.cfg.clone();
    let is1 = vk == cfg.mod1;
    let is2 = vk == cfg.mod2;

    // ---- key up
    if !down {
        if !rt.held.remove(&vk) {
            return false; // we never swallowed the down, let the up through
        }
        if is1 {
            rt.m1 = false;
        }
        if is2 {
            rt.m2 = false;
        }
        // mod keys never send anything on their own, however long they were held
        if is1 || is2 {
            post_overlay(0);
        }
        return true;
    }

    // ---- key down
    let repeat = rt.held.contains(&vk);

    if is1 || is2 {
        if !repeat {
            rt.held.insert(vk);
            if is1 {
                rt.m1 = true;
            } else {
                rt.m2 = true;
            }
            post_overlay(0);
        }
        return true;
    }

    let layer = (rt.m1 as usize) | ((rt.m2 as usize) << 1);
    let exe = foreground_exe();
    let Some(b) = cfg.lookup(exe.as_deref(), layer, vk) else {
        return false; // not bound here: pass the key through untouched
    };

    rt.held.insert(vk);
    if repeat && !b.repeat {
        return true;
    }
    dispatch(b, &exe, layer, vk);
    true
}

/// The numeric keypad reports VK_NUMPADn only while NumLock is on; with NumLock off the same
/// physical keys come through as End/Down/PgDn/Left/... (the navigation-cluster VKs).
/// The scan code is the same either way, and the real nav cluster is flagged "extended",
/// so: keypad scan code + not extended  =>  treat as VK_NUMPADn.
fn normalize_vk(vk: u32, scan: u32, flags: u32) -> u32 {
    if flags & LLKHF_EXTENDED.0 == 0 {
        let n = match scan {
            0x52 => 0,
            0x4F => 1,
            0x50 => 2,
            0x51 => 3,
            0x4B => 4,
            0x4C => 5,
            0x4D => 6,
            0x47 => 7,
            0x48 => 8,
            0x49 => 9,
            _ => return vk,
        };
        return 0x60 + n;
    }
    vk
}

unsafe extern "system" fn ll_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        if kb.flags.0 & LLKHF_INJECTED.0 == 0 {
            let msg = wparam.0 as u32;
            let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
            let up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
            let vk = normalize_vk(kb.vkCode, kb.scanCode, kb.flags.0);
            if (down || up) && handle(vk, down) {
                return LRESULT(1);
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    post_overlay(0); // foreground window changed
}

// ------------------------------------------------------------------- worker

fn worker(rx: mpsc::Receiver<Job>) {
    for job in rx {
        let b = &job.binding;
        menu::tray_tip(&format!("{} - {}", job.ctx, b.label));
        match &b.action {
            Action::None => {}
            Action::Send(steps) => send::send_steps(steps),
            Action::Sound(p) => send::play_sound(p),
            Action::Run(c) => send::run(c),
            Action::Reload => post_command(menu::ID_RELOAD),
            Action::TogglePause => post_command(menu::ID_PAUSE),
        }
    }
}

// --------------------------------------------------------------------- main

/// %USERPROFILE%\.config\remapme\config.toml, created from the bundled default on first run.
fn config_path() -> Option<PathBuf> {
    let user = std::env::var("USERPROFILE").ok()?;
    let dir = Path::new(&user).join(".config").join("remapme");
    if let Err(err) = std::fs::create_dir_all(&dir) {
        msgbox(&format!("Can't create {}: {err}", dir.display()));
        return None;
    }
    let file = dir.join("config.toml");
    if !file.exists() {
        if let Err(err) = std::fs::write(&file, include_str!("../config.toml")) {
            msgbox(&format!("Can't write {}: {err}", file.display()));
            return None;
        }
    }
    Some(file)
}

fn main() {
    let path = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .or_else(config_path)
        .unwrap_or_else(|| PathBuf::from("config.toml"));

    let cfg = match config::load(&path) {
        Ok(c) => c,
        Err(e) => {
            msgbox(&e);
            return;
        }
    };
    let _ = CFG_PATH.set(path);

    let (tx, rx) = mpsc::channel();
    let _ = TX.set(tx);
    thread::spawn(move || worker(rx));

    *RT.lock().unwrap() = Some(Runtime {
        cfg: Arc::new(cfg),
        m1: false,
        m2: false,
        held: HashSet::new(),
        paused: false,
    });

    if let Err(e) = unsafe { run() } {
        msgbox(&e.to_string());
    }
}

unsafe fn run() -> Result<()> {
    let _ = SetProcessDPIAware(); // crisp overlay text instead of bitmap-stretched
    let hinst: HINSTANCE = GetModuleHandleW(None)?.into();
    let class = w!("MacropadRemapperWnd");

    let wc = WNDCLASSW {
        lpfnWndProc: Some(menu::wndproc),
        hInstance: hinst,
        lpszClassName: class,
        ..Default::default()
    };
    RegisterClassW(&wc);

    // hidden top-level window (not message-only, so we get the TaskbarCreated broadcast)
    let hwnd = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        class,
        w!("Macropad"),
        WINDOW_STYLE(0),
        0,
        0,
        0,
        0,
        None,
        None,
        Some(hinst),
        None,
    )?;
    TRAY.store(hwnd.0 as isize, Ordering::Relaxed);
    TASKBAR_MSG.store(
        RegisterWindowMessageW(w!("TaskbarCreated")),
        Ordering::Relaxed,
    );
    menu::add_tray(hwnd);

    let ov = overlay::create_overlay(hinst)?;
    OVERLAY.store(ov.0 as isize, Ordering::Relaxed);
    post_overlay(0); // honours overlay = "always" on startup

    let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_proc), Some(hinst), 0)?;
    let fg_hook = SetWinEventHook(
        EVENT_SYSTEM_FOREGROUND,
        EVENT_SYSTEM_FOREGROUND,
        None,
        Some(win_event_proc),
        0,
        0,
        WINEVENT_OUTOFCONTEXT,
    );

    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }

    let _ = UnhookWinEvent(fg_hook);
    let _ = UnhookWindowsHookEx(hook);
    Ok(())
}
