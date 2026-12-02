//! TOML config -> profiles -> layers -> bindings.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::send::{self, Step};

pub const BASE: usize = 0;
pub const LAYER_NAMES: [&str; 4] = ["base", "mod1", "mod2", "mod1+2"];

pub enum Action {
    None,
    Send(Vec<Step>),
    Sound(PathBuf),
    Run(String),
    Reload,
    TogglePause,
}

pub struct Binding {
    pub label: String,
    pub action: Action,
    pub repeat: bool,
}

/// index = (mod1 held) | (mod2 held) << 1  -> base, mod1, mod2, mod12
#[derive(Default)]
pub struct Profile {
    pub layers: [HashMap<u32, Arc<Binding>>; 4],
}

/// Where the overlay is placed. Named positions are relative to the monitor work area;
/// `Exact` is a raw screen coordinate in physical pixels.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OverlayPos {
    TopLeft,
    TopCenter,
    TopRight,
    CenterLeft,
    Center,
    CenterRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
    Exact(i32, i32),
}

fn parse_pos(s: &str) -> Option<OverlayPos> {
    let t = s.trim().to_ascii_lowercase();
    if let Some((x, y)) = t.split_once(':') {
        return Some(OverlayPos::Exact(
            x.trim().parse().ok()?,
            y.trim().parse().ok()?,
        ));
    }
    Some(match t.replace('_', "-").as_str() {
        "top-left" => OverlayPos::TopLeft,
        "top-center" | "top" | "center-top" => OverlayPos::TopCenter,
        "top-right" => OverlayPos::TopRight,
        "center-left" | "left" | "middle-left" => OverlayPos::CenterLeft,
        "center" | "middle" => OverlayPos::Center,
        "center-right" | "right" | "middle-right" => OverlayPos::CenterRight,
        "bottom-left" => OverlayPos::BottomLeft,
        "bottom-center" | "bottom" | "center-bottom" => OverlayPos::BottomCenter,
        "bottom-right" => OverlayPos::BottomRight,
        _ => return None,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum OverlayMode {
    Off,
    /// visible while a mod key is held (+ short linger)
    Hold,
    /// like Hold, and also flashes after every action
    Flash,
    Always,
}

pub struct Config {
    pub overlay: OverlayMode,
    pub overlay_opacity: u8,
    pub overlay_acrylic: bool,
    pub overlay_tint: (u8, u8, u8),
    pub overlay_hide_ms: u32,
    pub overlay_height: i32,
    pub overlay_pos: OverlayPos,
    pub mod1: u32,
    pub mod2: u32,
    pub inherit_default: bool,
    /// unset key in a mod layer falls through to the layer below (mod12 -> mod1 -> mod2 -> base)
    pub inherit_layers: bool,
    /// keys are lower-cased exe names, plus "default"
    pub profiles: HashMap<String, Profile>,
}

impl Config {
    /// Resolution order: for each layer in the chain, app profile first, then [default].
    /// e.g. vivaldi.exe + mod1:  vivaldi.mod1 -> default.mod1 -> vivaldi.base -> default.base
    pub fn lookup(&self, exe: Option<&str>, layer: usize, vk: u32) -> Option<Arc<Binding>> {
        let app = exe.and_then(|e| self.profiles.get(e));
        let def = self.profiles.get("default");

        let mut chain = vec![layer];
        if self.inherit_layers {
            if layer == 3 {
                chain.push(1);
                chain.push(2);
            }
            if layer != BASE {
                chain.push(BASE);
            }
        }

        for l in chain {
            if let Some(b) = app.and_then(|p| p.layers[l].get(&vk)) {
                return Some(b.clone());
            }
            if app.is_none() || self.inherit_default {
                if let Some(b) = def.and_then(|p| p.layers[l].get(&vk)) {
                    return Some(b.clone());
                }
            }
        }
        None
    }
}

pub fn load(path: &Path) -> Result<Config, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let doc: toml::Table = text.parse().map_err(|e| format!("{e}"))?;
    let dir = path.parent().unwrap_or(Path::new("."));

    let mut errs: Vec<String> = Vec::new();
    let mut cfg = Config {
        overlay: OverlayMode::Hold,
        overlay_opacity: 225,
        overlay_acrylic: true,
        overlay_tint: (22, 22, 26),
        overlay_hide_ms: 1200,
        overlay_height: 274,
        overlay_pos: OverlayPos::BottomRight,
        mod1: 0,
        mod2: 0,
        inherit_default: true,
        inherit_layers: true,
        profiles: HashMap::new(),
    };

    for (name, val) in &doc {
        let Some(table) = val.as_table() else {
            errs.push(format!("`{name}` must be a table"));
            continue;
        };

        if name == "settings" {
            for (k, v) in table {
                match (k.as_str(), v) {
                    ("mod1", toml::Value::String(s)) | ("mod2", toml::Value::String(s)) => {
                        match send::key_vk(s) {
                            Some((vk, _)) => {
                                if k == "mod1" {
                                    cfg.mod1 = vk as u32
                                } else {
                                    cfg.mod2 = vk as u32
                                }
                            }
                            None => errs.push(format!("[settings] {k}: unknown key `{s}`")),
                        }
                    }
                    ("overlay", toml::Value::String(s)) => {
                        cfg.overlay = match s.to_ascii_lowercase().as_str() {
                            "off" => OverlayMode::Off,
                            "hold" => OverlayMode::Hold,
                            "flash" => OverlayMode::Flash,
                            "always" => OverlayMode::Always,
                            o => {
                                errs.push(format!("[settings] overlay: unknown mode `{o}`"));
                                cfg.overlay
                            }
                        }
                    }
                    ("overlay_opacity", toml::Value::Integer(n)) => {
                        cfg.overlay_opacity = (*n).clamp(30, 255) as u8
                    }
                    ("overlay_acrylic", toml::Value::Boolean(b)) => cfg.overlay_acrylic = *b,
                    ("overlay_tint", toml::Value::String(t)) => match parse_hex(t) {
                        Some(c) => cfg.overlay_tint = c,
                        None => errs.push(format!(
                            "[settings] overlay_tint: expected \"#rrggbb\", got `{t}`"
                        )),
                    },
                    ("overlay_hide_ms", toml::Value::Integer(n)) => {
                        cfg.overlay_hide_ms = (*n).clamp(0, 60_000) as u32
                    }
                    ("overlay_height", toml::Value::Integer(n)) => {
                        cfg.overlay_height = (*n).clamp(120, 2000) as i32
                    }
                    ("overlay_pos", toml::Value::String(s)) => match parse_pos(s) {
                        Some(p) => cfg.overlay_pos = p,
                        None => errs.push(format!(
                            "[settings] overlay_pos: expected top-left, top-center, top-right, \
                             center-left, center, center-right, bottom-left, bottom-center, \
                             bottom-right or \"x:y\", got `{s}`"
                        )),
                    },
                    ("mod_tap", _) => {} // removed feature; ignored so old configs still load
                    ("inherit_default", toml::Value::Boolean(b)) => cfg.inherit_default = *b,
                    ("inherit_layers", toml::Value::Boolean(b)) => cfg.inherit_layers = *b,
                    _ => errs.push(format!("[settings] unknown or invalid option `{k}`")),
                }
            }
            continue;
        }

        let mut prof = Profile::default();
        for (k, v) in table {
            let layer = match k.to_ascii_lowercase().as_str() {
                "mod1" => Some(1),
                "mod2" => Some(2),
                "mod12" => Some(3),
                _ => None,
            };
            match layer {
                Some(l) => {
                    let Some(lt) = v.as_table() else {
                        errs.push(format!("[{name}] `{k}` must be a table"));
                        continue;
                    };
                    for (k2, v2) in lt {
                        add(&mut prof, l, &format!("{name}.{k}"), k2, v2, dir, &mut errs);
                    }
                }
                None => add(&mut prof, BASE, name, k, v, dir, &mut errs),
            }
        }
        cfg.profiles.insert(name.to_ascii_lowercase(), prof);
    }

    if errs.is_empty() {
        Ok(cfg)
    } else {
        Err(errs.join("\n"))
    }
}

fn add(
    prof: &mut Profile,
    layer: usize,
    ctx: &str,
    key: &str,
    v: &toml::Value,
    dir: &Path,
    errs: &mut Vec<String>,
) {
    let Some((vk, _)) = send::key_vk(key) else {
        errs.push(format!("[{ctx}] unknown key `{key}`"));
        return;
    };
    match parse_binding(v, dir) {
        Ok(b) => {
            prof.layers[layer].insert(vk as u32, Arc::new(b));
        }
        Err(e) => errs.push(format!("[{ctx}] {key}: {e}")),
    }
}

fn parse_binding(v: &toml::Value, dir: &Path) -> Result<Binding, String> {
    match v {
        toml::Value::String(s) => {
            let (label, act) = s.split_once('|').unwrap_or(("", s));
            Ok(Binding {
                label: label.trim().to_string(),
                action: parse_action(act, dir)?,
                repeat: false,
            })
        }
        toml::Value::Table(t) => {
            let get = |a: &str, b: &str| {
                t.get(a)
                    .or_else(|| t.get(b))
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
            };
            Ok(Binding {
                label: get("label", "detail").to_string(),
                action: parse_action(get("action", "cmd"), dir)?,
                repeat: t.get("repeat").and_then(|x| x.as_bool()).unwrap_or(false),
            })
        }
        _ => Err("expected a string or an inline table".into()),
    }
}

fn strip_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    s.get(..prefix.len())
        .filter(|h| h.eq_ignore_ascii_case(prefix))
        .map(|_| &s[prefix.len()..])
}

fn parse_action(s: &str, dir: &Path) -> Result<Action, String> {
    let t = s.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("none") {
        return Ok(Action::None);
    }
    if let Some(r) = strip_ci(t, "sound:") {
        let p = Path::new(r.trim());
        return Ok(Action::Sound(if p.is_absolute() {
            p.to_path_buf()
        } else {
            dir.join(p)
        }));
    }
    if let Some(r) = strip_ci(t, "run:") {
        return Ok(Action::Run(r.trim().to_string()));
    }
    if let Some(r) = strip_ci(t, "call:") {
        return match r.trim().to_ascii_lowercase().as_str() {
            "cycleapp+" => Ok(Action::Send(send::parse("!{Tab}")?)),
            "cycleapp-" => Ok(Action::Send(send::parse("!+{Tab}")?)),
            "reload" => Ok(Action::Reload),
            "pause" => Ok(Action::TogglePause),
            other => Err(format!("unknown call:{other}")),
        };
    }
    Ok(Action::Send(send::parse(t)?))
}

fn parse_hex(s: &str) -> Option<(u8, u8, u8)> {
    let h = s.trim().trim_start_matches('#');
    if h.len() != 6 || !h.is_ascii() {
        return None;
    }
    Some((
        u8::from_str_radix(&h[0..2], 16).ok()?,
        u8::from_str_radix(&h[2..4], 16).ok()?,
        u8::from_str_radix(&h[4..6], 16).ok()?,
    ))
}
