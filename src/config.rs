//! Config document -> profiles -> layers -> bindings.
//!
//! Format-agnostic core: hosts evaluate their config file however they
//! like (QuickRestore embeds ntek and converts its result; see
//! `Builder::config_loader`) and hand remapme the resulting [`Value`]
//! document, which is walked here. No config-language dependency lives
//! in this crate.

use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::send::{self, Step};
use crate::user::Validator;

/// A JSON-shaped config document value. Hosts produce these from whatever
/// config engine they embed; remapme only walks the shape.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Tuple(Vec<Value>),
    Float(f64),
    Str(String),
    Vec(Vec<Value>),
    Object(BTreeMap<String, Value>),
}

impl Value {
    pub fn type_of(&self) -> &'static str {
        match self {
            Value::Null => "null",
            Value::Bool(_) => "bool",
            Value::Int(_) => "int",
            Value::Float(_) => "float",
            Value::Str(_) => "str",
            Value::Vec(_) => "array",
            Value::Object(_) => "object",
            Value::Tuple(_) => "tuple",
        }
    }

    /// Build an object value from key/value pairs.
    pub fn object(pairs: impl IntoIterator<Item = (String, Value)>) -> Value {
        Value::Object(pairs.into_iter().collect())
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Null => f.write_str("null"),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Int(n) => write!(f, "{n}"),
            Value::Float(x) => {
                if x.is_finite() && x.fract() == 0.0 {
                    write!(f, "{x:.1}")
                } else {
                    write!(f, "{x}")
                }
            }
            Value::Str(s) => write!(f, "{s:?}"),
            Value::Vec(items) => {
                f.write_str("[")?;
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{item}")?;
                }
                f.write_str("]")
            }
            Value::Tuple(items) => {
                f.write_str("(")?;
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{item}")?;
                }
                f.write_str(")")
            }
            Value::Object(fields) => {
                f.write_str("{")?;
                for (i, (k, v)) in fields.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{k:?}: {v}")?;
                }
                f.write_str("}")
            }
        }
    }
}

/// Field marking a constructor-call result: `batchplay({...})` in a config
/// script evaluates to `{ __remapme_action: "batchplay", payload: {...} }`.
/// Host loaders that register namespace constructors emit this shape.
pub(crate) const ACTION_MARKER: &str = "__remapme_action";

/// Integer value of a config number: accepts `int` and integral `float`
/// (scripts naturally write `14.0`-style literals).
fn as_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Int(n) => Some(*n),
        Value::Float(x)
            if x.is_finite()
                && x.fract() == 0.0
                && *x >= i64::MIN as f64
                && *x < -(i64::MIN as f64) =>
        {
            Some(*x as i64)
        }
        _ => None,
    }
}

pub const BASE: usize = 0;
/// Layers are numbered 0..=15: 0 is base, 1..=15 are `M1`..`M15`.
pub const LAYER_COUNT: usize = 16;
pub const MAX_LAYER: u8 = LAYER_COUNT as u8 - 1;

pub fn layer_name(n: u8) -> String {
    if n == 0 {
        "base".to_string()
    } else {
        format!("M{n}")
    }
}

pub enum Action {
    None,
    Send(Vec<Step>),
    Sound(PathBuf),
    Run(String),
    /// A namespace the host registered with `Builder::on_action`, called as
    /// a constructor in the config script (e.g. `batchplay({ channel: "hue",
    /// delta: -1 })` -> name "batchplay", payload that object as a typed
    /// JSON value). Only registered namespaces reach this variant, and for
    /// `on_actions` enums the payload has already passed `UserActions::parse`
    /// once at load time.
    UserEvent {
        name: String,
        payload: Value,
    },
    /// MO(n): layer n is active while the key is held (QMK's momentary layer)
    Mo(u8),
    /// latch the active layer: base -> M1 -> M2 -> base
    CycleLayer,
    /// force a latched layer, 0..=15 (0 drops back to base)
    SetLayer(u8),
    Reload,
    TogglePause,
    /// Flip `overlay_app_only` at runtime (like the tray item): the
    /// overlay then lists only the foreground app's own profile keys.
    /// A config reload resets it to the file's value.
    ToggleAppOnly,
    /// Tap every modifier key (separate delayed down/up pairs) to
    /// resync apps that track modifier state themselves and can miss
    /// a chord's key-up (Photoshop leaves Win stuck-down).
    ResetModifiers,
}

pub struct Binding {
    pub label: String,
    pub action: Action,
    pub repeat: bool,
}

/// index = layer number (0 base, 1..=15 `M1`..`M15`)
#[derive(Clone)]
pub struct Profile {
    pub layers: Vec<HashMap<u32, Arc<Binding>>>,
}

impl Default for Profile {
    fn default() -> Self {
        Profile {
            layers: (0..LAYER_COUNT).map(|_| HashMap::new()).collect(),
        }
    }
}

/// Which cheat-sheet the overlay draws.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OverlayLayout {
    /// The 4x3 macropad grid: F13..F24 and Numpad1..9.
    Macropad,
    /// A which-key style list of every key bound in the active layer.
    List,
}

fn parse_layout(s: &str) -> Option<OverlayLayout> {
    Some(
        match s.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "macropad" | "pad" | "grid" => OverlayLayout::Macropad,
            "list" | "keys" | "which-key" | "whichkey" => OverlayLayout::List,
            _ => return None,
        },
    )
}

/// Where the overlay is anchored: a corner of the foreground app's monitor, or
/// an exact position in physical pixels relative to that monitor's top-left.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OverlayAlign {
    BottomLeft,
    BottomRight,
    Exact(i32, i32),
}

fn parse_align(s: &str) -> Option<OverlayAlign> {
    let t = s.trim().to_ascii_lowercase().replace('_', "-");
    if let Some((x, y)) = t.split_once(':') {
        return Some(OverlayAlign::Exact(
            x.trim().parse().ok()?,
            y.trim().parse().ok()?,
        ));
    }
    Some(match t.as_str() {
        "bottom-left" | "left" => OverlayAlign::BottomLeft,
        "bottom-right" | "right" => OverlayAlign::BottomRight,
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

#[derive(Clone)]
pub struct Config {
    pub overlay: OverlayMode,
    pub overlay_layout: OverlayLayout,
    pub overlay_align: OverlayAlign,
    pub overlay_opacity: u8,
    pub overlay_acrylic: bool,
    pub overlay_tint: (u8, u8, u8),
    pub overlay_hide_ms: u32,
    /// GDI font family for the overlay text, e.g. "Segoe UI", "Bahnschrift".
    /// Empty means the default family.
    pub overlay_font: String,
    /// macropad only: resting width/height in logical pixels
    pub overlay_width: i32,
    pub overlay_height: i32,
    /// list layout only: fixed resting width/height in logical pixels. A
    /// positive pair switches the list off its content-measured size; `(0, 0)`
    /// keeps the content-measured behaviour.
    pub list_overlay_size: (i32, i32),
    /// Display-only scope for the overlay: when true it shows only the
    /// keys the foreground app's own profile defines. Default-profile
    /// keys keep *firing* for every app (that lookup is untouched) — they
    /// just are not listed. Settings-level `mo_keys` still show.
    pub overlay_app_only: bool,
    /// keys that switch a layer on while held, from `[settings]` (`mod1`, `m5`, ...)
    pub mo_keys: HashMap<u32, u8>,
    pub inherit_default: bool,
    /// a key missing from the active layer falls through to the layers below it,
    /// then to base (off = only the top-most active layer is consulted)
    pub inherit_layers: bool,
    /// keys are lower-cased exe names, plus "default"
    pub profiles: HashMap<String, Profile>,
}

impl Config {
    /// Active layers, highest first. QMK works the same way: hold two MO keys
    /// and the higher-numbered layer answers first, then the lower one.
    pub fn chain(&self, layers: u16) -> Vec<usize> {
        let mut chain: Vec<usize> = (0..LAYER_COUNT)
            .rev()
            .filter(|l| layers & (1 << l) != 0)
            .collect();
        if self.inherit_layers || chain.is_empty() {
            if chain.last() != Some(&BASE) {
                chain.push(BASE);
            }
        }
        chain
    }

    /// Resolution order: for each layer in the chain, app profile first, then [default].
    /// e.g. vivaldi.exe holding M1:  vivaldi.M1 -> default.M1 -> vivaldi.base -> default.base
    pub fn lookup(&self, exe: Option<&str>, layers: u16, vk: u32) -> Option<Arc<Binding>> {
        let app = exe.and_then(|e| self.profiles.get(e));
        let def = self.profiles.get("default");

        for l in self.chain(layers) {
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

/// Converts an already-evaluated config document into a [`Config`].
/// Hosts produce the document with whatever config engine they embed
/// (QuickRestore evaluates `config.ntek` with ntek and converts the
/// result to [`Value`]); remapme itself is format-agnostic.
///
/// User-action namespaces in `user_actions` (see `Builder::on_action`)
/// become [`Action::UserEvent`] and their payloads are checked against
/// `validators` (the `on_actions` enums' `parse`) right here, so a bad
/// payload is a load-time warning, not a silent no-op when the key fires.
/// Plain string actions still fall through to the send-string parser —
/// except the retired `<namespace>:<payload>` form, which is reported
/// with a migration hint instead of being typed out.
///
/// `dir` is the config file's directory, for resolving `sound:` paths.
///
/// Fatal problems (document is not an object) are returned as `Err`.
/// Per-entry problems (unknown key, bad action, invalid setting) are
/// returned in the second tuple element; the rest of the config still loads.
pub fn from_document(
    doc: &Value,
    dir: &Path,
    user_actions: &[String],
    validators: &[(String, Validator)],
) -> Result<(Config, Vec<String>), String> {
    let mut warnings: Vec<String> = Vec::new();
    let mut cfg = Config {
        overlay: OverlayMode::Flash,
        overlay_layout: OverlayLayout::Macropad,
        overlay_align: OverlayAlign::BottomRight,
        overlay_opacity: 225,
        overlay_acrylic: true,
        overlay_tint: (22, 22, 26),
        overlay_hide_ms: 1200,
        overlay_font: "Segoe UI".to_string(),
        overlay_width: 664,
        overlay_height: 274,
        list_overlay_size: (0, 0),
        overlay_app_only: false,
        mo_keys: HashMap::new(),
        inherit_default: true,
        inherit_layers: true,
        profiles: HashMap::new(),
    };

    let Value::Object(doc) = doc else {
        return Err(format!(
            "config document must be an object, got {}",
            doc.type_of()
        ));
    };
    for (name, val) in doc {
        let Value::Object(table) = val else {
            warnings.push(format!("`{name}` must be a table"));
            continue;
        };

        if name == "settings" {
            for (k, v) in table {
                // mod1 = "F24", m5 = "F20", ... -> that key is MO(n) while held
                if let Some(n) = table_layer(k) {
                    match v {
                        Value::Str(s) => match send::key_vk(s) {
                            Some((vk, _)) if n > 0 => {
                                cfg.mo_keys.insert(vk as u32, n);
                            }
                            Some(_) => warnings.push(format!(
                                "[settings] {k}: 0 is the base layer, use 1..={MAX_LAYER}"
                            )),
                            None => warnings.push(format!("[settings] {k}: unknown key `{s}`")),
                        },
                        _ => warnings.push(format!("[settings] {k}: expected a key name")),
                    }
                    continue;
                }
                match (k.as_str(), v) {
                    ("overlay", Value::Str(s)) => {
                        cfg.overlay = match s.to_ascii_lowercase().as_str() {
                            "off" => OverlayMode::Off,
                            "hold" => OverlayMode::Hold,
                            "flash" => OverlayMode::Flash,
                            "always" => OverlayMode::Always,
                            o => {
                                warnings.push(format!("[settings] overlay: unknown mode `{o}`"));
                                cfg.overlay
                            }
                        }
                    }
                    ("overlay_layout" | "layout", Value::Str(s)) => match parse_layout(s) {
                        Some(l) => cfg.overlay_layout = l,
                        None => warnings.push(format!(
                            "[settings] overlay_layout: expected macropad or list, got `{s}`"
                        )),
                    },
                    ("overlay_align" | "align", Value::Str(s)) => match parse_align(s) {
                        Some(a) => cfg.overlay_align = a,
                        None => warnings.push(format!(
                            "[settings] overlay_align: expected bottom-left, bottom-right \
                             or \"x:y\", got `{s}`"
                        )),
                    },
                    ("overlay_opacity", v) => match as_i64(v) {
                        Some(n) => cfg.overlay_opacity = n.clamp(30, 255) as u8,
                        None => warnings
                            .push("[settings] unknown or invalid option `overlay_opacity`".into()),
                    },
                    ("overlay_acrylic", Value::Bool(b)) => cfg.overlay_acrylic = *b,
                    ("overlay_tint", Value::Str(t)) => match parse_hex(t) {
                        Some(c) => cfg.overlay_tint = c,
                        None => warnings.push(format!(
                            "[settings] overlay_tint: expected \"#rrggbb\", got `{t}`"
                        )),
                    },
                    ("overlay_hide_ms", v) => match as_i64(v) {
                        Some(n) => cfg.overlay_hide_ms = n.clamp(0, 60_000) as u32,
                        None => warnings
                            .push("[settings] unknown or invalid option `overlay_hide_ms`".into()),
                    },
                    ("overlay_font", Value::Str(s)) => {
                        let f = s.trim().to_string();
                        cfg.overlay_font = if f.is_empty() {
                            "Segoe UI".to_string()
                        } else {
                            f
                        };
                    }
                    ("overlay_width", v) => match as_i64(v) {
                        Some(n) => cfg.overlay_width = n.clamp(240, 4000) as i32,
                        None => warnings
                            .push("[settings] unknown or invalid option `overlay_width`".into()),
                    },
                    ("overlay_height", v) => match as_i64(v) {
                        Some(n) => cfg.overlay_height = n.clamp(120, 2000) as i32,
                        None => warnings
                            .push("[settings] unknown or invalid option `overlay_height`".into()),
                    },
                    ("list_overlay_size", Value::Vec(items)) => {
                        let mut nums = [0i32; 2];
                        let mut ok = items.len() == 2;
                        for (i, v) in items.iter().enumerate() {
                            if let Some(n) = as_i64(v) {
                                nums[i] = n.clamp(1, 4000) as i32;
                            } else {
                                ok = false;
                            }
                        }
                        if ok {
                            cfg.list_overlay_size = (nums[0], nums[1]);
                        } else {
                            warnings.push(
                                "[settings] list_overlay_size: expected [width, height]".into(),
                            );
                        }
                    }
                    ("overlay_app_only" | "app_only", Value::Bool(b)) => cfg.overlay_app_only = *b,
                    ("mod_tap", _) => {} // removed feature; ignored so old configs still load
                    ("include", _) => warnings.push(
                        "[settings] include: put `include: [\"file.ntek\"]` at the top level, \
                         outside any table"
                            .into(),
                    ),
                    ("inherit_default", Value::Bool(b)) => cfg.inherit_default = *b,
                    ("inherit_layers", Value::Bool(b)) => cfg.inherit_layers = *b,
                    _ => warnings.push(format!("[settings] unknown or invalid option `{k}`")),
                }
            }
            continue;
        }

        let mut prof = Profile::default();
        for (k, v) in table {
            let layer = table_layer(k);
            match layer {
                Some(l) => {
                    let Value::Object(lt) = v else {
                        warnings.push(format!("[{name}] `{k}` must be a table"));
                        continue;
                    };
                    for (k2, v2) in lt {
                        add(
                            &mut prof,
                            l as usize,
                            &format!("{name}.{k}"),
                            k2,
                            v2,
                            dir,
                            user_actions,
                            validators,
                            &mut warnings,
                        );
                    }
                }
                None => add(
                    &mut prof,
                    BASE,
                    name,
                    k,
                    v,
                    dir,
                    user_actions,
                    validators,
                    &mut warnings,
                ),
            }
        }
        cfg.profiles.insert(name.to_ascii_lowercase(), prof);
    }

    Ok((cfg, warnings))
}

#[allow(clippy::too_many_arguments)]
fn add(
    prof: &mut Profile,
    layer: usize,
    ctx: &str,
    key: &str,
    v: &Value,
    dir: &Path,
    user_actions: &[String],
    validators: &[(String, Validator)],
    warnings: &mut Vec<String>,
) {
    let Some((vk, _)) = send::key_vk(key) else {
        warnings.push(format!("[{ctx}] unknown key `{key}`"));
        return;
    };
    match parse_binding(v, dir, user_actions, validators) {
        Ok(b) => {
            prof.layers[layer].insert(vk as u32, Arc::new(b));
        }
        Err(e) => warnings.push(format!("[{ctx}] {key}: {e}")),
    }
}

fn parse_binding(
    v: &Value,
    dir: &Path,
    user_actions: &[String],
    validators: &[(String, Validator)],
) -> Result<Binding, String> {
    match v {
        Value::Str(s) => {
            let (label, act) = s.split_once('|').unwrap_or(("", s));
            Ok(Binding {
                label: label.trim().to_string(),
                action: parse_action(act, dir, user_actions)?,
                repeat: false,
            })
        }
        Value::Object(t) => {
            let get = |a: &str, b: &str| -> &str {
                let pick = |name: &str| match t.get(name) {
                    Some(Value::Str(s)) => Some(s.as_str()),
                    _ => None,
                };
                pick(a).or_else(|| pick(b)).unwrap_or("")
            };
            let action = t.get("action").or_else(|| t.get("cmd"));
            Ok(Binding {
                label: get("label", "detail").to_string(),
                action: parse_action_value(action, dir, user_actions, validators)?,
                repeat: matches!(t.get("repeat"), Some(Value::Bool(true))),
            })
        }
        _ => Err("expected a string or an object".into()),
    }
}

/// Resolves a user-action candidate (constructor marker or legacy
/// `{ key, value }` table) to [`Action::UserEvent`], validating the
/// payload against the namespace's load-time validator when one exists.
fn user_event(
    name: &str,
    payload: Value,
    user_actions: &[String],
    validators: &[(String, Validator)],
) -> Result<Action, String> {
    let Some(registered) = user_actions.iter().find(|n| n.eq_ignore_ascii_case(name)) else {
        return Err(format!(
            "unknown user action `{name}` (register it with Builder::on_action)"
        ));
    };
    if let Some((_, validate)) = validators
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(registered))
    {
        if !validate(&payload) {
            return Err(format!(
                "invalid payload for `{registered}` action: {payload}"
            ));
        }
    }
    Ok(Action::UserEvent {
        name: registered.to_ascii_lowercase(),
        payload,
    })
}

/// Accepts the string form and the structured object forms:
///
/// ```ntek
/// F13: { label: "Hue", action: batchplay({ channel: "hue", delta: -1 }) }
/// F14: { label: "Hue", action: { key: "batchplay", value: { channel: "hue", delta: -1 } } }
/// ```
fn parse_action_value(
    v: Option<&Value>,
    dir: &Path,
    user_actions: &[String],
    validators: &[(String, Validator)],
) -> Result<Action, String> {
    match v {
        None => parse_action("", dir, user_actions),
        Some(Value::Str(s)) => parse_action(s, dir, user_actions),
        Some(Value::Object(t)) => {
            // Constructor-call marker (see `user_action_value`).
            if let Some(Value::Str(name)) = t.get(ACTION_MARKER) {
                let payload = t.get("payload").cloned().unwrap_or(Value::Null);
                return user_event(name.trim(), payload, user_actions, validators);
            }
            // Legacy hand-written table: { key: "batchplay", value: <any JSON> }.
            let key = match t.get("key") {
                Some(Value::Str(s)) => s.trim(),
                _ => return Err("action.key must be a string".into()),
            };
            if key.is_empty() {
                return Err("action.key must not be empty".into());
            }
            let value = t.get("value").cloned().unwrap_or(Value::Null);
            if key.eq_ignore_ascii_case("none") {
                let empty = matches!(value, Value::Null)
                    || matches!(&value, Value::Str(s) if s.trim().is_empty());
                if !empty {
                    return Err("`none` does not take a value".into());
                }
                return Ok(Action::None);
            }
            // Built-in string actions keep their `{key, value}` table form:
            // the value is the text after the prefix, as before.
            if key.eq_ignore_ascii_case("run")
                || key.eq_ignore_ascii_case("sound")
                || key.eq_ignore_ascii_case("call")
            {
                let Value::Str(s) = &value else {
                    return Err(format!("`{key}:` action value must be a string"));
                };
                return parse_action(&format!("{key}:{s}"), dir, user_actions);
            }
            user_event(key, value, user_actions, validators)
        }
        Some(other) => Err(format!(
            "action must be a string, a constructor call like `batchplay({{...}})`, \
             or {{ key: \"...\", value: ... }}, found {other}"
        )),
    }
}

fn strip_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    s.get(..prefix.len())
        .filter(|h| h.eq_ignore_ascii_case(prefix))
        .map(|_| &s[prefix.len()..])
}

fn parse_action(s: &str, dir: &Path, user_actions: &[String]) -> Result<Action, String> {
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
            "layer" | "cyclelayer" => Ok(Action::CycleLayer),
            "reload" => Ok(Action::Reload),
            "pause" => Ok(Action::TogglePause),
            "toggleapponly" | "apponly" => Ok(Action::ToggleAppOnly),
            "winreset" | "modreset" | "resetmodifiers" => Ok(Action::ResetModifiers),
            // call:mo3 / call:m3 = MO(3) while held, call:layer3 = force layer 3
            other => {
                if let Some(n) = mo_number(other) {
                    Ok(Action::Mo(n))
                } else {
                    match layer_index(other) {
                        Some(n) => Ok(Action::SetLayer(n)),
                        None => Err(format!("unknown call:{other}")),
                    }
                }
            }
        };
    }
    // Retired string form `batchplay:hue:-1`: user actions are constructor
    // calls now (`batchplay({ channel: "hue", delta: -1 })`). Report it at
    // load time instead of silently typing it as a send string. The split
    // here only recognises the old form to produce that error; anything
    // else (URLs, Windows paths, ...) keeps being parsed as a send string.
    if let Some((head, _)) = t.split_once(':') {
        let head = head.trim();
        if user_actions.iter().any(|n| n.eq_ignore_ascii_case(head)) {
            return Err(format!(
                "string action `{t}`: `{head}:...` actions are no longer supported; \
                 call the `{head}(...)` constructor in config.ntek instead"
            ));
        }
    }

    // `MO(1)` / `M(1)` written straight into a binding, like QMK.
    if let Some(n) = mo_action(t) {
        return Ok(Action::Mo(n));
    }
    Ok(Action::Send(send::parse(t)?))
}

/// QMK's momentary layer in a binding: `MO(1)`, `MO1`, `M(3)`, `m (2)`.
/// A bare `M1` is left alone (still types `m1`), so use `call:mo1` or `MO1`.
fn mo_action(t: &str) -> Option<u8> {
    let lower: String = t.trim().to_ascii_lowercase();
    if let Some(n) = number_after(&lower, "mo") {
        return (n > 0).then_some(n);
    }
    let rest = lower.strip_prefix('m')?;
    if !rest.trim_start().starts_with('(') {
        return None;
    }
    number_after(&lower, "m").filter(|n| *n > 0)
}

/// `layer0`, `layer(1)`, `layer=2` -> Some(index) for `call:layer<n>`
fn layer_index(call: &str) -> Option<u8> {
    number_after(call, "layer")
}

/// `mo3`, `mo(3)`, `m5` -> Some(index) for `call:mo<n>`
fn mo_number(call: &str) -> Option<u8> {
    number_after(call, "mo").or_else(|| number_after(call, "m"))
}

fn number_after(s: &str, prefix: &str) -> Option<u8> {
    let rest = s.strip_prefix(prefix)?;
    let n: u8 = rest
        .trim()
        .trim_start_matches(['(', '[', '='])
        .trim_end_matches([')', ']'])
        .parse()
        .ok()?;
    (n <= MAX_LAYER).then_some(n)
}

/// Layer table name: `M1`, `m1`, `mod12` -> Some(index). Used both for the
/// `["app".M5]` table headers and for `[settings] mod1 = "F24"`.
fn table_layer(name: &str) -> Option<u8> {
    let lower = name.trim().to_ascii_lowercase();
    number_after(&lower, "mod").or_else(|| number_after(&lower, "m"))
}

#[cfg(test)]
mod tests {
    use super::{
        Config, OverlayAlign, OverlayLayout, Value, layer_index, mo_action, mo_number, table_layer,
    };

    fn obj(pairs: Vec<(&str, Value)>) -> Value {
        Value::object(pairs.into_iter().map(|(k, v)| (k.to_string(), v)))
    }

    fn s(text: &str) -> Value {
        Value::Str(text.into())
    }

    fn i(n: i64) -> Value {
        Value::Int(n)
    }

    fn load_doc(doc: &Value) -> (Config, Vec<String>) {
        super::from_document(doc, std::path::Path::new("."), &[], &[]).unwrap()
    }

    /// ntek value -> remapme document value (what a host loader hands over).
    fn convert(v: &ntek::Value) -> Value {
        match v {
            ntek::Value::Null | ntek::Value::Void => Value::Null,
            ntek::Value::Bool(b) => Value::Bool(*b),
            ntek::Value::Int(n) => Value::Int(*n),
            ntek::Value::Float(x) => Value::Float(*x),
            ntek::Value::Str(x) => Value::Str(x.clone()),
            ntek::Value::Vec(items) => Value::Vec(items.iter().map(convert).collect()),
            ntek::Value::Object(o) => Value::Object(
                o.fields
                    .iter()
                    .map(|(k, v)| (k.clone(), convert(v)))
                    .collect(),
            ),
            ntek::Value::Option(o) => o.as_ref().map_or(Value::Null, |b| convert(b)),
            ntek::Value::Result(r) => match r {
                Ok(v) | Err(v) => convert(v),
            },
            ntek::Value::Enum(_, variant) => Value::Str(variant.clone()),
            ntek::Value::Type(t) => Value::Str(t.to_string()),
            ntek::Value::Function(_) => Value::Str("<fn>".into()),
            ntek::Value::Host(_) | ntek::Value::Js(_) => Value::Str(v.to_string()),
            // inert `defer name(args)` capture; the dispatching host
            // (QuickRestore) turns it into an action marker first
            ntek::Value::Deferred { .. } => Value::Str(v.to_string()),
        }
    }

    /// The bundled config is copied out on first run, so it must parse
    /// cleanly: no warnings, and the expected profiles/bindings present.
    #[test]
    fn shipped_config_loads() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("config.ntek");
        // Evaluate the bundled ntek config the way a host loader would.
        let text = std::fs::read_to_string(&path).unwrap();
        let engine = ntek::Engine::new();
        let script = engine.compile_at(&text, &path).unwrap();
        let doc = engine.call_fn(&script, "config", vec![]).unwrap();
        let doc = convert(&doc);
        let (cfg, warnings) = super::from_document(&doc, path.parent().unwrap(), &[], &[])
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(cfg.profiles.contains_key("default"));
        assert!(cfg.profiles.contains_key("photoshop.exe"));
        assert_eq!(
            cfg.lookup(None, 0, 0x7C)
                .map(|b| b.label.clone())
                .as_deref(),
            Some("7") // default F13 = "7|7"
        );
    }

    #[test]
    fn overlay_layout_and_align_are_parsed() {
        let doc = obj(vec![(
            "settings",
            obj(vec![
                ("overlay_layout", s("list")),
                ("align", s("bottom-left")),
            ]),
        )]);
        let (cfg, warnings) = load_doc(&doc);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(cfg.overlay_layout, OverlayLayout::List);
        assert_eq!(cfg.overlay_align, OverlayAlign::BottomLeft);
    }

    #[test]
    fn overlay_align_accepts_an_exact_position() {
        let doc = obj(vec![(
            "settings",
            obj(vec![("overlay_align", s("1000:100"))]),
        )]);
        let (cfg, warnings) = load_doc(&doc);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(cfg.overlay_align, OverlayAlign::Exact(1000, 100));
    }

    #[test]
    fn list_overlay_size_is_parsed() {
        let doc = obj(vec![(
            "settings",
            obj(vec![(
                "list_overlay_size",
                Value::Vec(vec![i(300), i(200)]),
            )]),
        )]);
        let (cfg, warnings) = load_doc(&doc);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(cfg.list_overlay_size, (300, 200));
    }

    #[test]
    fn overlay_font_is_parsed() {
        let doc = obj(vec![(
            "settings",
            obj(vec![("overlay_font", s("Bahnschrift"))]),
        )]);
        let (cfg, warnings) = load_doc(&doc);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(cfg.overlay_font, "Bahnschrift");

        // Empty / whitespace falls back to the default family.
        let doc = obj(vec![("settings", obj(vec![("overlay_font", s("   "))]))]);
        let (cfg, _) = load_doc(&doc);
        assert_eq!(cfg.overlay_font, "Segoe UI");
    }

    #[test]
    fn layer_calls_force_an_index() {
        assert_eq!(layer_index("layer0"), Some(0));
        assert_eq!(layer_index("layer(1)"), Some(1));
        assert_eq!(layer_index("layer=2"), Some(2));
        assert_eq!(layer_index("layer12"), Some(12));
        assert_eq!(layer_index("layer16"), None);
        assert_eq!(layer_index("layers"), None);
        assert_eq!(layer_index("layer"), None);
    }

    #[test]
    fn mo_calls_hold_a_layer() {
        assert_eq!(mo_number("mo0"), Some(0));
        assert_eq!(mo_number("mo3"), Some(3));
        assert_eq!(mo_number("mo(5)"), Some(5));
        assert_eq!(mo_number("m5"), Some(5));
        assert_eq!(mo_number("mo16"), None);
        assert_eq!(mo_number("mod1"), None);
    }

    #[test]
    fn mo_syntax_in_a_binding() {
        assert_eq!(mo_action("MO(1)"), Some(1));
        assert_eq!(mo_action("mo(3)"), Some(3));
        assert_eq!(mo_action("MO2"), Some(2));
        assert_eq!(mo_action("M(3)"), Some(3));
        assert_eq!(mo_action("m (15)"), Some(15));
        assert_eq!(mo_action("MO(0)"), None);
        assert_eq!(mo_action("MO(16)"), None);
        assert_eq!(mo_action("m5"), None); // still a send string, not MO(5)
        assert_eq!(mo_action("Move"), None);
    }

    /// F13 opens M1, and inside M1 F14 opens M2 on top of it — QMK stacking:
    /// the highest layer answers first, lower ones fill in the gaps.
    #[test]
    fn nested_layers_resolve_highest_first() {
        use crate::config::Action;
        use crate::state::layer_bit;

        let doc = obj(vec![(
            "default",
            obj(vec![
                ("F13", s("M1|MO(1)")),
                ("F15", s("B|b")),
                ("M1", obj(vec![("F14", s("M2|MO(2)")), ("F15", s("A|a"))])),
            ]),
        )]);
        let cfg = load_doc(&doc).0;

        let (f13, f14, f15) = (0x7Cu32, 0x7Du32, 0x7Eu32);
        let m1 = layer_bit(1);
        let m12 = m1 | layer_bit(2);
        let label = |layers: u16, vk: u32| {
            cfg.lookup(None, layers, vk).map(|b| match &b.action {
                Action::Mo(n) => format!("mo{n}"),
                _ => b.label.clone(),
            })
        };

        assert_eq!(cfg.chain(m12), vec![2, 1, 0]);
        assert_eq!(label(0, f13).as_deref(), Some("mo1"));
        assert_eq!(label(0, f14), None);
        assert_eq!(label(m1, f14).as_deref(), Some("mo2"));
        // M2 does not bind F15, so the held M1 still answers
        assert_eq!(label(m12, f15).as_deref(), Some("A"));
        assert_eq!(label(m1, f15).as_deref(), Some("A"));
        assert_eq!(label(0, f15).as_deref(), Some("B"));
    }

    #[test]
    fn bad_bindings_are_warnings_not_fatal() {
        let doc = obj(vec![(
            "default",
            obj(vec![
                ("F13", s("A|a")),
                ("NotAKey", s("B|b")),
                ("F14", s("C|call:nope")),
            ]),
        )]);
        let (cfg, warnings) = load_doc(&doc);

        // the valid binding still loaded, the broken ones were skipped
        assert!(cfg.lookup(None, 0, 0x7C).is_some());
        assert!(cfg.lookup(None, 0, 0x7D).is_none());
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings.iter().any(|w| w.contains("unknown key")));
        assert!(warnings.iter().any(|w| w.contains("unknown call:nope")));
    }

    #[test]
    fn call_modreset_parses() {
        for text in ["call:winreset", "call:modreset", "call:resetmodifiers"] {
            let action = super::parse_action(text, std::path::Path::new("."), &[]).unwrap();
            assert!(
                matches!(action, crate::config::Action::ResetModifiers),
                "{text} -> {}",
                action_kind(&action)
            );
        }
    }

    #[test]
    fn actions_accept_key_value_tables() {
        use crate::config::Action;

        let binding =
            |label: &str, action: Value| obj(vec![("label", s(label)), ("action", action)]);
        let doc = obj(vec![(
            "default",
            obj(vec![
                (
                    "F13",
                    binding(
                        "Hue",
                        obj(vec![("key", s("batchplay")), ("value", s("hue:-1"))]),
                    ),
                ),
                ("F14", binding("Mute", obj(vec![("key", s("none"))]))),
                (
                    "F15",
                    binding("Run", obj(vec![("key", s("run")), ("value", s("notepad"))])),
                ),
            ]),
        )]);

        let names = vec!["batchplay".to_string()];
        let (cfg, warnings) =
            super::from_document(&doc, std::path::Path::new("."), &names, &[]).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");

        match &cfg.lookup(None, 0, 0x7C).unwrap().action {
            Action::UserEvent { name, payload } => {
                assert_eq!(name, "batchplay");
                assert_eq!(payload, &Value::Str("hue:-1".into()));
            }
            other => panic!("expected UserEvent, got {}", action_kind(other)),
        }
        assert!(matches!(
            cfg.lookup(None, 0, 0x7D).unwrap().action,
            Action::None
        ));
        match &cfg.lookup(None, 0, 0x7E).unwrap().action {
            Action::Run(cmd) => assert_eq!(cmd, "notepad"),
            other => panic!("expected Run, got {}", action_kind(other)),
        }
    }

    #[test]
    fn registered_namespaces_become_user_events() {
        use crate::config::Action;

        // Constructor-call form (as a document): a typed object payload,
        // checked against the namespace's validator when the config loads.
        let marker = |payload: Value| {
            obj(vec![
                (super::ACTION_MARKER, s("batchplay")),
                ("payload", payload),
            ])
        };
        let doc = obj(vec![(
            "default",
            obj(vec![
                (
                    "F13",
                    obj(vec![
                        ("label", s("Hue")),
                        (
                            "action",
                            marker(obj(vec![("channel", s("hue")), ("delta", i(-1))])),
                        ),
                    ]),
                ),
                ("F14", s("Site|https://example.com")),
            ]),
        )]);

        let names = vec!["batchplay".to_string()];
        let validators: Vec<(String, crate::user::Validator)> = vec![(
            "batchplay".to_string(),
            std::sync::Arc::new(
                |p: &Value| matches!(p, Value::Object(o) if o.contains_key("channel")),
            ),
        )];
        let dir = std::path::Path::new(".");
        let (cfg, warnings) = super::from_document(&doc, dir, &names, &validators).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        match &cfg.lookup(None, 0, 0x7C).unwrap().action {
            Action::UserEvent { name, payload } => {
                assert_eq!(name, "batchplay");
                let Value::Object(o) = payload else {
                    panic!("expected object payload, got {payload}")
                };
                assert_eq!(o.get("channel"), Some(&Value::Str("hue".into())));
                assert_eq!(o.get("delta"), Some(&Value::Int(-1)));
            }
            other => panic!("expected UserEvent, got {}", action_kind(other)),
        }
        // a URL is still a send string, even though it contains a colon
        assert!(matches!(
            cfg.lookup(None, 0, 0x7D).unwrap().action,
            Action::Send(_)
        ));

        // a payload the validator rejects is a load-time warning, skipped
        let bad = obj(vec![(
            "default",
            obj(vec![(
                "F13",
                obj(vec![
                    ("label", s("Hue")),
                    ("action", marker(obj(vec![("wrong", i(1))]))),
                ]),
            )]),
        )]);
        let (cfg, warnings) = super::from_document(&bad, dir, &names, &validators).unwrap();
        assert!(cfg.lookup(None, 0, 0x7C).is_none());
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("invalid payload"), "{warnings:?}");

        // the retired string form is reported at load, not typed as keys
        let legacy = obj(vec![(
            "default",
            obj(vec![("F13", s("Hue|batchplay:hue:-1"))]),
        )]);
        let (cfg, warnings) = super::from_document(&legacy, dir, &names, &[]).unwrap();
        assert!(cfg.lookup(None, 0, 0x7C).is_none());
        assert!(
            warnings.iter().any(|w| w.contains("no longer supported")),
            "{warnings:?}"
        );
        // without the registration the same string is just a send string
        let (cfg, _) = super::from_document(&legacy, dir, &[], &[]).unwrap();
        assert!(matches!(
            cfg.lookup(None, 0, 0x7C).unwrap().action,
            Action::Send(_)
        ));
    }

    fn action_kind(a: &crate::config::Action) -> &'static str {
        match a {
            crate::config::Action::None => "None",
            crate::config::Action::Send(_) => "Send",
            crate::config::Action::Sound(_) => "Sound",
            crate::config::Action::Run(_) => "Run",
            crate::config::Action::UserEvent { .. } => "UserEvent",
            crate::config::Action::Mo(_) => "Mo",
            crate::config::Action::CycleLayer => "CycleLayer",
            crate::config::Action::SetLayer(_) => "SetLayer",
            crate::config::Action::Reload => "Reload",
            crate::config::Action::TogglePause => "TogglePause",
            crate::config::Action::ToggleAppOnly => "ToggleAppOnly",
            crate::config::Action::ResetModifiers => "ResetModifiers",
        }
    }

    #[test]
    fn call_toggle_app_only_parses() {
        let dir = std::path::Path::new(".");
        for text in ["call:toggleapponly", "call:apponly", "CALL:ToggleAppOnly"] {
            assert!(
                matches!(
                    super::parse_action(text, dir, &[]).unwrap(),
                    crate::config::Action::ToggleAppOnly
                ),
                "{text}"
            );
        }
    }

    #[test]
    fn settings_overlay_app_only_parses() {
        let doc = crate::config::Value::object([(
            "settings".to_string(),
            crate::config::Value::object([(
                "overlay_app_only".to_string(),
                crate::config::Value::Bool(true),
            )]),
        )]);
        let (cfg, warnings) =
            super::from_document(&doc, std::path::Path::new("."), &[], &[]).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(cfg.overlay_app_only);
    }

    #[test]
    fn tables_name_their_layer() {
        assert_eq!(table_layer("M1"), Some(1));
        assert_eq!(table_layer("m5"), Some(5));
        assert_eq!(table_layer("mod2"), Some(2));
        assert_eq!(table_layer("mod12"), Some(12));
        assert_eq!(table_layer("mod_tap"), None);
        assert_eq!(table_layer("photoshop.exe"), None);
    }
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
