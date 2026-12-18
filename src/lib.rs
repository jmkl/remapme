#![windows_subsystem = "windows"]
// edition 2024 warns about every unsafe call inside `unsafe fn`; this is a Win32 shell, so silence it
#![allow(unsafe_op_in_unsafe_fn)]
#![allow(unused_imports)]

mod config;
mod menu;
mod overlay;
mod send;
mod state;
mod user;
pub use menu::tray_tip;

use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering},
        mpsc,
    },
    thread,
};
pub use config::Value;
pub use config::OverlayLayout;
pub use overlay::view::{Row as OverlayRow, View as OverlayView};
pub use send::NAMED_KEYS;
pub use user::{ActionEvent, UserActions};

use config::{Action, BASE, Binding, layer_name};
use state::*;
use windows::{
    Win32::{
        Foundation::{
            COLORREF, CloseHandle, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
        },
        Graphics::Gdi::*,
        System::{
            LibraryLoader::{GetModuleHandleW, GetProcAddress},
            Threading::{
                OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                QueryFullProcessImageNameW,
            },
        },
        UI::{
            Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
            HiDpi::GetDpiForSystem,
            Shell::{
                NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
                Shell_NotifyIconW,
            },
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, Result, s, w},
};

// ---------------------------------------------------------- hook / dispatch

fn dispatch(b: Arc<Binding>, exe: &Option<String>, layer: u8, vk: u32) {
    if let Some(tx) = TX.get() {
        let ctx = format!(
            "{} [{}]",
            exe.as_deref().unwrap_or("default"),
            layer_name(layer)
        );
        let _ = tx.send(Job {
            binding: b,
            ctx,
            exe: exe.clone(),
            layer,
            vk,
        });
    }
    post_overlay(vk);
}

/// Switches layer `n` on for as long as `vk` is held (QMK's MO).
fn hold_layer(rt: &mut state::Runtime, vk: u32, n: u8) {
    rt.held.insert(vk);
    rt.mo.insert(vk, n);
    rt.layers |= layer_bit(n);
}

/// Returns true if the key event must be swallowed.
fn handle(vk: u32, down: bool) -> bool {
    // ---- key up
    if !down {
        let Ok(mut guard) = RT.lock() else {
            return false;
        };
        let Some(rt) = guard.as_mut() else {
            return false;
        };
        if rt.paused {
            return false;
        }
        if !rt.held.remove(&vk) {
            return false; // we never swallowed the down, let the up through
        }
        // MO keys never send anything; releasing them closes their layer again
        if let Some(n) = rt.mo.remove(&vk) {
            rt.layers &= !layer_bit(n);
            post_overlay(0);
        }
        return true;
    }

    // ---- key down
    // Take only what we need from the runtime, then resolve the foreground
    // process *outside* the lock: opening/querying a process can be slow, and
    // the host's UI thread takes this same lock for pause toggles. Holding it
    // across `OpenProcess` can stall the host (and its tray menu).
    let (cfg, layers, repeat) = {
        let Ok(mut guard) = RT.lock() else {
            return false;
        };
        let Some(rt) = guard.as_mut() else {
            return false;
        };
        if rt.paused {
            return false;
        }
        let cfg = rt.cfg.clone();
        let repeat = rt.held.contains(&vk);

        // MO key from [settings] (mod1 = "F24", m5 = "F20", ...): always global
        if let Some(n) = cfg.mo_keys.get(&vk).copied() {
            if !repeat {
                hold_layer(rt, vk, n);
                post_overlay(0);
            }
            return true;
        }
        (cfg, effective(rt), repeat)
    };

    let exe = foreground_exe();
    let Some(b) = cfg.lookup(exe.as_deref(), layers, vk) else {
        return false; // not bound here: pass the key through untouched
    };

    // MO key bound in this layer (M3 = "call:mo5"): hold layer 5, send nothing
    if let Action::Mo(n) = &b.action {
        if !repeat {
            if let Ok(mut guard) = RT.lock() {
                if let Some(rt) = guard.as_mut() {
                    if rt.paused {
                        return false;
                    }
                    hold_layer(rt, vk, *n);
                }
            }
            post_overlay(0);
        }
        return true;
    }

    {
        let Ok(mut guard) = RT.lock() else {
            return false;
        };
        let Some(rt) = guard.as_mut() else {
            return false;
        };
        if rt.paused {
            return false;
        }
        rt.held.insert(vk);
    }
    if repeat && !b.repeat {
        return true;
    }
    dispatch(b, &exe, active_layer(layers), vk);
    true
}

/// The numeric keypad reports VK_NUMPADn only while NumLock is on; with NumLock off the same
/// physical keys come through as End/Down/PgDn/Left/... (the navigation-cluster VKs).
/// The scan code is the same either way, and the real nav cluster is flagged "extended",
/// so: keypad scan code + not extended  =>  treat as VK_NUMPADn.
fn normalize_vk(vk: u32, scan: u32, flags: u32) -> u32 {
    if flags & LLKHF_EXTENDED.0 == 0 {
        let n = match scan {
            0x52 => 0,
            0x4F => 1,
            0x50 => 2,
            0x51 => 3,
            0x4B => 4,
            0x4C => 5,
            0x4D => 6,
            0x47 => 7,
            0x48 => 8,
            0x49 => 9,
            _ => return vk,
        };
        return 0x60 + n;
    }
    vk
}

unsafe extern "system" fn ll_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        if kb.flags.0 & LLKHF_INJECTED.0 == 0 {
            let msg = wparam.0 as u32;
            let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
            let up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
            let vk = normalize_vk(kb.vkCode, kb.scanCode, kb.flags.0);
            if (down || up) && handle(vk, down) {
                return LRESULT(1);
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    post_overlay(0); // foreground window changed
}

/// Latches a layer without a key being held: base -> M1 -> M2 -> base. A held
/// MO key still takes precedence; the latch survives, so the layer falls back
/// to it when the key is released.
fn cycle_layer() {
    let Ok(mut guard) = RT.lock() else {
        return;
    };
    let Some(rt) = guard.as_mut() else {
        return;
    };
    rt.latch = match active_layer(rt.latch) {
        0 => layer_bit(1),
        1 => layer_bit(2),
        _ => 0,
    };
    drop(guard); // post_overlay pumps window messages -> must not hold the lock
    post_overlay(0);
}

/// Forces the latched layer (0..=15), dropping any MO layer still held —
/// useful after a missed key-up left one stuck. Key-up of the stuck key still
/// clears its entry, so it does not leak into the next press.
fn set_layer(n: u8) {
    let Ok(mut guard) = RT.lock() else {
        return;
    };
    let Some(rt) = guard.as_mut() else {
        return;
    };
    rt.latch = if n == 0 { 0 } else { layer_bit(n) };
    rt.layers = 0;
    drop(guard);
    post_overlay(0);
}

// ------------------------------------------------------------------- worker

fn worker(rx: mpsc::Receiver<Job>) {
    for job in rx {
        let b = &job.binding;
        menu::tray_tip(&format!("{} - {}", job.ctx, b.label));
        match &b.action {
            Action::None => {}
            Action::Send(steps) => send::send_steps(steps),
            Action::Sound(p) => send::play_sound(p),
            Action::UserEvent { name, payload } => {
                user::dispatch(name, payload, job.exe.as_deref(), job.layer, job.vk)
            }
            Action::Mo(_) => {} // handled in the hook while the key is held
            Action::CycleLayer => cycle_layer(),
            Action::SetLayer(n) => set_layer(*n),
            Action::Run(c) => send::run(c),
            Action::Reload => post_command(menu::ID_RELOAD),
            Action::TogglePause => post_command(menu::ID_PAUSE),
            Action::ToggleAppOnly => post_command(menu::ID_TOGGLE_APP_ONLY),
            Action::ResetModifiers => send::reset_modifiers(),
        }
    }
}

// --------------------------------------------------------------------- main
/// Directory holding the active `config.ntek` (and siblings it loads, like
/// `apps/`): the builder override once spawned, else the loaded config
/// file's directory, else the default `%USERPROFILE%\.config\remapme`.
pub fn config_dir() -> Option<PathBuf> {
    if let Some(p) = CFG_PATH.get().and_then(|p| p.parent()) {
        return Some(p.to_path_buf());
    }
    if let Some(d) = CONFIG_ROOT.get() {
        return Some(d.clone());
    }
    config_path_in(None)?.parent().map(Path::to_path_buf)
}

static CONFIG_ROOT: OnceLock<PathBuf> = OnceLock::new();

/// `<dir>\config.ntek`, created from the bundled default on first run.
/// `dir` defaults to `%USERPROFILE%\.config\remapme` (see `Builder::config_dir`).
fn config_path_in(override_dir: Option<&Path>) -> Option<PathBuf> {
    let dir = match override_dir {
        Some(d) => d.to_path_buf(),
        None => {
            let user = std::env::var("USERPROFILE").ok()?;
            Path::new(&user).join(".config").join("remapme")
        }
    };
    if let Err(err) = std::fs::create_dir_all(&dir) {
        msgbox(&format!("Can't create {}: {err}", dir.display()));
        return None;
    }
    let file = dir.join("config.ntek");
    if !file.exists() {
        if let Err(err) = std::fs::write(&file, include_str!("../config.ntek")) {
            msgbox(&format!("Can't write {}: {err}", file.display()));
            return None;
        }
    }
    Some(file)
}

// ------------------------------------------------------------- host controls

/// Reloads the remapper's configuration, like the tray's "Reload config" item.
///
/// This can be called from any thread. Loading and any warning dialogs run on
/// the remapper's window thread.
pub fn reload_config() {
    post_command(menu::ID_RELOAD);
}

/// The overlay's target geometry for the current config, in **physical
/// pixels**: the rect the built-in overlay window would occupy — size from
/// the layout (`overlay_width`/`overlay_height` for macropad;
/// `list_overlay_size`, or the content measurement of `view`, for list),
/// position from `overlay_align` on the foreground app's monitor, clamped
/// to the work area with a margin.
///
/// GUI layers usually work in logical pixels: divide `x`/`y` by `scale`
/// (system DPI / 96) for a logical-px window API and pass `w`/`h` as-is
/// to a device-px one.
///
/// `view` picks the size source — pass the view you are painting (the list
/// layout measures its content with it), or `None` for the resting size.
/// Returns `None` before a config is loaded. Callable from any thread.
#[derive(Clone, Copy, Debug)]
pub struct OverlayGeometry {
    /// Physical px on the virtual screen (negative left of / above primary).
    pub x: i32,
    /// Physical px on the virtual screen.
    pub y: i32,
    /// Client size in device px, clamped to the monitor work area.
    pub w: i32,
    /// Client size in device px.
    pub h: i32,
    /// System DPI factor (DPI / 96): logical = physical / scale.
    pub scale: f32,
}

pub fn overlay_geometry(view: Option<&overlay::view::View>) -> Option<OverlayGeometry> {
    let (cfg, _, _) = state::snapshot()?;
    let (x, y, w, h) = unsafe { overlay::target_geom(&cfg, view) };
    let scale = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() } as f32 / 96.0;
    Some(OverlayGeometry {
        x,
        y,
        w,
        h,
        scale,
    })
}

/// Opens the active configuration in Notepad, like the tray's "Open config".
/// This can be called from any thread.
pub fn open_config() {
    post_command(menu::ID_OPEN);
}

/// Toggles whether key remapping is paused and returns the new paused state.
/// This can be called from any thread.
pub fn toggle_pause() -> bool {
    menu::toggle_pause()
}

/// Toggles the tray's "Always show overlay" option and returns the new state.
/// The flag changes immediately; repainting is forwarded to the window thread.
pub fn toggle_always_overlay() -> bool {
    overlay::toggle_force()
}

/// Toggles the overlay's app-only scope (the `overlay_app_only` setting)
/// and returns the new state: with it on, the overlay lists only the keys
/// the foreground app's own profile defines; default-profile keys keep
/// firing either way. A config reload resets it to the file's value.
/// Callable from any thread; the change applies on the window thread.
pub fn toggle_app_only() -> bool {
    menu::toggle_app_only()
}

/// Resync stuck modifier state in the foreground app by tapping
/// every modifier key (see `send::reset_modifiers`). The panic
/// button for apps like Photoshop that track modifiers themselves
/// and can miss a chord's key-up. Call from any thread; the taps go
/// to whatever has focus.
pub fn reset_modifiers() {
    send::reset_modifiers();
}

/// Stops the remapper, like its tray's "Exit" item. When remapme is embedded,
/// this stops only the remapper; the host application keeps running.
pub fn exit() {
    post_command(menu::ID_EXIT);
}

/// Collects user action handlers before the remapper starts.
///
/// ```no_run
/// remapme::builder()
///     .on_action("batchplay", |ev| {
///         println!("{}: {}", ev.name, ev.payload);
///     })
///     .spawn();
/// ```
pub struct Builder {
    handlers: HashMap<String, user::Handler>,
    validators: HashMap<String, user::Validator>,
    tray: bool,
    overlay: bool,
    overlay_view_cb: Option<Arc<dyn Fn(Option<OverlayView>) + Send + Sync>>,
    config_dir: Option<PathBuf>,
    config_loader: Option<user::ConfigLoader>,
}

/// Starts building a remapper with user-space actions.
pub fn builder() -> Builder {
    Builder {
        handlers: HashMap::new(),
        validators: HashMap::new(),
        tray: true,
        overlay: true,
        overlay_view_cb: None,
        config_dir: None,
        config_loader: None,
    }
}

impl Builder {
    /// Shows remapme's own notification-area icon and menu. This is enabled by
    /// default; disable it when the host application provides its own tray.
    ///
    /// The remapper still runs normally without its icon, and all tray
    /// operations remain available through the public control functions.
    ///
    /// ```no_run
    /// remapme::builder().tray(false).spawn();
    /// ```
    pub fn tray(mut self, enabled: bool) -> Self {
        self.tray = enabled;
        self
    }

    /// Shows remapme's own overlay window. Enabled by default; disable
    /// it when the host renders overlay views itself (see
    /// `on_overlay_view`). Layer tracking, publishing and all hook
    /// behavior are unaffected either way.
    ///
    /// ```no_run
    /// remapme::builder().overlay(false).spawn();
    /// ```
    pub fn overlay(mut self, enabled: bool) -> Self {
        self.overlay = enabled;
        self
    }

    /// Register a callback receiving overlay view snapshots whenever
    /// the overlay would paint: `Some(view)` = show this view,
    /// `None` = hide. Invoked on the remapper window thread — it must
    /// be cheap and non-blocking (forward the snapshot, don't render
    /// or lock long); hosts typically post it to their UI thread.
    ///
    /// ```no_run
    /// remapme::builder()
    ///     .overlay(false)
    ///     .on_overlay_view(|view| { /* forward to host UI */ })
    ///     .spawn();
    /// ```
    pub fn on_overlay_view<F>(mut self, f: F) -> Self
    where
        F: Fn(Option<OverlayView>) + Send + Sync + 'static,
    {
        self.overlay_view_cb = Some(Arc::new(f));
        self
    }

    /// Sets the directory holding `config.ntek` (and any sibling files it
    /// loads, like `apps/`). Defaults to `%USERPROFILE%\.config\remapme`.
    ///
    /// Hosts with their own config directory (QuickRestore) should pass it
    /// here so both configs live side by side; `config.ntek` is seeded from
    /// the bundled default if missing. A config file passed as argv[1]
    /// still wins over this directory.
    pub fn config_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.config_dir = Some(dir.into());
        self
    }

    /// Sets how the config file is evaluated into a [`Value`] document.
    /// Remapme is format-agnostic: the host embeds its config engine
    /// (QuickRestore uses ntek, registering one constructor per namespace
    /// so scripts can write `batchplay({ channel: "hue", delta: -1 })`)
    /// and hands back the document; remapme only walks it. The loader is
    /// called on the window thread for the initial load and every reload,
    /// with the resolved config path and the registered namespaces.
    ///
    /// Without a loader, `spawn()` fails with a message box instead of
    /// guessing a format.
    pub fn config_loader<F>(mut self, loader: F) -> Self
    where
        F: Fn(&Path, &[String]) -> std::result::Result<config::Value, String> + Send + Sync + 'static,
    {
        self.config_loader = Some(Arc::new(loader));
        self
    }

    /// Registers a namespace, e.g. `"batchplay"`. The config script can then
    /// call a constructor of that name, `batchplay({ channel: "hue", delta: -1 })`,
    /// and the resulting action is delivered to `handler` with the payload as a
    /// typed `Value`. Names are case-insensitive and cannot shadow the
    /// built-in `sound:`, `run:` or `call:` prefixes.
    ///
    /// The handler runs on the action worker thread (the same thread that
    /// sends keys and plays sounds), never inside the keyboard hook. It may
    /// block without freezing the keyboard; a slow handler delays the actions
    /// queued behind it.
    ///
    /// # Panics
    /// If `name` is empty, contains anything but ASCII letters, digits, `-`
    /// or `_`, or is one of the built-in prefixes.
    pub fn on_action(
        mut self,
        name: impl Into<String>,
        handler: impl Fn(ActionEvent) + Send + Sync + 'static,
    ) -> Self {
        let name = name.into();
        assert!(
            user::valid_namespace(&name),
            "invalid user action namespace `{name}`: use ASCII letters, digits, `-` or `_`, \
             and do not shadow sound:/run:/call:"
        );
        let lower = name.to_ascii_lowercase();
        self.validators.insert(lower.clone(), Arc::new(|_| true));
        self.handlers.insert(lower, Box::new(handler));
        self
    }

    /// Registers a typed action enum in one go. The enum implements
    /// [`UserActions`], which declares its config namespaces and how to build
    /// each variant. The handler gets the enum, so it can `match` on it.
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
    /// // In config.ntek: action: batchplay({ channel: "hue", delta: -1 })
    /// ```
    ///
    /// # Panics
    /// If one of [`UserActions::namespaces`] is empty, contains anything but
    /// ASCII letters, digits, `-` or `_`, or shadows a built-in prefix.
    pub fn on_actions<A, F>(mut self, handler: F) -> Self
    where
        A: UserActions,
        F: Fn(A) + Send + Sync + 'static,
    {
        let handler = Arc::new(handler);
        for &name in A::namespaces() {
            assert!(
                user::valid_namespace(name),
                "invalid user action namespace `{name}`: use ASCII letters, digits, `-` or `_`, \
                 and do not shadow sound:/run:/call:"
            );
            let lower = name.to_ascii_lowercase();
            // The same parse doubles as the load-time validator: a payload
            // it rejects becomes a config-load warning, not a silent no-op
            // at keypress time.
            self.validators.insert(
                lower.clone(),
                Arc::new(move |payload: &Value| A::parse(name, payload).is_some()),
            );
            let handler = Arc::clone(&handler);
            self.handlers.insert(
                lower,
                Box::new(move |ev: ActionEvent| {
                    if let Some(action) = A::parse(name, &ev.payload) {
                        handler(action);
                    }
                }),
            );
        }
        self
    }

    /// Loads the config and starts the overlay, hook and worker, plus the tray
    /// when enabled. Blocks until the message loop exits.
    pub fn spawn(self) {
        let show_tray = self.tray;
        if let Some(d) = &self.config_dir {
            let _ = CONFIG_ROOT.set(d.clone());
        }
        if user::install(self.handlers, self.validators, self.config_loader).is_err() {
            msgbox("remapme::spawn() can only be called once");
            return;
        }
        run_app(
            show_tray,
            self.config_dir.as_deref(),
            self.overlay,
            self.overlay_view_cb.clone(),
        );
    }
}

/// Starts the remapper with the bundled config and no user actions.
/// For user actions, use [`builder`] instead.
pub fn spawn() {
    builder().spawn();
}

/// Loads and converts the config at `path` through the host-provided
/// loader (see `Builder::config_loader`). Used for the initial load and
/// tray reloads alike.
pub(crate) fn load_config(
    path: &Path,
) -> std::result::Result<(config::Config, Vec<String>), String> {
    let Some(loader) = user::loader() else {
        return Err(
            "no config loader configured (Builder::config_loader)".to_string(),
        );
    };
    let doc = loader(path, &user::names())?;
    let dir = path.parent().unwrap_or(Path::new("."));
    config::from_document(&doc, dir, &user::names(), &user::validators())
}

fn run_app(
    show_tray: bool,
    config_dir: Option<&Path>,
    overlay_enabled: bool,
    view_cb: Option<Arc<dyn Fn(Option<OverlayView>) + Send + Sync>>,
) {
    let path = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .or_else(|| config_path_in(config_dir))
        .unwrap_or_else(|| PathBuf::from("config.ntek"));

    let (cfg, warnings) = match load_config(&path) {
        Ok(loaded) => loaded,
        Err(e) => {
            msgbox(&e);
            return;
        }
    };
    if !warnings.is_empty() {
        warnbox(&format!(
            "Some settings or bindings were ignored:\n\n{}",
            warnings.join("\n")
        ));
    }
    let _ = CFG_PATH.set(path);

    let (tx, rx) = mpsc::channel();
    let _ = TX.set(tx);
    thread::spawn(move || worker(rx));

    *RT.lock().unwrap() = Some(Runtime {
        cfg: Arc::new(cfg),
        layers: 0,
        mo: HashMap::new(),
        latch: 0,
        held: HashSet::new(),
        paused: false,
    });

    if let Err(e) = unsafe { run(show_tray, overlay_enabled, view_cb) } {
        msgbox(&e.to_string());
    }
}

unsafe fn run(
    show_tray: bool,
    overlay_enabled: bool,
    view_cb: Option<Arc<dyn Fn(Option<OverlayView>) + Send + Sync>>,
) -> Result<()> {
    let _ = SetProcessDPIAware(); // crisp overlay text instead of bitmap-stretched
    let hinst: HINSTANCE = GetModuleHandleW(None)?.into();
    let class = w!("MacropadRemapperWnd");

    let wc = WNDCLASSW {
        lpfnWndProc: Some(menu::wndproc),
        hInstance: hinst,
        lpszClassName: class,
        ..Default::default()
    };
    RegisterClassW(&wc);

    // hidden top-level window (not message-only, so we get the TaskbarCreated broadcast)
    let hwnd = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        class,
        w!("Macropad"),
        WINDOW_STYLE(0),
        0,
        0,
        0,
        0,
        None,
        None,
        Some(hinst),
        None,
    )?;
    TRAY.store(hwnd.0 as isize, Ordering::Relaxed);
    if show_tray {
        TASKBAR_MSG.store(
            RegisterWindowMessageW(w!("TaskbarCreated")),
            Ordering::Relaxed,
        );
        menu::add_tray(hwnd);
    }

    if let Some(cb) = &view_cb {
        overlay::set_view_callback(cb.clone());
    }
    if overlay_enabled {
        let ov = overlay::create_overlay(hinst)?;
        OVERLAY.store(ov.0 as isize, Ordering::Relaxed);
    }
    post_overlay(0); // honours overlay = "always" on startup

    let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_proc), Some(hinst), 0)?;
    let fg_hook = SetWinEventHook(
        EVENT_SYSTEM_FOREGROUND,
        EVENT_SYSTEM_FOREGROUND,
        None,
        Some(win_event_proc),
        0,
        0,
        WINEVENT_OUTOFCONTEXT,
    );

    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }

    let _ = UnhookWinEvent(fg_hook);
    let _ = UnhookWindowsHookEx(hook);
    // Standalone exit would let process teardown handle this. An embedded host
    // keeps running, so explicitly destroy the overlay and invalidate both
    // window handles when only the remapper is exiting.
    if let Some(ov) = overlay_hwnd() {
        let _ = DestroyWindow(ov);
    }
    OVERLAY.store(0, Ordering::Relaxed);
    TRAY.store(0, Ordering::Relaxed);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_geometry_without_config_is_none() {
        // No runtime spawned: nothing to measure against.
        assert!(overlay_geometry(None).is_none());
    }

    #[test]
    fn toggle_app_only_without_runtime_is_false() {
        // No runtime spawned: nothing to flip, and no panic.
        assert!(!menu::toggle_app_only());
    }

    #[test]
    fn config_path_in_override_seeds_bundled_config() {
        let dir = std::env::temp_dir().join(format!("remapme-cfg-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = config_path_in(Some(&dir)).expect("config path in override dir");
        assert_eq!(file, dir.join("config.ntek"));
        let text = std::fs::read_to_string(&file).expect("seeded config readable");
        assert!(text.contains("fn config()"), "seeded from bundled config.ntek");
        // second call must not overwrite an existing file
        std::fs::write(&file, "// user edited\n").unwrap();
        let again = config_path_in(Some(&dir)).expect("config path again");
        assert_eq!(again, file);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "// user edited\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
