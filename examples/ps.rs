//! Photoshop `batchplay` actions, implemented in userspace.
//!
//! The remapper no longer knows about Photoshop. It only knows the namespace
//! `batchplay`, which is registered here with `Builder::on_actions`. Writing
//!
//! ```ntek
//! F13: { label: "Hue -1", action: batchplay({ channel: "hue", delta: -1 }) }
//! ```
//!
//! in `config.ntek` delivers a typed payload: the host defines a Rust struct
//! ([`Adjust`]) for what it wants, decodes the config value into it in
//! `UserActions::parse`, and bad shapes are rejected when the config loads —
//! no string splitting, and no serde: payloads and messages are plain
//! JSON values end to end (`remapme::Value` document values, serialized with
//! ntek's `to_json()` only where they leave for the Photoshop bridge).
//! The ntek engine that evaluates the config lives in this host program
//! (see `load_config_document` below), not in remapme.
//!
//! Two payload forms are accepted:
//!
//! * `{ channel, delta, range? }` — decoded into [`Adjust`]: read the
//!   selected adjustment layer, add `delta`, clamp it and write it back.
//!   Used by knob bindings, because a knob only ever knows "one step
//!   up/down", never the current value.
//! * any other object/array — raw batchPlay descriptor(s), forwarded as-is.
//!
//! A string payload (`batchplay("hue:-1")`) is simply rejected now.
//!
//! Channels: `hue`, `saturation` (`sat`), `lightness` (`light`) for a
//! Hue/Saturation layer; `cyanred`, `magentagreen`, `yellowblue` (`cyan`,
//! `magenta`, `yellow`) for a Color Balance layer; `exposure` (`ev`), `offset`,
//! `gamma` for an Exposure layer. Color Balance channels may carry a separate
//! `range` field (`"shadows"` / `"midtones"` / `"highlights"`); the default
//! is midtones.
//!
//! `deliver` just prints the message. Replace it with the write side of your
//! WebSocket to the QuickRestore UXP plugin, which runs it inside
//! `core.executeAsModal` on the Photoshop side.

use remapme::Value as NValue;

/// One knob step on the selected adjustment layer, as written in config:
/// `batchplay({ channel: "hue", delta: -1 })`. `channel` is stored in its
/// canonical plugin name (aliases like `"sat"`/`"EV"` are resolved here).
#[derive(Debug, Clone, PartialEq)]
struct Adjust {
    channel: String,
    delta: i32,
    range: Option<String>,
}

impl Adjust {
    /// Decode a config payload value into the struct. `None` on any shape
    /// mismatch (which the loader turns into a load-time warning).
    fn decode(value: &NValue) -> Option<Self> {
        let NValue::Object(o) = value else { return None };
        let raw_channel = match o.get("channel") {
            Some(NValue::Str(s)) => s.clone(),
            _ => return None,
        };
        let channel = channel_name(&raw_channel)?.to_string();
        let delta = match o.get("delta") {
            Some(NValue::Int(n)) => i32::try_from(*n).ok()?,
            _ => return None,
        };
        let range = match o.get("range") {
            None | Some(NValue::Null) => None,
            Some(NValue::Str(s)) => {
                let r = range_name(s)?;
                if !matches!(channel.as_str(), "cyanred" | "magentagreen" | "yellowblue") {
                    return None;
                }
                Some(r.to_string())
            }
            _ => return None,
        };
        Some(Adjust { channel, delta, range })
    }
}

impl Adjust {
    /// The bridge message for this step, as a plain JSON value.
    fn message(&self) -> NValue {
        let mut pairs = vec![
            ("type", NValue::Str("adjust".into())),
            ("channel", NValue::Str(self.channel.clone())),
            ("delta", NValue::Int(self.delta as i64)),
        ];
        if let Some(range) = &self.range {
            pairs.push(("range", NValue::Str(range.clone())));
        }
        NValue::object(pairs.into_iter().map(|(k, v)| (k.to_string(), v)))
    }
}

/// The typed actions this program understands.
#[derive(Debug)]
enum PsAction {
    Adjust(Adjust),
    /// Raw batchPlay descriptor(s), forwarded untouched.
    Raw(NValue),
    Script(String),
}

impl remapme::UserActions for PsAction {
    fn namespaces() -> &'static [&'static str] {
        &["batchplay", "script"]
    }

    fn parse(namespace: &str, payload: &NValue) -> Option<Self> {
        match namespace {
            "batchplay" => match payload {
                // Typed form: decode into the struct (also the load-time check).
                NValue::Object(o) if o.contains_key("channel") => {
                    Adjust::decode(payload).map(PsAction::Adjust)
                }
                // Raw descriptor(s).
                NValue::Object(_) | NValue::Vec(_) => Some(PsAction::Raw(payload.clone())),
                _ => None,
            },
            "script" => match payload {
                NValue::Str(s) => Some(PsAction::Script(s.clone())),
                _ => None,
            },
            _ => None,
        }
    }
}

fn main() {
    remapme::builder()
        .config_loader(load_config_document)
        .on_actions(|action| match action {
            PsAction::Adjust(adj) => deliver(adj.message()),
            PsAction::Raw(payload) => deliver(NValue::object([
                ("type".to_string(), NValue::Str("batchplay".into())),
                ("commands".to_string(), match payload {
                    NValue::Vec(_) => payload,
                    other => NValue::Vec(vec![other]),
                }),
            ])),
            PsAction::Script(script) => handle_script(&script),
        })
        .spawn();
}

fn handle_script(_path: &str) {}

/// Replace this with the send side of your Photoshop bridge. The message
/// is a plain config document value; its `Display` is JSON text.
fn deliver(message: NValue) {
    println!("{message}");
}

/// Lower-cased, separator-free channel name understood by the plugin.
fn channel_name(name: &str) -> Option<&'static str> {
    let key: String = name
        .chars()
        .filter(|c| !matches!(c, '_' | '-' | ' '))
        .collect::<String>()
        .to_ascii_lowercase();
    Some(match key.as_str() {
        "hue" => "hue",
        "saturation" | "sat" => "saturation",
        "lightness" | "light" | "brightness" => "lightness",
        "cyanred" | "cyan" | "red" => "cyanred",
        "magentagreen" | "magenta" | "green" => "magentagreen",
        "yellowblue" | "yellow" | "blue" => "yellowblue",
        "exposure" | "ev" => "exposure",
        "offset" => "offset",
        "gamma" | "gammacorrection" => "gamma",
        _ => return None,
    })
}

fn range_name(range: &str) -> Option<&'static str> {
    Some(match range.trim().to_ascii_lowercase().as_str() {
        "shadow" | "shadows" => "shadows",
        "midtone" | "midtones" | "mid" => "midtones",
        "highlight" | "highlights" | "high" => "highlights",
        _ => return None,
    })
}

// ---- config loading (host-side ntek embedding) ---------------------------
// Remapme is format-agnostic; this host program owns the ntek engine that
// evaluates config.ntek (constructors for registered namespaces, `include`
// merging) and converts the result into remapme's document `Value`.

fn load_config_document(
    path: &std::path::Path,
    namespaces: &[String],
) -> Result<remapme::Value, String> {
    let doc = read_document(path, &mut Vec::new(), namespaces)?;
    Ok(convert(&doc))
}

fn read_document(
    path: &std::path::Path,
    stack: &mut Vec<std::path::PathBuf>,
    namespaces: &[String],
) -> Result<ntek::Value, String> {
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if stack.contains(&key) {
        return Err(format!("{}: included twice (include loop)", path.display()));
    }
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let engine = ntek_engine(namespaces);
    let script = engine
        .compile_at(&text, path)
        .map_err(|e| render_err(&e, &text, path))?;
    let mut doc = engine
        .call_fn(&script, "config", vec![])
        .map_err(|e| render_err(&e, &text, path))?;
    let dir = path.parent().unwrap_or(std::path::Path::new(".")).to_path_buf();
    let ntek::Value::Object(ref mut obj) = doc else {
        return Err(format!(
            "{}: config() must return an object, got {}",
            path.display(),
            doc.type_of()
        ));
    };
    let mut includes = Vec::new();
    match obj.fields.remove("include") {
        None => {}
        Some(ntek::Value::Vec(items)) => {
            for item in items {
                match item {
                    ntek::Value::Str(s) => {
                        let p = std::path::Path::new(&s);
                        includes.push(if p.is_absolute() { p.to_path_buf() } else { dir.join(p) });
                    }
                    other => {
                        return Err(format!(
                            "{}: include entries must be strings, found {other}",
                            path.display()
                        ))
                    }
                }
            }
        }
        Some(other) => {
            return Err(format!(
                "{}: `include` must be an array of file names, found {other}",
                path.display()
            ))
        }
    }
    stack.push(key);
    let mut merged = ntek::Value::json_object(Vec::<(&str, ntek::Value)>::new());
    for inc in includes {
        let inc_doc = read_document(&inc, stack, namespaces)?;
        merge_values(&mut merged, inc_doc);
    }
    stack.pop();
    merge_values(&mut merged, doc);
    Ok(merged)
}

fn merge_values(base: &mut ntek::Value, over: ntek::Value) {
    match (base, over) {
        (ntek::Value::Object(b), ntek::Value::Object(o)) => {
            for (k, v) in o.fields {
                if let Some(existing) = b.fields.get_mut(&k) {
                    merge_values(existing, v);
                } else {
                    b.fields.insert(k, v);
                }
            }
        }
        (b, o) => *b = o,
    }
}

fn convert(v: &ntek::Value) -> remapme::Value {
    match v {
        ntek::Value::Null | ntek::Value::Void => remapme::Value::Null,
        ntek::Value::Bool(b) => remapme::Value::Bool(*b),
        ntek::Value::Int(n) => remapme::Value::Int(*n),
        ntek::Value::Float(x) => remapme::Value::Float(*x),
        ntek::Value::Str(s) => remapme::Value::Str(s.clone()),
        ntek::Value::Vec(items) => {
            remapme::Value::Vec(items.iter().map(convert).collect())
        }
        ntek::Value::Object(o) => remapme::Value::Object(
            o.fields.iter().map(|(k, v)| (k.clone(), convert(v))).collect(),
        ),
        ntek::Value::Option(o) => o.as_ref().map_or(remapme::Value::Null, |b| convert(b)),
        ntek::Value::Result(r) => match r {
            Ok(v) | Err(v) => convert(v),
        },
        ntek::Value::Enum(_, variant) => remapme::Value::Str(variant.clone()),
        ntek::Value::Type(t) => remapme::Value::Str(t.to_string()),
        ntek::Value::Function(_) => remapme::Value::Str("<fn>".into()),
        ntek::Value::Host(_) | ntek::Value::Js(_) => remapme::Value::Str(v.to_string()),
        // inert `defer name(args)` capture; a dispatching host turns it
        // into an action marker before it reaches a document
        ntek::Value::Deferred { .. } => remapme::Value::Str(v.to_string()),
    }
}

fn render_err(e: &ntek::Error, text: &str, path: &std::path::Path) -> String {
    match e.span {
        Some(_) => e.render(text, &path.display().to_string()),
        None => format!("{}: {e}", path.display()),
    }
}

fn user_action_value(name: &str, payload: ntek::Value) -> ntek::Value {
    ntek::Value::json_object([
        ("__remapme_action", ntek::Value::Str(name.to_string())),
        ("payload", payload),
    ])
}

fn constructor_name(name: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    let first_ok = lower.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    let rest_ok = lower.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    const RESERVED: &[&str] = &[
        "print", "format", "typeof", "int", "float", "str", "serialize",
        "serialize_pretty", "json_parse", "decode", "deserialize",
        "let", "const", "fn", "return", "if", "else", "for", "in", "while",
        "json", "true", "false", "match", "enum", "import",
    ];
    (first_ok && rest_ok && !RESERVED.contains(&lower.as_str())).then_some(lower)
}

fn ntek_engine(namespaces: &[String]) -> ntek::Engine {
    let mut engine = ntek::Engine::new();
    engine.set_limits(ntek::Limits {
        max_steps: Some(2_000_000),
        max_duration: Some(std::time::Duration::from_secs(2)),
        ..ntek::Limits::default()
    });
    let mut seen = std::collections::HashSet::new();
    for name in namespaces {
        let Some(lower) = constructor_name(name) else { continue };
        if !seen.insert(lower.clone()) {
            continue;
        }
        engine.register_fn(&lower.clone(), move |payload: ntek::Value| {
            user_action_value(&lower, payload)
        });
    }
    engine
}

#[cfg(test)]
mod tests {
    use super::{Adjust, NValue, PsAction};
    use remapme::UserActions;

    fn obj(fields: Vec<(&str, NValue)>) -> NValue {
        NValue::object(
            fields
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect::<Vec<_>>(),
        )
    }

    fn s(text: &str) -> NValue {
        NValue::Str(text.into())
    }

    fn adjust(channel: &str, delta: i64) -> NValue {
        obj(vec![("channel", s(channel)), ("delta", NValue::Int(delta))])
    }

    #[test]
    fn typed_payloads_decode_into_the_struct() {
        // canonical names, aliases resolved at decode time
        for (written, canonical) in [
            ("hue", "hue"),
            ("Light_ness", "lightness"),
            ("EV", "exposure"),
            ("gamma_correction", "gamma"),
            ("magenta", "magentagreen"),
        ] {
            match PsAction::parse("batchplay", &adjust(written, 1)) {
                Some(PsAction::Adjust(a)) => assert_eq!(a.channel, canonical),
                other => panic!("expected Adjust for {written}, got {other:?}"),
            }
        }
        // full message shape, with range
        let payload = obj(vec![
            ("channel", s("cyan")),
            ("delta", NValue::Int(2)),
            ("range", s("shadows")),
        ]);
        match PsAction::parse("batchplay", &payload) {
            Some(PsAction::Adjust(a)) => {
                assert_eq!(a, Adjust {
                    channel: "cyanred".into(),
                    delta: 2,
                    range: Some("shadows".into()),
                });
                assert_eq!(
                    a.message(),
                    obj(vec![
                        ("type", s("adjust")),
                        ("channel", s("cyanred")),
                        ("delta", NValue::Int(2)),
                        ("range", s("shadows")),
                    ])
                );
                // and it displays as JSON text, no serde involved
                assert_eq!(
                    format!("{}", a.message()),
                    r#"{"channel": "cyanred", "delta": 2, "range": "shadows", "type": "adjust"}"#
                );
            }
            other => panic!("expected Adjust, got {other:?}"),
        }
    }

    #[test]
    fn raw_descriptors_pass_through() {
        let payload = obj(vec![("_obj", s("copyMerged"))]);
        match PsAction::parse("batchplay", &payload) {
            Some(PsAction::Raw(v)) => assert_eq!(v, payload),
            other => panic!("expected Raw, got {other:?}"),
        }
    }

    #[test]
    fn bad_payloads_are_rejected() {
        // missing delta
        assert!(PsAction::parse("batchplay", &obj(vec![("channel", s("hue"))])).is_none());
        // str delta / unknown channel / range on a non-color channel
        assert!(PsAction::parse(
            "batchplay",
            &obj(vec![("channel", s("hue")), ("delta", s("up"))])
        )
        .is_none());
        assert!(PsAction::parse("batchplay", &adjust("opacity", 1)).is_none());
        assert!(PsAction::parse(
            "batchplay",
            &obj(vec![
                ("channel", s("hue")),
                ("delta", NValue::Int(1)),
                ("range", s("shadows")),
            ])
        )
        .is_none());
        // strings are no longer payloads
        assert!(PsAction::parse("batchplay", &s("hue:-1")).is_none());
        assert!(PsAction::parse("batchplay", &NValue::Int(3)).is_none());
    }
}
