//! The which-key style layout: a floating, rounded card with the active layer
//! and app in the header, then every key reachable in that layer.
//!
//! The window itself is see-through; only the card painted here is visible. The
//! card is bottom-aligned inside the window, so it stays pinned to its parent
//! and grows upwards as more keys become available.

use windows::Win32::{Foundation::RECT, Graphics::Gdi::*};

use super::{
    theme::{
        ACCENT, PANEL, accent_index, drop_font, fill_key, fill_round, mkfont, px, rgb, scale, text,
        text_quality,
    },
    view::{View, layer_title},
};

/// Transparent gap between the window edge and the visible card.
pub(crate) const FRAME: i32 = 8;
/// Corner radius of the card.
pub(crate) const RADIUS: i32 = 16;
const PAD: i32 = 14;
const HEADER_H: i32 = 34;
const ROW_H: i32 = 26;
const KEY_COL: i32 = 92;
const COLON_W: i32 = 16;

/// Size of the whole window in logical pixels: the card plus a transparent
/// frame. The card height follows the number of rows, so a bottom-aligned
/// window grows upwards as more keys become available.
pub(crate) fn measure(v: &View) -> (i32, i32) {
    let label_chars = v
        .rows
        .iter()
        .map(|r| r.label.chars().count())
        .max()
        .unwrap_or(0);
    let header_chars = layer_title(v.layer).chars().count() + v.exe.chars().count() + 4;
    let content = KEY_COL + COLON_W + (label_chars as i32) * 8;
    let header = (header_chars as i32) * 8;
    let card_w = (PAD * 2 + content.max(header)).clamp(300, 540);
    // Card height wraps the content exactly; the padding below is the card's
    // own top/bottom inset, and the content is bottom-anchored inside it.
    let card_h = PAD * 2 + HEADER_H + (v.rows.len() as i32) * ROW_H;
    (card_w + FRAME * 2, card_h + FRAME * 2)
}

/// The rounded card: it wraps to the content and sits on the bottom edge of
/// the window, so a fixed window size still leaves the card hugging its content.
pub(crate) fn card_rect(v: &View, w: i32, h: i32) -> RECT {
    let s = scale();
    let p = |n: i32| px(n, s);
    let content_h = p(HEADER_H) + (v.rows.len() as i32) * p(ROW_H);
    let card_bottom = h - p(FRAME);
    let card_top = card_bottom - (content_h + p(PAD) * 2);
    RECT {
        left: p(FRAME),
        top: card_top,
        right: w - p(FRAME),
        bottom: card_bottom,
    }
}

pub(crate) unsafe fn paint(hdc: HDC, w: i32, h: i32, v: &View) {
    let s = scale();
    let p = |n: i32| px(n, s);

    // The window is transparent; the rounded card is the only visible part.
    // The card wraps to the content and sits on the bottom edge of the window,
    // so a fixed window size still leaves the card hugging its content.
    fill_key(hdc, w, h);
    let card = card_rect(v, w, h);
    if !v.acrylic {
        fill_round(hdc, card, p(RADIUS), rgb(PANEL.0, PANEL.1, PANEL.2));
    }

    let q = text_quality(v.acrylic, v.perpixel);
    SetBkMode(hdc, TRANSPARENT);
    let (ar, ag, ab) = ACCENT[accent_index(v.layer)];
    let accent = rgb(ar, ag, ab);
    let normal = rgb(236, 236, 240);
    let dim = rgb(120, 120, 132);

    let f_title = mkfont(p(18), 700, q, &v.font);
    let f_key = mkfont(p(16), 600, q, &v.font);
    let f_lbl = mkfont(p(17), 400, q, &v.font);
    let hot_br = CreateSolidBrush(rgb(46, 64, 108));
    let line_br = CreateSolidBrush(rgb(70, 70, 82));

    let old_font = SelectObject(hdc, f_title.into());

    let content_left = card.left + p(PAD);
    let content_right = card.right - p(PAD);
    let content_top = card.top + p(PAD);
    let content_bottom = card.bottom - p(PAD);

    // The block sits on the bottom edge of the card, so rows push upwards.
    let content_h = p(HEADER_H) + (v.rows.len() as i32) * p(ROW_H);
    let inner_h = content_bottom - content_top;
    let start = if content_h <= inner_h {
        content_bottom - content_h
    } else {
        content_top
    };

    // Header: layer on the left, app on the right.
    let header_bottom = start + p(HEADER_H) - p(6);
    SetTextColor(hdc, accent);
    text(
        hdc,
        &layer_title(v.layer),
        RECT {
            left: content_left,
            top: start,
            right: card.left + (card.right - card.left) / 2 - p(4),
            bottom: header_bottom,
        },
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
    );
    SetTextColor(hdc, normal);
    text(
        hdc,
        &v.exe,
        RECT {
            left: card.left + (card.right - card.left) / 2,
            top: start,
            right: content_right,
            bottom: header_bottom,
        },
        DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
    );

    // Rule between the header and the rows.
    FillRect(
        hdc,
        &RECT {
            left: content_left,
            right: content_right,
            top: start + p(HEADER_H) - p(4),
            bottom: start + p(HEADER_H) - p(3),
        },
        line_br,
    );

    // Rows: key, a colon, then the description. Stop when the card is full.
    let mut y = start + p(HEADER_H);
    for row in &v.rows {
        if y + p(ROW_H) > content_bottom {
            break;
        }
        let hot = v.hot_vks.contains(&row.vk);
        if hot {
            FillRect(
                hdc,
                &RECT {
                    left: content_left - p(4),
                    right: content_right + p(4),
                    top: y - p(2),
                    bottom: y + p(ROW_H) - p(2),
                },
                hot_br,
            );
        }

        SelectObject(hdc, f_key.into());
        SetTextColor(hdc, if hot { accent } else { dim });
        text(
            hdc,
            &row.key,
            RECT {
                left: content_left,
                top: y,
                right: content_left + p(KEY_COL),
                bottom: y + p(ROW_H),
            },
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );

        SelectObject(hdc, f_key.into());
        SetTextColor(hdc, dim);
        text(
            hdc,
            ":",
            RECT {
                left: content_left + p(KEY_COL),
                top: y,
                right: content_left + p(KEY_COL + COLON_W),
                bottom: y + p(ROW_H),
            },
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );

        SelectObject(hdc, f_lbl.into());
        SetTextColor(hdc, if hot { accent } else { normal });
        text(
            hdc,
            &row.label,
            RECT {
                left: content_left + p(KEY_COL + COLON_W),
                top: y,
                right: content_right,
                bottom: y + p(ROW_H),
            },
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );

        y += p(ROW_H);
    }

    SelectObject(hdc, old_font);
    let _ = DeleteObject(hot_br.into());
    let _ = DeleteObject(line_br.into());
    drop_font(f_title);
    drop_font(f_key);
    drop_font(f_lbl);
}
