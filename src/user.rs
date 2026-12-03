//! User-space actions: namespaces that the host program registers, e.g.
//! `batchplay:` or `obs:`.
//!
//! A binding such as `"Hue|batchplay:hue:-1"` is turned into
//! `Action::UserEvent { name: "batchplay", payload: "hue:-1" }` only when the
//! namespace was registered with [`crate::Builder::on_action`] or
//! [`crate::Builder::on_actions`]. Unregistered prefixes still parse as
//! ordinary send strings, so a URL or `C:\path` keeps working without an
//! escape hatch.

use std::collections::HashMap;
use std::sync::OnceLock;

/// A low-level user-space action delivered to a
/// [`crate::Builder::on_action`] handler. If you want a typed `match`, use
/// [`UserActions`] with [`crate::Builder::on_actions`] instead.
#[derive(Clone, Debug)]
pub struct ActionEvent {
    /// Registered namespace, lower-cased: `batchplay`, `obs`, ...
    pub name: String,
    /// Everything after the first `:`, trimmed.
    pub payload: String,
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
/// [`crate::Builder::on_actions`]:
///
/// ```no_run
/// use remapme::UserActions;
///
/// enum AppAction {
///     Batchplay(String),
///     Mute,
/// }
///
/// impl UserActions for AppAction {
///     fn namespaces() -> &'static [&'static str] {
///         &["batchplay", "mute"]
///     }
///
///     fn parse(namespace: &str, payload: &str) -> Option<Self> {
///         Some(match namespace {
///             "batchplay" => AppAction::Batchplay(payload.to_string()),
///             "mute" => AppAction::Mute,
///             _ => return None,
///         })
///     }
/// }
///
/// remapme::builder()
///     .on_actions(|action| match action {
///         AppAction::Batchplay(payload) => println!("{payload}"),
///         AppAction::Mute => {}
///     })
///     .spawn();
/// ```
pub trait UserActions: Sized + Send + 'static {
    /// Config prefixes this enum handles. `["batchplay", "obs"]` means the
    /// bindings `batchplay:...` and `obs:...` become user actions.
    fn namespaces() -> &'static [&'static str];

    /// Build a variant from a registered namespace and its payload (the text
    /// after the first `:`). Return `None` to ignore an unparseable payload.
    fn parse(namespace: &str, payload: &str) -> Option<Self>;
}

pub(crate) type Handler = Box<dyn Fn(ActionEvent) + Send + Sync + 'static>;

static HANDLERS: OnceLock<HashMap<String, Handler>> = OnceLock::new();

/// Installs the registry exactly once, before the first config load.
pub(crate) fn install(handlers: HashMap<String, Handler>) -> Result<(), ()> {
    HANDLERS.set(handlers).map_err(|_| ())
}

/// Namespaces in the same order/lower-case form used by the config parser.
pub(crate) fn names() -> Vec<String> {
    HANDLERS
        .get()
        .map(|h| h.keys().cloned().collect())
        .unwrap_or_default()
}

/// Runs the handler for `name`. Called on the action worker thread, never from
/// the keyboard hook.
pub(crate) fn dispatch(name: &str, payload: &str, exe: Option<&str>, layer: u8, key: u32) {
    let Some(handlers) = HANDLERS.get() else {
        return;
    };
    let Some(handler) = handlers.get(name) else {
        return;
    };
    handler(ActionEvent {
        name: name.to_string(),
        payload: payload.to_string(),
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
