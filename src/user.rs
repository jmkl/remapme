//! User-space actions: namespaces that the host program registers, e.g.
//! `batchplay` or `obs`.
//!
//! In the config script a user action is a *constructor call*, not a
//! string: registering the namespace `batchplay` makes
//! `batchplay({ channel: "hue", delta: -1 })` callable inside `config()`.
//! The call evaluates to a marker value carrying the namespace and the
//! payload as a typed JSON value (`ntek::Value`), which the config loader
//! turns into `Action::UserEvent`. No string splitting is involved: the
//! payload's shape is whatever the config author wrote, `ntek` type-checks
//! the call against the constructor's signature when the config is
//! compiled, and [`UserActions::parse`] additionally validates it when the
//! config is loaded (see [`crate::Builder::on_actions`]).
//!
//! The legacy hand-written table form `{ key: "batchplay", value: {...} }`
//! is also accepted, with `value` any JSON value. Plain string actions
//! such as `"batchplay:hue:-1"` are no longer dispatched to user actions.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

/// A low-level user-space action delivered to a
/// [`crate::Builder::on_action`] handler. If you want a typed `match`, use
/// [`UserActions`] with [`crate::Builder::on_actions`] instead.
#[derive(Clone, Debug)]
pub struct ActionEvent {
    /// Registered namespace, lower-cased: `batchplay`, `obs`, ...
    pub name: String,
    /// The value passed to the namespace's constructor call in the config
    /// script, as a typed config document value (object, array, string,
    /// number, ...).
    pub payload: crate::config::Value,
    /// Foreground executable that was active when the key fired, if known.
    pub exe: Option<String>,
    /// Active layer (0 = base, 1..=15 = `M1`..`M15`) when the key fired.
    pub layer: u8,
    /// Virtual-key code of the key that fired the binding.
    pub key: u32,
}

/// Turns config namespaces into your own typed action enum.
///
/// Implement this on a local enum, then pass a handler to
/// [`crate::Builder::on_actions`]. Registering the namespaces also makes a
/// constructor function of each name callable from the config script:
///
/// ```no_run
/// use remapme::{UserActions, Value};
///
/// /// What `batchplay({...})` carries in the config script, as a struct.
/// struct BatchplayPayload {
///     channel: String,
///     delta: i64,
/// }
///
/// enum AppAction {
///     Batchplay(BatchplayPayload),
///     Mute,
/// }
///
/// impl UserActions for AppAction {
///     fn namespaces() -> &'static [&'static str] {
///         &["batchplay", "mute"]
///     }
///
///     fn parse(namespace: &str, payload: &Value) -> Option<Self> {
///         Some(match namespace {
///             "batchplay" => {
///                 // Decode the typed payload into the struct; anything
///                 // else is rejected (a load-time warning, see above).
///                 let Value::Object(o) = payload else { return None };
///                 let channel = match o.get("channel") {
///                     Some(Value::Str(s)) => s.clone(),
///                     _ => return None,
///                 };
///                 let delta = match o.get("delta") {
///                     Some(Value::Int(n)) => *n,
///                     _ => return None,
///                 };
///                 AppAction::Batchplay(BatchplayPayload { channel, delta })
///             }
///             "mute" => AppAction::Mute,
///             _ => return None,
///         })
///     }
/// }
///
/// remapme::builder()
///     .on_actions(|action| match action {
///         AppAction::Batchplay(p) => println!("{} {}", p.channel, p.delta),
///         AppAction::Mute => {}
///     })
///     .spawn();
/// // In config.ntek this then works:
/// //   F13: { label: "Hue -1", action: batchplay({ channel: "hue", delta: -1 }) }
/// ```
pub trait UserActions: Sized + Send + 'static {
    /// Config constructor names this enum handles: `["batchplay", "obs"]`
    /// makes `batchplay(...)` / `obs(...)` callable in the config script.
    fn namespaces() -> &'static [&'static str];

    /// Build a variant from a registered namespace and the typed payload
    /// value the config script passed to its constructor. Return `None`
    /// for a payload this action cannot handle.
    ///
    /// For enums registered with [`crate::Builder::on_actions`] this runs
    /// twice: once when the config is loaded (a `None` there makes the
    /// binding a load-time warning and it is skipped) and once when the
    /// key actually fires.
    fn parse(namespace: &str, payload: &crate::config::Value) -> Option<Self>;
}

pub(crate) type Handler = Box<dyn Fn(ActionEvent) + Send + Sync + 'static>;

/// Load-time payload check for one namespace (see [`UserActions::parse`]).
pub(crate) type Validator =
    Arc<dyn Fn(&crate::config::Value) -> bool + Send + Sync + 'static>;

/// Host-provided config loader: evaluates the config file at `path`
/// (with the given registered namespaces available as constructor calls)
/// into a format-agnostic document. Installed by `Builder::config_loader`.
pub(crate) type ConfigLoader = Arc<
    dyn Fn(&std::path::Path, &[String]) -> Result<crate::config::Value, String>
        + Send
        + Sync
        + 'static,
>;

static HANDLERS: OnceLock<HashMap<String, Handler>> = OnceLock::new();
static VALIDATORS: OnceLock<HashMap<String, Validator>> = OnceLock::new();
static CONFIG_LOADER: OnceLock<ConfigLoader> = OnceLock::new();

/// Installs the registries exactly once, before the first config load.
pub(crate) fn install(
    handlers: HashMap<String, Handler>,
    validators: HashMap<String, Validator>,
    loader: Option<ConfigLoader>,
) -> Result<(), ()> {
    HANDLERS.set(handlers).map_err(|_| ())?;
    let _ = VALIDATORS.set(validators);
    if let Some(loader) = loader {
        let _ = CONFIG_LOADER.set(loader);
    }
    Ok(())
}

/// The host-provided config loader, if one was configured.
pub(crate) fn loader() -> Option<ConfigLoader> {
    CONFIG_LOADER.get().map(Arc::clone)
}

/// Namespaces in the same order/lower-case form used by the config parser.
pub(crate) fn names() -> Vec<String> {
    HANDLERS
        .get()
        .map(|h| h.keys().cloned().collect())
        .unwrap_or_default()
}

/// Load-time payload validators, by (lower-cased) namespace.
pub(crate) fn validators() -> Vec<(String, Validator)> {
    VALIDATORS
        .get()
        .map(|m| m.iter().map(|(k, v)| (k.clone(), Arc::clone(v))).collect())
        .unwrap_or_default()
}

/// Runs the handler for `name`. Called on the action worker thread, never from
/// the keyboard hook.
pub(crate) fn dispatch(name: &str, payload: &crate::config::Value, exe: Option<&str>, layer: u8, key: u32) {
    let Some(handlers) = HANDLERS.get() else {
        return;
    };
    let Some(handler) = handlers.get(name) else {
        return;
    };
    handler(ActionEvent {
        name: name.to_string(),
        payload: payload.clone(),
        exe: exe.map(str::to_owned),
        layer,
        key,
    });
}

/// A namespace is a plain identifier and may not shadow a built-in prefix.
pub(crate) fn valid_namespace(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !lower.is_empty()
        && lower
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && !matches!(lower.as_str(), "sound" | "run" | "call" | "none")
}
