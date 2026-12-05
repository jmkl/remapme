//! Photoshop `batchplay:` actions, implemented in userspace.
//!
//! The remapper no longer knows about Photoshop. It only knows the namespace
//! `batchplay`, which is registered here with `Builder::on_action`. Every
//! binding such as
//!
//! ```toml
//! Numpad1 = "Hue -|batchplay:hue:-1"
//! ```
//!
//! arrives in [`handle`] as a [`remapme::UserAction`] with
//! `name = "batchplay"` and `payload = "hue:-1"`.
//!
//! Two payload forms are accepted:
//!
//! * `{...}` or `[{...}]` — raw batchPlay descriptor(s), forwarded as-is.
//! * `<channel>:<delta>` — read the selected adjustment layer, add `delta`,
//!   clamp it and write it back. Used by knob bindings, because a knob only
//!   ever knows "one step up/down", never the current value.
//!
//! Channels: `hue`, `saturation` (`sat`), `lightness` (`light`) for a
//! Hue/Saturation layer; `cyanred`, `magentagreen`, `yellowblue` (`cyan`,
//! `magenta`, `yellow`) for a Color Balance layer; `exposure` (`ev`), `offset`,
//! `gamma` for an Exposure layer. Color Balance channels may end in `@shadows`
//! or `@highlights`; the default is midtones.
//!
//! `deliver` just prints the message. Replace it with the write side of your
//! WebSocket to the QuickRestore UXP plugin, which runs it inside
//! `core.executeAsModal` on the Photoshop side.

use serde_json::{Value, json};

/// The typed actions this program understands.
enum PsAction {
    Batchplay(String),
    Script(String),
}

impl remapme::UserActions for PsAction {
    fn namespaces() -> &'static [&'static str] {
        &["batchplay","script"]
    }

    fn parse(namespace: &str, payload: &str) -> Option<Self> {
        match namespace {
            "batchplay" => Some(PsAction::Batchplay(payload.to_string())),
            "script" => Some(PsAction::Script(payload.to_string())),
            _ => None,
        }
    }
}

fn main() {
    remapme::builder()
        .on_actions(|action| match action {
            PsAction::Batchplay(payload) => handle_batchplay(&payload),
            PsAction::Script(script) => handle_script(&script),
        })
        .spawn();
}

fn handle_script(path:&str){

}
/// Runs on the action worker thread, so blocking here does not freeze the
/// keyboard hook.
fn handle_batchplay(payload: &str) {
    match build(payload) {
        Ok(message) => deliver(message),
        Err(e) => eprintln!("batchplay: {e}"),
    }
}

/// Replace this with the send side of your Photoshop bridge.
fn deliver(message: Value) {
    println!("{message}");
}

fn build(cmd: &str) -> Result<Value, String> {
    let t = cmd.trim();
    if t.is_empty() {
        return Err("expected a batchPlay command".into());
    }

    // Raw action descriptor(s): hand them to `action.batchPlay` untouched.
    if t.starts_with('{') || t.starts_with('[') {
        let v: Value =
            serde_json::from_str(t).map_err(|e| format!("invalid batchPlay JSON: {e}"))?;
        let commands = match v {
            Value::Array(a) => Value::Array(a),
            other => json!([other]),
        };
        return Ok(json!({ "type": "batchplay", "commands": commands }));
    }

    // `channel:delta[@range]`
    let (channel, rest) = t
        .split_once(':')
        .ok_or("expected `batchplay:<channel>:<delta>` or a JSON descriptor")?;
    let (delta, range) = match rest.split_once('@') {
        Some((d, r)) => (d, Some(r)),
        None => (rest, None),
    };
    let channel =
        channel_name(channel).ok_or_else(|| format!("unknown channel `{}`", channel.trim()))?;
    let delta: i32 = delta
        .trim()
        .parse()
        .map_err(|_| format!("delta must be a whole number, got `{}`", delta.trim()))?;

    let mut msg = json!({ "type": "adjust", "channel": channel, "delta": delta });
    if let Some(r) = range {
        let r = range_name(r)?;
        if !matches!(channel, "cyanred" | "magentagreen" | "yellowblue") {
            return Err(format!("`@{r}` only applies to color balance channels"));
        }
        msg["range"] = json!(r);
    }
    Ok(msg)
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

fn range_name(range: &str) -> Result<&'static str, String> {
    Ok(match range.trim().to_ascii_lowercase().as_str() {
        "shadow" | "shadows" => "shadows",
        "midtone" | "midtones" | "mid" => "midtones",
        "highlight" | "highlights" | "high" => "highlights",
        other => return Err(format!("unknown tonal range `{other}`")),
    })
}

#[cfg(test)]
mod tests {
    use super::build;
    use serde_json::json;

    #[test]
    fn knob_steps_round_trip() {
        assert_eq!(
            build("hue:-1").unwrap(),
            json!({ "type": "adjust", "channel": "hue", "delta": -1 })
        );
        assert_eq!(
            build("Light_ness:+1").unwrap(),
            json!({ "type": "adjust", "channel": "lightness", "delta": 1 })
        );
        assert_eq!(
            build("magenta:1@highlights").unwrap(),
            json!({ "type": "adjust", "channel": "magentagreen", "delta": 1, "range": "highlights" })
        );
        assert_eq!(
            build("EV:-2").unwrap(),
            json!({ "type": "adjust", "channel": "exposure", "delta": -2 })
        );
        assert_eq!(
            build("gamma_correction:+1").unwrap(),
            json!({ "type": "adjust", "channel": "gamma", "delta": 1 })
        );
    }

    #[test]
    fn raw_descriptor_is_wrapped_as_a_list() {
        let msg = build(r#"{"_obj":"copyMerged"}"#).unwrap();
        assert_eq!(msg["type"], "batchplay");
        assert_eq!(msg["commands"], json!([{ "_obj": "copyMerged" }]));
    }

    #[test]
    fn bad_commands_are_rejected() {
        assert!(build("").is_err());
        assert!(build("hue").is_err());
        assert!(build("hue:up").is_err());
        assert!(build("opacity:-1").is_err());
        assert!(build("hue:1@shadows").is_err());
        assert!(build(r#"{"_obj": }"#).is_err());
    }
}
