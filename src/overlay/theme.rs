//! Shared palette, fonts and GDI text helpers for the overlay layouts.

use windows::{
    Win32::{
        Foundation::{COLORREF, RECT},
        Graphics::Gdi::{
            ANTIALIASED_QUALITY, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW,
            CreateRoundRectRgn, CreateSolidBrush, DEFAULT_CHARSET, DRAW_TEXT_FORMAT, DeleteObject,
            DrawTextW, FONT_QUALITY, FillRect, FillRgn, HDC, HFONT, OUT_DEFAULT_PRECIS,
        },
        UI::HiDpi::GetDpiForSystem,
    },
    core::{HSTRING, w},
};

/// The config thinks in logical pixels. SCALE lets the whole overlay breathe
/// on top of that; the DPI factor is applied on top of it.
const SCALE: f32 = 140.0;

pub(crate) fn scale() -> f32 {
    unsafe { GetDpiForSystem() as f32 / SCALE }
}

pub(crate) fn px(n: i32, s: f32) -> i32 {
    (n as f32 * s).round() as i32
}

pub(crate) fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

pub(crate) const ACCENT: [(u8, u8, u8); 4] = [
    (140, 140, 150),
    (90, 150, 255),
    (90, 210, 130),
    (255, 175, 70),
];

/// Card colour used by the list layout when acrylic is off.
pub(crate) const PANEL: (u8, u8, u8) = (22, 22, 26);

/// Base is grey; the momentary layers cycle through the three accents.
pub(crate) fn accent_index(layer: u8) -> usize {
    if layer == 0 {
        0
    } else {
        1 + (layer as usize - 1) % 3
    }
}

/// Pixels of exactly this colour are see-through (colour key), so the acrylic
/// shows there.
pub(crate) fn key_color() -> COLORREF {
    rgb(2, 2, 2)
}

/// Text quality: ClearType would fringe badly once the destination surface
/// carries its own alpha channel (the per-pixel alpha path); greyscale
/// antialiasing is what the layered surface wants.
pub(crate) fn text_quality(acrylic: bool, perpixel: bool) -> FONT_QUALITY {
    if acrylic || perpixel {
        ANTIALIASED_QUALITY
    } else {
        CLEARTYPE_QUALITY
    }
}

pub(crate) unsafe fn mkfont(h: i32, weight: i32, q: FONT_QUALITY, font: &str) -> HFONT {
    let name = HSTRING::from(font);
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
        &name,
    )
}

pub(crate) unsafe fn text(hdc: HDC, s: &str, mut rc: RECT, flags: DRAW_TEXT_FORMAT) {
    if s.is_empty() {
        return;
    }
    let mut v: Vec<u16> = s.encode_utf16().collect();
    DrawTextW(hdc, &mut v, &mut rc, flags);
}

/// Paints the window background. Layouts draw on top of this.
pub(crate) unsafe fn fill_background(hdc: HDC, w: i32, h: i32, acrylic: bool) {
    fill_solid(
        hdc,
        RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        },
        if acrylic {
            key_color()
        } else {
            rgb(22, 22, 26)
        },
    );
}

/// Fills the whole window with the colour key, making it see-through.
pub(crate) unsafe fn fill_key(hdc: HDC, w: i32, h: i32) {
    fill_solid(
        hdc,
        RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        },
        key_color(),
    );
}

pub(crate) unsafe fn fill_solid(hdc: HDC, rc: RECT, color: COLORREF) {
    let br = CreateSolidBrush(color);
    FillRect(hdc, &rc, br);
    let _ = DeleteObject(br.into());
}

/// Fills a rounded rectangle without a border. GDI's `RoundRect` always draws
/// its outline, so the shape is built as a region instead.
pub(crate) unsafe fn fill_round(hdc: HDC, rc: RECT, radius: i32, color: COLORREF) {
    let rgn = CreateRoundRectRgn(rc.left, rc.top, rc.right + 1, rc.bottom + 1, radius, radius);
    let br = CreateSolidBrush(color);
    let _ = FillRgn(hdc, rgn, br);
    let _ = DeleteObject(br.into());
    let _ = DeleteObject(rgn.into());
}

/// Frees a font once a paint pass is done.
pub(crate) unsafe fn drop_font(font: HFONT) {
    let _ = DeleteObject(font.into());
}
