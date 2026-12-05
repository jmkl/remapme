//! The macropad cheat-sheet: F13..F24 in a 4x3 grid plus three knobs
//! (Numpad1..9, one row per knob: ccw, press, cw).

use windows::Win32::{Foundation::RECT, Graphics::Gdi::*};

use crate::config::Config;

use super::{
    theme::{
        ACCENT, accent_index, drop_font, fill_background, mkfont, px, rgb, scale, text,
        text_quality,
    },
    view::View,
};

pub(crate) fn measure(cfg: &Config) -> (i32, i32) {
    (cfg.overlay_width, cfg.overlay_height)
}

pub(crate) unsafe fn paint(hdc: HDC, w: i32, h: i32, v: &View) {
    let s = scale();
    let p = |n: i32| px(n, s);

    fill_background(hdc, w, h, v.acrylic);
    let q = text_quality(v.acrylic, v.perpixel);

    SetBkMode(hdc, TRANSPARENT);
    let (ar, ag, ab) = ACCENT[accent_index(v.layer)];
    let accent = rgb(ar, ag, ab);
    let normal = rgb(236, 236, 240);
    let dim = rgb(80, 80, 80);

    let f_title = mkfont(p(18), 700, q, &v.font);
    let f_key = mkfont(p(18), 500, q, &v.font);
    let f_lbl = mkfont(p(20), 400, q, &v.font);
    let pen = CreatePen(PS_SOLID, p(1).max(1), rgb(86, 86, 98));
    let hot_br = CreateSolidBrush(rgb(46, 64, 108));
    let hot_obj: HGDIOBJ = hot_br.into();
    let null_obj = GetStockObject(NULL_BRUSH);

    let old_pen = SelectObject(hdc, pen.into());
    let old_br = SelectObject(hdc, null_obj);
    let old_font = SelectObject(hdc, f_title.into());

    // Header: app on the left, layer on the right.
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
        &crate::config::layer_name(v.layer).to_uppercase(),
        RECT {
            left: w - p(130),
            top: p(6),
            right: w - p(14),
            bottom: p(38),
        },
        DT_RIGHT | DT_VCENTER | DT_SINGLELINE,
    );

    // 4x3 key grid; columns share the space left of the fixed knob cluster.
    let (gx, gy) = (p(14), p(44));
    let knob_w = p(220);
    let cw = ((w - gx - p(16) - knob_w - p(14)) / 4).max(p(60));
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
        let hot = v.hot_vks.contains(&vk);
        SelectObject(hdc, if hot { hot_obj } else { null_obj });
        let _ = Rectangle(hdc, rc.left, rc.top, rc.right + 1, rc.bottom + 1);

        SelectObject(hdc, f_key.into());
        SetTextColor(hdc, dim);
        text(
            hdc,
            &format!("F{}", 13 + i),
            RECT {
                top: rc.top + p(6),
                bottom: rc.top + p(24),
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
                top: rc.top + p(28),
                right: rc.right - p(4),
                bottom: rc.bottom - p(4),
            },
            DT_CENTER | DT_WORDBREAK | DT_END_ELLIPSIS,
        );
    }

    // 3 knobs: [ccw label] (press) [cw label], anchored to the right edge.
    let kx = w - p(14) - knob_w;
    for r in 0..3usize {
        let top = gy + r as i32 * ch;
        let (cx, cy, rad) = (kx + p(110), top + ch / 2 - p(6), p(60));
        let base_vk = 0x61 + (r as u32) * 3;
        let hot_of = |c: u32| v.hot_vks.contains(&(base_vk + c));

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
    drop_font(f_title);
    drop_font(f_key);
    drop_font(f_lbl);
}
