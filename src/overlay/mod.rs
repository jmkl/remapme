//! The click-through acrylic cheat-sheet window.
//!
//! The window itself only owns the animation and the show/hide lifecycle; the
//! two layouts live in [`macropad`] and [`list`], and [`view`] resolves the
//! config into strings they can paint.

mod list;
mod macropad;
mod theme;
pub(crate) mod view;

use std::{
    ffi::c_void,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use crate::{
    config::{Config, OverlayLayout, OverlayMode},
    state::*,
};
use windows::{
    Win32::{
        Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM},
        Graphics::Gdi::*,
        System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
        UI::WindowsAndMessaging::*,
    },
    core::{Result, s, w},
};

use theme::{px, rgb, scale};

const T_HIDE: usize = 1;
const T_HOT: usize = 2;
const T_ANIM: usize = 3;

// slide-in/out animation: the overlay rises from below and overshoots its resting spot
const ANIM_FRAME_MS: u32 = 8;
const SHOW_SECS: f32 = 0.22;
const HIDE_SECS: f32 = 0.16;
const SLIDE: i32 = 56; // logical px of travel below the resting position

struct Anim {
    x: i32,
    w: i32,
    h: i32,
    from: i32,
    to: i32,
    hide: bool,
    start: Instant,
    dur: f32,
}

static ANIM: Mutex<Option<Anim>> = Mutex::new(None);
static VIEW: Mutex<Option<view::View>> = Mutex::new(None);

/// Host callback receiving view snapshots for host-rendered overlays
/// (see `Builder::on_overlay_view`). `Some(view)` = show this view,
/// `None` = hide. Fired from the same refresh path that paints the
/// built-in window, whether or not that window exists.
static VIEW_CB: OnceLock<Arc<dyn Fn(Option<view::View>) + Send + Sync>> = OnceLock::new();
static CB_SHOWN: AtomicBool = AtomicBool::new(false);

pub fn set_view_callback(cb: Arc<dyn Fn(Option<view::View>) + Send + Sync>) {
    let _ = VIEW_CB.set(cb);
}

fn publish_shown(view: &view::View) {
    if let Some(cb) = VIEW_CB.get() {
        CB_SHOWN.store(true, Ordering::Relaxed);
        cb(Some(view.clone()));
    }
}

fn publish_hidden() {
    if CB_SHOWN.swap(false, Ordering::Relaxed) {
        if let Some(cb) = VIEW_CB.get() {
            cb(None);
        }
    }
}

/// Overshoots past 1 before settling on it -> the window rises above its target, then drops back.
fn ease_out_back(t: f32) -> f32 {
    const C1: f32 = 1.70158;
    const C3: f32 = C1 + 1.0;
    let p = t - 1.0;
    1.0 + C3 * p * p * p + C1 * p * p
}

/// Dips slightly below 0 first (anticipation), then accelerates -> falls away from its target.
fn ease_in_back(t: f32) -> f32 {
    const C1: f32 = 1.70158;
    const C3: f32 = C1 + 1.0;
    C3 * t * t * t - C1 * t * t
}

// Initial size before the first show; the real size is measured from the view.
const OV_W: i32 = 664;
const OV_H: i32 = 274;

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

/// Monitor and work area of the foreground window. This is the "parent" the
/// overlay aligns itself to, so it follows the active app across monitors
/// instead of always using the primary screen.
unsafe fn monitor_areas() -> (RECT, RECT) {
    let mon = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTONEAREST);
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !mon.0.is_null() && GetMonitorInfoW(mon, &mut info).as_bool() {
        return (info.rcMonitor, info.rcWork);
    }

    let mut wa = RECT::default();
    let _ = SystemParametersInfoW(
        SPI_GETWORKAREA,
        0,
        Some(&mut wa as *mut RECT as *mut c_void),
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
    );
    (wa, wa)
}

fn logical_size(cfg: &Config, view: Option<&view::View>) -> (i32, i32) {
    match view {
        Some(v) => match v.layout {
            OverlayLayout::Macropad => macropad::measure(cfg),
            OverlayLayout::List => {
                // A fixed list size (from `list_overlay_size = [w, h]`) wins; a
                // non-positive pair keeps the content-measured behaviour.
                if cfg.list_overlay_size.0 > 0 && cfg.list_overlay_size.1 > 0 {
                    cfg.list_overlay_size
                } else {
                    list::measure(v)
                }
            }
        },
        None => (cfg.overlay_width, cfg.overlay_height),
    }
}

/// Resting position and size of the overlay in physical pixels. The size is
/// measured from the layout; the position comes from the config.
pub(crate) unsafe fn target_geom(cfg: &Config, view: Option<&view::View>) -> (i32, i32, i32, i32) {
    let s = scale();
    let (lw, lh) = logical_size(cfg, view);
    let (monitor, wa) = monitor_areas();
    let margin = px(20, s);

    let mut w = px(lw, s);
    let mut h = px(lh, s);
    let max_w = (wa.right - wa.left - margin * 2).max(px(160, s));
    let max_h = (wa.bottom - wa.top - margin * 2).max(px(100, s));
    w = w.min(max_w);
    h = h.min(max_h);

    let (x, y) = match cfg.overlay_align {
        crate::config::OverlayAlign::BottomLeft => (wa.left + margin, wa.bottom - h - margin),
        crate::config::OverlayAlign::BottomRight => (wa.right - w - margin, wa.bottom - h - margin),
        // Physical pixels relative to the active monitor's top-left. No margin
        // and no clamping, so an exact value lands exactly where it says.
        crate::config::OverlayAlign::Exact(x, y) => (monitor.left + x, monitor.top + y),
    };
    (x, y, w, h)
}

/// Turns a painted 32-bpp BGRA buffer into a premultiplied-alpha surface:
/// panel-colour pixels get `opacity`, colour-key pixels become transparent,
/// and everything else (text, highlights, borders) stays fully opaque.
fn apply_alpha(px: &mut [u8], opacity: u8) {
    let (pr, pg, pb) = theme::PANEL;
    let a = opacity as u32;
    let n = px.len() / 4;
    for i in 0..n {
        let o = i * 4;
        let (b, g, r) = (px[o], px[o + 1], px[o + 2]);
        if r == pr && g == pg && b == pb {
            // card background: translucency + premultiplied colour
            px[o + 3] = opacity;
            px[o] = (b as u32 * a / 255) as u8;
            px[o + 1] = (g as u32 * a / 255) as u8;
            px[o + 2] = (r as u32 * a / 255) as u8;
        } else if r == 2 && g == 2 && b == 2 {
            // colour key = outside the card
            px[o] = 0;
            px[o + 1] = 0;
            px[o + 2] = 0;
            px[o + 3] = 0;
        } else {
            px[o + 3] = 255;
        }
    }
}

/// Paints the overlay into a 32-bpp top-down DIB and presents it with
/// `UpdateLayeredWindow`, so the card background can have its own alpha while
/// text stays fully opaque.
unsafe fn paint_layered(hwnd: HWND, hdc: HDC, w: i32, h: i32, v: &view::View) -> bool {
    if w <= 0 || h <= 0 {
        return false;
    }
    let mut bi = BITMAPINFO::default();
    bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bi.bmiHeader.biWidth = w;
    bi.bmiHeader.biHeight = -h; // top-down, so rows match screen order
    bi.bmiHeader.biPlanes = 1;
    bi.bmiHeader.biBitCount = 32;
    bi.bmiHeader.biCompression = BI_RGB.0;
    bi.bmiHeader.biSizeImage = (w as u32) * (h as u32) * 4; // BGRA, no compression

    let mut bits: *mut c_void = std::ptr::null_mut();
    let Ok(bmp) = CreateDIBSection(Some(hdc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) else {
        return false;
    };
    let mem = CreateCompatibleDC(Some(hdc));
    let old = SelectObject(mem, bmp.into());

    match v.layout {
        OverlayLayout::Macropad => macropad::paint(mem, w, h, v),
        OverlayLayout::List => list::paint(mem, w, h, v),
    }

    if !bits.is_null() {
        let px = std::slice::from_raw_parts_mut(bits as *mut u8, (w as usize) * (h as usize) * 4);
        apply_alpha(px, v.opacity);
    }

    let mut rc = RECT::default();
    let _ = GetWindowRect(hwnd, &mut rc);
    let dst = POINT {
        x: rc.left,
        y: rc.top,
    };
    let size = SIZE { cx: w, cy: h };
    let src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let ok = UpdateLayeredWindow(
        hwnd,
        Some(hdc),
        Some(&dst),
        Some(&size),
        Some(mem),
        Some(&src),
        COLORREF(0),
        Some(&blend),
        ULW_ALPHA,
    )
    .is_ok();

    SelectObject(mem, old);
    let _ = DeleteObject(bmp.into());
    let _ = DeleteDC(mem);
    ok
}

unsafe fn cancel_anim(hwnd: HWND) {
    if let Ok(mut g) = ANIM.lock() {
        *g = None;
    }
    let _ = KillTimer(Some(hwnd), T_ANIM);
}

unsafe fn start_anim(hwnd: HWND, anim: Anim) {
    if let Ok(mut g) = ANIM.lock() {
        *g = Some(anim);
    }
    SetTimer(Some(hwnd), T_ANIM, ANIM_FRAME_MS, None);
}

/// Which layered presentation the window is using: keying + global alpha via
/// `SetLayeredWindowAttributes`, or per-pixel alpha via `UpdateLayeredWindow`.
static LAYERED_PERPIXEL: AtomicBool = AtomicBool::new(false);

unsafe fn set_layered_mode(ov: HWND, cfg: &Config, perpixel: bool) {
    if LAYERED_PERPIXEL.load(Ordering::Relaxed) != perpixel {
        // The two layered APIs are mutually exclusive, so reset the layered
        // style when the config switches between them.
        let ex = GetWindowLongPtrW(ov, GWL_EXSTYLE);
        let _ = SetWindowLongPtrW(ov, GWL_EXSTYLE, ex & !(WS_EX_LAYERED.0 as isize));
        let _ = SetWindowLongPtrW(ov, GWL_EXSTYLE, ex);
        LAYERED_PERPIXEL.store(perpixel, Ordering::Relaxed);
    }
    if perpixel {
        // Per-pixel alpha comes from the 32-bpp DIB handed to
        // UpdateLayeredWindow in WM_PAINT; no global alpha or key is applied.
        set_accent(ov, 0, (0, 0, 0), 0);
        return;
    }
    if cfg.overlay_acrylic {
        let _ = SetLayeredWindowAttributes(ov, theme::key_color(), 255, LWA_ALPHA | LWA_COLORKEY);
        set_accent(ov, 4, cfg.overlay_tint, cfg.overlay_opacity);
    } else {
        // The macropad is opaque by design, but still takes the global alpha
        // path so `overlay_opacity` can dim it.
        let _ = SetLayeredWindowAttributes(ov, COLORREF(0), cfg.overlay_opacity, LWA_ALPHA);
        set_accent(ov, 0, (0, 0, 0), 0);
    }
}

unsafe fn show_overlay(hwnd: HWND, ov: HWND, cfg: &Config, view: &view::View) {
    let (x, y, w, h) = target_geom(cfg, Some(view));
    let is_list = view.layout == OverlayLayout::List;
    // Acrylic keys the window and lets DWM blur the desktop behind it. The
    // non-acrylic list instead paints a per-pixel alpha DIB, so only the card
    // background is translucent and the text stays fully opaque.
    let perpixel = !cfg.overlay_acrylic && is_list;
    set_layered_mode(ov, cfg, perpixel);
    let visible = IsWindowVisible(ov).as_bool();
    // Some(true) = hiding, Some(false) = showing
    let anim = ANIM.lock().ok().and_then(|g| g.as_ref().map(|a| a.hide));
    if visible && anim.is_none() {
        // already parked at the resting spot (or was just moved there)
        let _ = SetWindowPos(
            ov,
            Some(HWND_TOPMOST),
            x,
            y,
            w,
            h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    } else if visible && anim == Some(false) {
        // already sliding in; let it finish instead of restarting on every refresh
    } else {
        // hidden -> rise from below; mid-animation (e.g. still hiding) -> continue from here
        let from = if visible {
            let mut rc = RECT::default();
            if GetWindowRect(ov, &mut rc).is_ok() {
                rc.top
            } else {
                y + px(SLIDE, scale())
            }
        } else {
            y + px(SLIDE, scale())
        };
        start_anim(
            hwnd,
            Anim {
                x,
                w,
                h,
                from,
                to: y,
                hide: false,
                start: Instant::now(),
                dur: SHOW_SECS,
            },
        );
        let _ = SetWindowPos(
            ov,
            Some(HWND_TOPMOST),
            x,
            from,
            w,
            h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
    let s = scale();
    if !is_list || cfg.overlay_acrylic {
        // Clip to the rounded card (list, acrylic) or the whole window (macropad).
        // The non-acrylic list does not clip: the per-pixel alpha surface makes
        // the frame itself transparent.
        let (left, top, right, bottom, radius) = if is_list {
            // Clip to the rounded card: wraps to the content, bottom-aligned.
            let c = list::card_rect(view, w, h);
            (c.left, c.top, c.right, c.bottom, px(list::RADIUS, s))
        } else {
            (0, 0, w, h, px(14, s))
        };
        let rgn = CreateRoundRectRgn(left, top, right + 1, bottom + 1, radius, radius);
        let _ = SetWindowRgn(ov, Some(rgn), false);
    } else {
        // The per-pixel alpha surface handles the frame itself, so the window
        // needs no region at all.
        let _ = SetWindowRgn(ov, None, false);
    }
}

/// Slide down past the resting spot, then hide when the animation finishes.
unsafe fn hide_overlay(hwnd: HWND, ov: HWND, cfg: &Config) {
    if !IsWindowVisible(ov).as_bool()
        || ANIM.lock().ok().and_then(|g| g.as_ref().map(|a| a.hide)) == Some(true)
    {
        return;
    }
    let view = VIEW.lock().ok().and_then(|g| g.clone());
    let (x, y, w, h) = target_geom(cfg, view.as_ref());
    let mut rc = RECT::default();
    let from = if GetWindowRect(ov, &mut rc).is_ok() {
        rc.top
    } else {
        y
    };
    start_anim(
        hwnd,
        Anim {
            x,
            w,
            h,
            from,
            to: y + px(SLIDE, scale()),
            hide: true,
            start: Instant::now(),
            dur: HIDE_SECS,
        },
    );
}

/// One animation frame; hides the window when a hide animation reaches its end.
unsafe fn anim_step(hwnd: HWND) {
    let Some(ov) = overlay_hwnd() else {
        cancel_anim(hwnd);
        return;
    };
    // copy the frame out and drop the lock before touching window APIs
    let frame = {
        let Ok(mut g) = ANIM.lock() else { return };
        let Some(a) = g.as_mut() else {
            let _ = KillTimer(Some(hwnd), T_ANIM);
            return;
        };
        let t = (a.start.elapsed().as_secs_f32() / a.dur).min(1.0);
        let k = if a.hide {
            ease_in_back(t)
        } else {
            ease_out_back(t)
        };
        let y = a.from + ((a.to - a.from) as f32 * k).round() as i32;
        (a.x, y, a.w, a.h, a.hide, t >= 1.0)
    };
    let _ = SetWindowPos(
        ov,
        Some(HWND_TOPMOST),
        frame.0,
        frame.1,
        frame.2,
        frame.3,
        SWP_NOACTIVATE,
    );
    if frame.5 {
        if frame.4 {
            let _ = ShowWindow(ov, SW_HIDE);
        }
        if let Ok(mut g) = ANIM.lock() {
            *g = None;
        }
        let _ = KillTimer(Some(hwnd), T_ANIM);
    }
}

pub unsafe fn on_overlay(hwnd: HWND, fired: u32) {
    let Some((cfg, layers, held)) = snapshot() else {
        return;
    };
    let mode = if OVERLAY_FORCE.load(Ordering::Relaxed) {
        OverlayMode::Always
    } else {
        cfg.overlay
    };
    let ov = overlay_hwnd();
    if mode == OverlayMode::Off {
        cancel_anim(hwnd);
        if let Some(ov) = ov {
            let _ = ShowWindow(ov, SW_HIDE);
        }
        publish_hidden();
        return;
    }
    // Held or latched: either way a layer is active. Only a physically held MO
    // key pins the overlay open; a latched layer just flashes with each action
    // and then hides again.
    let active = layers != 0;
    // "Visible" must include the published snapshot state: hosts that
    // render `OverlayView` themselves have no GDI window (`ov` is
    // None), and without this the release refresh below publishes
    // hidden instantly instead of letting T_HIDE expire after
    // `overlay_hide_ms`.
    let visible = ov.map(|h| IsWindowVisible(h).as_bool()).unwrap_or(false)
        || CB_SHOWN.load(Ordering::Relaxed);
    let want_show =
        mode == OverlayMode::Always || active || (mode == OverlayMode::Flash && fired != 0);
    if !want_show && !visible {
        publish_hidden();
        return;
    }

    let exe = foreground_exe();
    let view = view::build_view(&cfg, exe.as_deref(), layers, fired);
    if let Ok(mut g) = VIEW.lock() {
        *g = Some(view.clone());
    }
    publish_shown(&view);

    if mode == OverlayMode::Always || held {
        let _ = KillTimer(Some(hwnd), T_HIDE);
    } else {
        SetTimer(Some(hwnd), T_HIDE, cfg.overlay_hide_ms.max(50), None);
    }
    if fired != 0 {
        SetTimer(Some(hwnd), T_HOT, 250, None);
    }
    if let Some(ov) = ov {
        if want_show {
            show_overlay(hwnd, ov, &cfg, &view);
        }
        let _ = InvalidateRect(Some(ov), None, false);
    }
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
            let view = VIEW.lock().ok().and_then(|g| g.clone());

            let perpixel = view.as_ref().is_some_and(|v| v.perpixel);

            if perpixel {
                // Non-acrylic list: paint a 32-bpp DIB with per-pixel alpha and
                // hand it to UpdateLayeredWindow, so only the card is translucent.
                if let Some(v) = view.as_ref() {
                    paint_layered(hwnd, hdc, w, h, v);
                }
            } else {
                // Acrylic (or no view yet): colour-keyed double buffer.
                let mem = CreateCompatibleDC(Some(hdc));
                let bmp = CreateCompatibleBitmap(hdc, w, h);
                let old = SelectObject(mem, bmp.into());
                match view.as_ref() {
                    Some(v) => match v.layout {
                        OverlayLayout::Macropad => macropad::paint(mem, w, h, v),
                        OverlayLayout::List => list::paint(mem, w, h, v),
                    },
                    None => theme::fill_background(mem, w, h, false),
                }
                let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
                SelectObject(mem, old);
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(mem);
            }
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
            // A latched layer does not keep the overlay up; only a mod key
            // that is still physically held does.
            if let Some((cfg, _, held)) = snapshot() {
                if !held
                    && !OVERLAY_FORCE.load(Ordering::Relaxed)
                    && cfg.overlay != OverlayMode::Always
                {
                    publish_hidden();
                    if let Some(ov) = overlay_hwnd() {
                        hide_overlay(hwnd, ov, &cfg);
                    }
                }
            }
        }
        T_ANIM => anim_step(hwnd),
        T_HOT => {
            let _ = KillTimer(Some(hwnd), T_HOT);
            let refreshed = if let Ok(mut g) = VIEW.lock() {
                if let Some(v) = g.as_mut() {
                    v.hot = 0;
                }
                g.clone()
            } else {
                None
            };
            if let Some(v) = refreshed {
                if CB_SHOWN.load(Ordering::Relaxed) {
                    publish_shown(&v);
                }
            }
            if let Some(ov) = overlay_hwnd() {
                let _ = InvalidateRect(Some(ov), None, false);
            }
        }
        _ => {}
    }
}

/// Tray menu "Always show overlay". The state changes synchronously; painting
/// stays on the window thread so hosts can call this from their own UI thread.
pub fn toggle_force() -> bool {
    let forced = !OVERLAY_FORCE.fetch_xor(true, Ordering::Relaxed);
    post_overlay(0);
    forced
}

#[cfg(test)]
mod tests {
    use super::apply_alpha;
    use crate::overlay::theme::PANEL;

    #[test]
    fn alpha_keeps_text_opaque_and_card_translucent() {
        let (pr, pg, pb) = PANEL;
        // BGRA: panel, text, colour key
        let mut px = vec![
            pb, pg, pr, 0, // card background
            240, 236, 236, 0, // text (236,236,240)
            2, 2, 2, 0, // colour key
        ];
        apply_alpha(&mut px, 128);

        assert_eq!(px[3], 128);
        assert_eq!(px[0], (pb as u32 * 128 / 255) as u8);
        assert_eq!(px[1], (pg as u32 * 128 / 255) as u8);
        assert_eq!(px[2], (pr as u32 * 128 / 255) as u8);

        assert_eq!(px[7], 255); // text stays opaque
        assert_eq!(px[11], 0); // key becomes transparent
    }

    #[test]
    #[ignore]
    fn probe_render_alpha() {
        use super::*;
        use crate::overlay::view::Row;
        use std::ffi::c_void;

        let labels = [
            "Vol -", "Mute", "Vol +", "Prev App", "Mute", "Next App", "Vol -", "Mute", "Vol +",
        ];
        let v = view::View {
            exe: "explorer.exe".into(),
            layer: 1,
            layout: OverlayLayout::List,
            cells: Default::default(),
            knobs: Default::default(),
            rows: (0..9)
                .map(|i| Row {
                    key: format!("Numpad{}", i + 1),
                    label: labels[i].into(),
                    vk: 0x61 + i as u32,
                })
                .collect(),
            hot: 0,
            hot_vks: Default::default(),
            acrylic: false,
            perpixel: true,
            opacity: 180,
            font: "Segoe UI".into(),
        };
        let (lw, lh) = list::measure(&v);
        let s = scale();
        let (w, h) = (px(lw, s), px(lh, s));
        unsafe {
            let screen = GetDC(None);
            let mut bi = BITMAPINFO::default();
            bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            bi.bmiHeader.biWidth = w;
            bi.bmiHeader.biHeight = -h;
            bi.bmiHeader.biPlanes = 1;
            bi.bmiHeader.biBitCount = 32;
            bi.bmiHeader.biCompression = BI_RGB.0;
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bmp =
                CreateDIBSection(Some(screen), &bi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            let mem = CreateCompatibleDC(Some(screen));
            let old = SelectObject(mem, bmp.into());
            list::paint(mem, w, h, &v);
            let px =
                std::slice::from_raw_parts_mut(bits as *mut u8, (w as usize) * (h as usize) * 4);
            apply_alpha(px, v.opacity);

            let mut out = vec![0u8; 18];
            out[2] = 2; // uncompressed true-colour
            out[12..14].copy_from_slice(&(w as u16).to_le_bytes());
            out[14..16].copy_from_slice(&(h as u16).to_le_bytes());
            out[16] = 32;
            out[17] = 0x28; // top-left origin, 8 alpha bits
            out.extend_from_slice(px);
            std::fs::write(
                r"C:\Users\jmkl\AppData\Local\Temp\opencode\list-alpha.tga",
                &out,
            )
            .unwrap();

            SelectObject(mem, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem);
            let _ = ReleaseDC(None, screen);
        }
    }
}
