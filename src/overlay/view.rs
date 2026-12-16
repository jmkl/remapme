//! The data both overlay layouts render.
//!
//! `build_view` resolves the active profile/layer once, so painting only has
//! to draw strings. The macropad layout gets its fixed 4x3 + knob grid; the
//! list layout gets every key that is currently reachable through the config.

use std::collections::{BTreeSet, HashSet};

use crate::{
    config::{Action, Binding, Config, OverlayLayout},
    send,
    state::*,
};

/// One `key : description` line in the list layout.
#[derive(Clone)]
pub struct Row {
    pub key: String,
    pub label: String,
    pub vk: u32,
}

#[derive(Clone)]
pub struct View {
    pub exe: String,
    pub layer: u8,
    pub layout: OverlayLayout,
    /// True when this surface is painted with per-pixel alpha
    /// (`UpdateLayeredWindow`): the non-acrylic list card.
    pub perpixel: bool,
    /// F13..F24, row-major, 4 columns.
    pub cells: [String; 12],
    /// Per knob row: ccw, press, cw (Numpad1..9).
    pub knobs: [[String; 3]; 3],
    /// Every bound key in the active layer, sorted for the list layout.
    pub rows: Vec<Row>,
    /// VK that just fired.
    pub hot: u32,
    /// Keys to highlight: the one that just fired, plus open MO keys.
    pub hot_vks: HashSet<u32>,
    pub acrylic: bool,
    /// Background opacity for the non-acrylic per-pixel alpha path.
    pub opacity: u8,
    /// GDI font family for the overlay text.
    pub font: String,
}

/// The vks the macropad draws: F13..F24 then Numpad1..9.
fn macropad_vks() -> impl Iterator<Item = u32> {
    (0x7C..=0x87u32).chain(0x61..=0x69u32)
}

fn is_mo(b: &Binding) -> Option<u8> {
    match &b.action {
        Action::Mo(n) => Some(*n),
        _ => None,
    }
}

fn label(cfg: &Config, exe: Option<&str>, layers: u16, vk: u32) -> String {
    if let Some(n) = cfg.mo_keys.get(&vk) {
        return format!("MO {n}");
    }
    match cfg.lookup(exe, layers, vk) {
        Some(b) => is_mo(&b).map(|n| format!("MO {n}")).unwrap_or_else(|| {
            if b.label.is_empty() {
                describe(&b.action)
            } else {
                b.label.clone()
            }
        }),
        None => String::new(),
    }
}

/// A short fallback for bindings without an explicit `Label|`.
fn describe(action: &Action) -> String {
    match action {
        Action::None => String::new(),
        Action::Send(_) => String::new(),
        Action::Sound(p) => p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        Action::Run(c) => c.clone(),
        Action::UserEvent { name, payload } => {
            let empty = matches!(payload, crate::config::Value::Null)
                || matches!(payload, crate::config::Value::Str(s) if s.is_empty())
                || matches!(payload, crate::config::Value::Object(o) if o.is_empty())
                || matches!(payload, crate::config::Value::Vec(v) if v.is_empty());
            if empty {
                name.clone()
            } else {
                format!("{name}: {payload}")
            }
        }
        Action::Mo(n) => format!("MO {n}"),
        Action::CycleLayer => "Cycle layer".into(),
        Action::SetLayer(n) => {
            if *n == 0 {
                "Base layer".into()
            } else {
                format!("Layer {n}")
            }
        }
        Action::Reload => "Reload config".into(),
        Action::TogglePause => "Pause".into(),
    }
}

/// All vks that appear anywhere in the current app profile or `[default]`.
/// `cfg.lookup` then filters them down to the active layer chain.
fn candidate_vks(cfg: &Config, exe: Option<&str>) -> BTreeSet<u32> {
    let mut vks = BTreeSet::new();
    let profiles = [
        exe.and_then(|e| cfg.profiles.get(e)),
        cfg.profiles.get("default"),
    ];
    for profile in profiles.into_iter().flatten() {
        for layer in &profile.layers {
            vks.extend(layer.keys().copied());
        }
    }
    vks.extend(cfg.mo_keys.keys().copied());
    vks
}

fn rows(cfg: &Config, exe: Option<&str>, layers: u16) -> Vec<Row> {
    let mut rows: Vec<Row> = candidate_vks(cfg, exe)
        .into_iter()
        .filter_map(|vk| {
            let bound = cfg.lookup(exe, layers, vk).is_some();
            let mo = cfg.mo_keys.contains_key(&vk);
            if !bound && !mo {
                return None;
            }
            let label = label(cfg, exe, layers, vk);
            Some(Row {
                key: send::vk_name(vk as u16),
                label,
                vk,
            })
        })
        .collect();
    rows.sort_by_key(|r| (key_group(r.vk), r.vk));
    rows
}

/// Macropad keys first, then the rest of the keyboard.
fn key_group(vk: u32) -> u8 {
    match vk {
        0x7C..=0x87 => 0, // F13..F24
        0x60..=0x69 => 1, // Numpad0..9
        _ => 2,
    }
}

pub(crate) fn build_view(cfg: &Config, exe: Option<&str>, layers: u16, hot: u32) -> View {
    let mut hot_vks: HashSet<u32> = HashSet::new();
    if hot != 0 {
        hot_vks.insert(hot);
    }
    let mo_vks: Vec<u32> = match cfg.overlay_layout {
        OverlayLayout::Macropad => macropad_vks().collect(),
        OverlayLayout::List => candidate_vks(cfg, exe).into_iter().collect(),
    };
    for vk in mo_vks {
        let mo = cfg
            .mo_keys
            .get(&vk)
            .copied()
            .or_else(|| cfg.lookup(exe, layers, vk).and_then(|b| is_mo(&b)));
        if let Some(n) = mo {
            if layers & layer_bit(n) != 0 {
                hot_vks.insert(vk);
            }
        }
    }

    View {
        exe: exe.unwrap_or("default").to_string(),
        layer: active_layer(layers),
        layout: cfg.overlay_layout,
        perpixel: !cfg.overlay_acrylic && cfg.overlay_layout == OverlayLayout::List,
        cells: std::array::from_fn(|i| label(cfg, exe, layers, 0x7C + i as u32)),
        knobs: std::array::from_fn(|r| {
            std::array::from_fn(|c| label(cfg, exe, layers, 0x61 + (r * 3 + c) as u32))
        }),
        rows: if cfg.overlay_layout == OverlayLayout::List {
            rows(cfg, exe, layers)
        } else {
            Vec::new()
        },
        hot,
        hot_vks,
        acrylic: cfg.overlay_acrylic,
        opacity: cfg.overlay_opacity,
        font: cfg.overlay_font.clone(),
    }
}

/// Header text for the list layout: `MOD1`, `MOD12`, or `BASE`.
pub(crate) fn layer_title(layer: u8) -> String {
    if layer == 0 {
        "BASE".to_string()
    } else {
        format!("MOD{layer}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(v: &View) -> Vec<&str> {
        v.rows.iter().map(|r| r.key.as_str()).collect()
    }

    fn obj(pairs: Vec<(&str, crate::config::Value)>) -> crate::config::Value {
        crate::config::Value::object(
            pairs.into_iter().map(|(k, v)| (k.to_string(), v)),
        )
    }

    fn s(text: &str) -> crate::config::Value {
        crate::config::Value::Str(text.into())
    }

    fn load_doc(doc: &crate::config::Value) -> (crate::config::Config, Vec<String>) {
        crate::config::from_document(doc, std::path::Path::new("."), &[], &[]).unwrap()
    }

    #[test]
    fn list_rows_follow_the_active_layer() {
        let doc = obj(vec![
            ("settings", obj(vec![("overlay_layout", s("list"))])),
            (
                "default",
                obj(vec![
                    ("F13", s("Base F13|a")),
                    ("F14", s("Base F14|b")),
                    (
                        "M1",
                        obj(vec![
                            ("F13", s("Layer F13|c")),
                            ("Numpad1", s("Vol -|{Volume_Down}")),
                        ]),
                    ),
                ]),
            ),
        ]);
        let (cfg, warnings) = load_doc(&doc);
        assert!(warnings.is_empty(), "{warnings:?}");

        let base = build_view(&cfg, None, 0, 0);
        assert_eq!(keys(&base), vec!["F13", "F14"]);
        assert_eq!(base.rows[0].label, "Base F13");

        let m1 = build_view(&cfg, None, layer_bit(1), 0);
        // M1 overrides F13, adds Numpad1, and F14 still falls through to base.
        assert_eq!(keys(&m1), vec!["F13", "F14", "Numpad1"]);
        assert_eq!(m1.rows[0].label, "Layer F13");
        assert_eq!(m1.rows[1].label, "Base F14");
        assert_eq!(m1.layer, 1);
        assert_eq!(layer_title(m1.layer), "MOD1");
    }

    #[test]
    fn list_shows_letters_and_digits_bound_in_config() {
        let doc = obj(vec![
            ("settings", obj(vec![("overlay_layout", s("list"))])),
            (
                "default",
                obj(vec![
                    ("A", s("Left|{Left}")),
                    ("Z", s("Right|{Right}")),
                    ("0", s("Zero|0")),
                    ("9", s("Nine|9")),
                    (";", s("Semi|;")),
                ]),
            ),
        ]);
        let (cfg, warnings) = load_doc(&doc);
        assert!(warnings.is_empty(), "{warnings:?}");

        let v = build_view(&cfg, None, 0, 0);
        assert_eq!(keys(&v), vec!["0", "9", "A", "Z", ";"]);
        assert_eq!(v.rows[2].label, "Left");
    }

    #[test]
    fn macropad_keeps_its_twelve_cells() {
        let doc = obj(vec![(
            "default",
            obj(vec![("F13", s("Seven|7")), ("F24", s("MO 2|MO(2)"))]),
        )]);
        let cfg = load_doc(&doc).0;

        let v = build_view(&cfg, None, 0, 0);
        assert_eq!(v.cells[0], "Seven");
        assert_eq!(v.cells[11], "MO 2");
        assert!(v.rows.is_empty()); // list data is only built for the list layout
    }
}
