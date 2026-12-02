//! The click-through acrylic cheat-sheet window.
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

use crate::{
    config::{BASE, Config, LAYER_NAMES, OverlayMode, OverlayPos},
    state::*,
};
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

const T_HIDE: usize = 1;
const T_HOT: usize = 2;
const SCALE: f32 = 130.0;//96.0;

// logical (96 dpi) overlay size; height is configurable via `overlay_height`
const OV_W: i32 = 664;
const OV_H: i32 = 274;

#[derive(Clone)]
struct View {
    exe: String,
    layer: usize,
    cells: [String; 12],     // F13..F24, row-major, 4 columns
    knobs: [[String; 3]; 3], // per row: ccw, press, cw  (Numpad1..9)
    hot: u32,                // vk that just fired
    mod1: u32,
    mod2: u32,
    m1: bool,
    m2: bool,
    acrylic: bool,
}

static VIEW: Mutex<Option<View>> = Mutex::new(None);

fn build_view(cfg: &Config, exe: Option<&str>, layer: usize, hot: u32, m1: bool, m2: bool) -> View {
    let label = |vk: u32| -> String {
        if vk == cfg.mod1 || vk == cfg.mod2 {
            return format!("MOD {}", if vk == cfg.mod1 { 1 } else { 2 });
        }
        cfg.lookup(exe, layer, vk)
            .map(|b| b.label.clone())
            .unwrap_or_default()
    };
    View {
        exe: exe.unwrap_or("default").to_string(),
        layer,
        cells: std::array::from_fn(|i| label(0x7C + i as u32)),
        knobs: std::array::from_fn(|r| std::array::from_fn(|c| label(0x61 + (r * 3 + c) as u32))),
        hot,
        mod1: cfg.mod1,
        mod2: cfg.mod2,
        m1,
        m2,
        acrylic: cfg.overlay_acrylic,
    }
}

fn scale() -> f32 {
    unsafe { GetDpiForSystem() as f32 / SCALE }
}

fn px(n: i32, s: f32) -> i32 {
    (n as f32 * s).round() as i32
}

#[repr(C)]
struct AccentPolicy {
    state: u32, // 0 = disabled, 3 = blur behind, 4 = acrylic blur behind
    flags: u32,
    color: u32, // AABBGGRR gradient/tint
    anim: u32,
}

#[repr(C)]
struct CompAttrData {
    attr: u32, // 19 = WCA_ACCENT_POLICY
    data: *mut c_void,
    size: usize,
}

type SetWindowCompositionAttributeFn = unsafe extern "system" fn(HWND, *mut CompAttrData) -> i32;

/// Undocumented but stable since Win10 1803; resolved at runtime because it's not in the import lib.
unsafe fn set_accent(hwnd: HWND, state: u32, tint: (u8, u8, u8), alpha: u8) {
    let Ok(m) = GetModuleHandleW(w!("user32.dll")) else {
        return;
    };
    let Some(f) = GetProcAddress(m, s!("SetWindowCompositionAttribute")) else {
        return;
    };
    let f: SetWindowCompositionAttributeFn = std::mem::transmute(f);
    let mut policy = AccentPolicy {
        state,
        flags: 2,
        color: ((alpha as u32) << 24)
            | ((tint.2 as u32) << 16)
            | ((tint.1 as u32) << 8)
            | tint.0 as u32,
        anim: 0,
    };
    let mut data = CompAttrData {
        attr: 19,
        data: &mut policy as *mut AccentPolicy as *mut c_void,
        size: std::mem::size_of::<AccentPolicy>(),
    };
    f(hwnd, &mut data);
}

/// Pixels of exactly this colour are see-through (colour key), so the acrylic shows there.
fn key_color() -> COLORREF {
    rgb(2, 2, 2)
}

unsafe fn show_overlay(ov: HWND, cfg: &Config) {
    let s = scale();
    let (w, h) = (px(OV_W, s), px(cfg.overlay_height, s));
    let mut wa = RECT::default();
    let _ = SystemParametersInfoW(
        SPI_GETWORKAREA,
        0,
        Some(&mut wa as *mut RECT as *mut c_void),
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
    );
    let m = px(20, s);
    let (x, y) = match cfg.overlay_pos {
        // raw screen coordinate, no margin, no clamping
        OverlayPos::Exact(x, y) => (x, y),
        p => {
            let x = match p {
                OverlayPos::TopLeft | OverlayPos::CenterLeft | OverlayPos::BottomLeft => {
                    wa.left + m
                }
                OverlayPos::TopRight | OverlayPos::CenterRight | OverlayPos::BottomRight => {
                    wa.right - w - m
                }
                _ => wa.left + (wa.right - wa.left - w) / 2,
            };
            let y = match p {
                OverlayPos::TopLeft | OverlayPos::TopCenter | OverlayPos::TopRight => wa.top + m,
                OverlayPos::BottomLeft | OverlayPos::BottomCenter | OverlayPos::BottomRight => {
                    wa.bottom - h - m
                }
                _ => wa.top + (wa.bottom - wa.top - h) / 2,
            };
            (x, y)
        }
    };
    if cfg.overlay_acrylic {
        let _ = SetLayeredWindowAttributes(ov, key_color(), 255, LWA_ALPHA | LWA_COLORKEY);
        set_accent(ov, 4, cfg.overlay_tint, cfg.overlay_opacity);
    } else {
        let _ = SetLayeredWindowAttributes(ov, COLORREF(0), cfg.overlay_opacity, LWA_ALPHA);
        set_accent(ov, 0, (0, 0, 0), 0);
    }
    let _ = SetWindowPos(
        ov,
        Some(HWND_TOPMOST),
        x,
        y,
        w,
        h,
        SWP_NOACTIVATE | SWP_SHOWWINDOW,
    );
    let r = px(14, s);
    let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, r, r);
    let _ = SetWindowRgn(ov, Some(rgn), false);
}

pub unsafe fn on_overlay(hwnd: HWND, fired: u32) {
    let Some(ov) = overlay_hwnd() else { return };
    let Some((cfg, m1, m2)) = snapshot() else {
        return;
    };
    let mode = if OVERLAY_FORCE.load(Ordering::Relaxed) {
        OverlayMode::Always
    } else {
        cfg.overlay
    };
    if mode == OverlayMode::Off {
        let _ = ShowWindow(ov, SW_HIDE);
        return;
    }
    let mods = m1 || m2;
    let visible = IsWindowVisible(ov).as_bool();
    let want_show =
        mode == OverlayMode::Always || mods || (mode == OverlayMode::Flash && fired != 0);
    if !want_show && !visible {
        return;
    }

    let exe = foreground_exe();
    let layer = (m1 as usize) | ((m2 as usize) << 1);
    if let Ok(mut g) = VIEW.lock() {
        *g = Some(build_view(&cfg, exe.as_deref(), layer, fired, m1, m2));
    }

    if want_show {
        show_overlay(ov, &cfg);
    }
    if mode == OverlayMode::Always || mods {
        let _ = KillTimer(Some(hwnd), T_HIDE);
    } else {
        SetTimer(Some(hwnd), T_HIDE, cfg.overlay_hide_ms.max(50), None);
    }
    if fired != 0 {
        SetTimer(Some(hwnd), T_HOT, 250, None);
    }
    let _ = InvalidateRect(Some(ov), None, false);
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

const ACCENT: [(u8, u8, u8); 4] = [
    (140, 140, 150),
    (90, 150, 255),
    (90, 210, 130),
    (255, 175, 70),
];

unsafe fn mkfont(h: i32, weight: i32, q: FONT_QUALITY) -> HFONT {
    CreateFontW(
        -h,
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        q,
        0,
        w!("Segoe UI"),
    )
}

unsafe fn text(hdc: HDC, s: &str, mut rc: RECT, flags: DRAW_TEXT_FORMAT) {
    if s.is_empty() {
        return;
    }
    let mut v: Vec<u16> = s.encode_utf16().collect();
    DrawTextW(hdc, &mut v, &mut rc, flags);
}

unsafe fn paint(hdc: HDC, w: i32, h: i32, view: Option<&View>) {
    let s = scale();
    let p = |n: i32| px(n, s);

    let acrylic = view.map(|v| v.acrylic).unwrap_or(false);
    let bg = CreateSolidBrush(if acrylic {
        key_color()
    } else {
        rgb(22, 22, 26)
    });
    FillRect(
        hdc,
        &RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        },
        bg,
    );
    let _ = DeleteObject(bg.into());
    let Some(v) = view else { return };
    // ClearType would fringe against the colour key, so use greyscale AA on acrylic
    let q = if v.acrylic {
        ANTIALIASED_QUALITY
    } else {
        CLEARTYPE_QUALITY
    };

    SetBkMode(hdc, TRANSPARENT);
    let (ar, ag, ab) = ACCENT[v.layer];
    let accent = rgb(ar, ag, ab);
    let normal = rgb(236, 236, 240);
    let dim = rgb(130, 130, 140);

    let f_title = mkfont(p(15), 700, q);
    let f_key = mkfont(p(11), 400, q);
    let f_lbl = mkfont(p(13), 600, q);
    let pen = CreatePen(PS_SOLID, p(1).max(1), rgb(86, 86, 98));
    let hot_br = CreateSolidBrush(rgb(46, 64, 108));
    let hot_obj: HGDIOBJ = hot_br.into();
    let null_obj = GetStockObject(NULL_BRUSH);

    let old_pen = SelectObject(hdc, pen.into());
    let old_br = SelectObject(hdc, null_obj);
    let old_font = SelectObject(hdc, f_title.into());

    // header: app on the left, layer on the right
    SetTextColor(hdc, normal);
    text(
        hdc,
        &v.exe,
        RECT {
            left: p(14),
            top: p(6),
            right: w - p(130),
            bottom: p(38),
        },
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
    );
    SetTextColor(hdc, accent);
    text(
        hdc,
        &LAYER_NAMES[v.layer].to_uppercase(),
        RECT {
            left: w - p(130),
            top: p(6),
            right: w - p(14),
            bottom: p(38),
        },
        DT_RIGHT | DT_VCENTER | DT_SINGLELINE,
    );

    // 4x3 key grid; rows share the space between the header and the bottom margin
    let (gx, gy, cw) = (p(14), p(44), p(100));
    let ch = ((h - gy - p(14)) / 3).max(p(48));
    for i in 0..12usize {
        let (r, c) = (i as i32 / 4, i as i32 % 4);
        let vk = 0x7C + i as u32;
        let rc = RECT {
            left: gx + c * cw,
            top: gy + r * ch,
            right: gx + (c + 1) * cw,
            bottom: gy + (r + 1) * ch,
        };
        let hot = vk == v.hot || (vk == v.mod1 && v.m1) || (vk == v.mod2 && v.m2);
        SelectObject(hdc, if hot { hot_obj } else { null_obj });
        let _ = Rectangle(hdc, rc.left, rc.top, rc.right + 1, rc.bottom + 1);

        SelectObject(hdc, f_key.into());
        SetTextColor(hdc, dim);
        text(
            hdc,
            &format!("F{}", 13 + i),
            RECT {
                top: rc.top + p(6),
                bottom: rc.top + p(22),
                ..rc
            },
            DT_CENTER | DT_SINGLELINE,
        );

        SelectObject(hdc, f_lbl.into());
        SetTextColor(hdc, if hot { accent } else { normal });
        text(
            hdc,
            &v.cells[i],
            RECT {
                left: rc.left + p(4),
                top: rc.top + p(26),
                right: rc.right - p(4),
                bottom: rc.bottom - p(4),
            },
            DT_CENTER | DT_WORDBREAK | DT_END_ELLIPSIS,
        );
    }

    // 3 knobs: [ccw label] (press) [cw label]
    let kx = gx + 4 * cw + p(16);
    for r in 0..3usize {
        let top = gy + r as i32 * ch;
        let (cx, cy, rad) = (kx + p(110), top + ch / 2 - p(6), p(27));
        let base_vk = 0x61 + (r as u32) * 3;
        let hot_of = |c: u32| v.hot == base_vk + c;

        SelectObject(hdc, if hot_of(1) { hot_obj } else { null_obj });
        let _ = Ellipse(hdc, cx - rad, cy - rad, cx + rad, cy + rad);

        SelectObject(hdc, f_lbl.into());
        SetTextColor(hdc, if hot_of(1) { accent } else { normal });
        text(
            hdc,
            &v.knobs[r][1],
            RECT {
                left: cx - rad + p(2),
                top: cy - rad,
                right: cx + rad - p(2),
                bottom: cy + rad,
            },
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );

        SelectObject(hdc, f_key.into());
        let side_y = RECT {
            left: 0,
            top: top + ch - p(34),
            right: 0,
            bottom: top + ch - p(6),
        };
        SetTextColor(hdc, if hot_of(0) { accent } else { dim });
        text(
            hdc,
            &v.knobs[r][0],
            RECT {
                left: kx,
                right: kx + p(76),
                ..side_y
            },
            DT_CENTER | DT_WORDBREAK | DT_END_ELLIPSIS,
        );
        SetTextColor(hdc, if hot_of(2) { accent } else { dim });
        text(
            hdc,
            &v.knobs[r][2],
            RECT {
                left: kx + p(144),
                right: kx + p(220),
                ..side_y
            },
            DT_CENTER | DT_WORDBREAK | DT_END_ELLIPSIS,
        );
    }

    SelectObject(hdc, old_font);
    SelectObject(hdc, old_br);
    SelectObject(hdc, old_pen);
    let _ = DeleteObject(pen.into());
    let _ = DeleteObject(hot_br.into());
    let _ = DeleteObject(f_title.into());
    let _ = DeleteObject(f_key.into());
    let _ = DeleteObject(f_lbl.into());
}

unsafe extern "system" fn overlay_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);

            // double-buffer so the overlay never flickers
            let mem = CreateCompatibleDC(Some(hdc));
            let bmp = CreateCompatibleBitmap(hdc, w, h);
            let old = SelectObject(mem, bmp.into());
            let view = VIEW.lock().ok().and_then(|g| g.clone());
            paint(mem, w, h, view.as_ref());
            let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub unsafe fn create_overlay(hinst: HINSTANCE) -> Result<HWND> {
    let class = w!("MacropadOverlayWnd");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(overlay_proc),
        hInstance: hinst,
        lpszClassName: class,
        ..Default::default()
    };
    RegisterClassW(&wc);
    // layered + transparent = click-through, topmost, never takes focus, no taskbar button
    CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        class,
        w!("Macropad overlay"),
        WS_POPUP,
        0,
        0,
        px(OV_W, scale()),
        px(OV_H, scale()),
        None,
        None,
        Some(hinst),
        None,
    )
}

pub unsafe fn on_timer(hwnd: HWND, id: usize) {
    match id {
        T_HIDE => {
            let _ = KillTimer(Some(hwnd), T_HIDE);
            let mods = snapshot().map(|(_, a, b)| a || b).unwrap_or(false);
            if !mods && !OVERLAY_FORCE.load(Ordering::Relaxed) {
                let always = snapshot()
                    .map(|(c, _, _)| c.overlay == OverlayMode::Always)
                    .unwrap_or(false);
                if !always {
                    if let Some(ov) = overlay_hwnd() {
                        let _ = ShowWindow(ov, SW_HIDE);
                    }
                }
            }
        }
        T_HOT => {
            let _ = KillTimer(Some(hwnd), T_HOT);
            if let Ok(mut g) = VIEW.lock() {
                if let Some(v) = g.as_mut() {
                    v.hot = 0;
                }
            }
            if let Some(ov) = overlay_hwnd() {
                let _ = InvalidateRect(Some(ov), None, false);
            }
        }
        _ => {}
    }
}

/// Tray menu "Always show overlay".
pub unsafe fn toggle_force(hwnd: HWND) {
    OVERLAY_FORCE.fetch_xor(true, Ordering::Relaxed);
    on_overlay(hwnd, 0);
}
