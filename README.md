# remapme

A Windows hotkey remapper: per-application profiles, layers (`M1`..`M15`),
an on-screen cheat-sheet overlay, and host-defined actions. The core
library is deliberately **config-format agnostic** — the host supplies a
loader (`Builder::config_loader`) that turns a config file into a
`remapme::config::Value` document, and remapme walks that document into a
typed `Config` (`config::from_document`). QuickRestore embeds it with an
[ntek](https://github.com/) loader (`config.ntek` evaluated on a shared
engine); `examples/ps.rs` is a standalone host doing the same.

## Config document

The document is one object. Each top-level key is either:

- `settings` — global options (below), or
- a **profile** name: `default`, or an executable name such as
  `"photoshop.exe"` (matched case-insensitively against the foreground
  app; unmatched apps use `default`).

A profile table maps key names to bindings. Sub-tables named `M1`..`M15`
(or `mod1`.., any case) are **layers**: layer 0 is the profile's base
bindings, layer *n* is reachable while a momentary-layer key for *n* is
held or latched (see Actions). With `inherit_layers` (default `true`) a
key missing from the active layer falls through to lower layers then
base; with `inherit_default` (default `true`) an app profile also
inherits `default` bindings it doesn't override. Invalid entries are
load **warnings** (the rest of the config still loads); a non-object
document is fatal.

```ntek
fn config(): json {
    return {
        settings: { overlay: "flash", inherit_layers: true },
        default: {
            F24: "MO(1)",
            M1: { F13: "Up|{Up}" },
        },
        "photoshop.exe": { F13: "Home|{Home}" },
    };
}
```

### `settings` keys

| Key | Type | Default | Meaning |
|---|---|---|---|
| `overlay` | `off` \| `hold` \| `flash` \| `always` | `flash` | Overlay visibility mode |
| `overlay_layout` / `layout` | `macropad` \| `pad` \| `grid` \| `list` \| `keys` \| `which-key` | `macropad` | Cheat-sheet layout |
| `overlay_align` / `align` | `bottom-left` \| `left` \| `bottom-right` \| `right` \| `"x:y"` | `bottom-right` | Anchor corner, or exact pixel position on the foreground monitor |
| `overlay_opacity` | int, clamped 30..=255 | 225 | Overlay opacity |
| `overlay_acrylic` | bool | `true` | Acrylic backdrop |
| `overlay_tint` | `"#rrggbb"` | `#16161a` | Overlay tint |
| `overlay_hide_ms` | int, clamped 0..=60000 | 1200 | Linger after modifiers release |
| `overlay_font` | string (empty = default) | `Segoe UI` | GDI font family |
| `overlay_width` | int, clamped 240..=4000 | 664 | Macropad resting width (logical px) |
| `overlay_height` | int, clamped 120..=2000 | 274 | Macropad resting height |
| `list_overlay_size` | `[width, height]`, clamped 1..=4000 | `[0, 0]` | List-layout fixed size; `[0, 0]` = content-measured |
| `overlay_app_only` / `app_only` | bool | `false` | Overlay lists only the foreground app's own profile keys (macropad cells bound only in `default` go blank). Default keys keep *firing* — only the display is scoped. Flip at runtime with `call:toggleapponly` or the tray's "Overlay: app keys only" item; a reload resets it to this value |
| `inherit_default` | bool | `true` | App profiles inherit `default` bindings |
| `inherit_layers` | bool | `true` | Missing keys fall through lower layers to base |
| `mod1`..`mod15` (also `m1`..) | key name string | — | That key acts as `MO(n)` while held |

## Bindings

Two forms; both may carry a display label (shown in the overlay) and the
table form may set `repeat: true` (re-fire while held).

```ntek
F18: "Down|{Down}"                                            // string: "Label|spec"
F13: { label: "Hue +", action: batchplay({ channel: "hue", delta: 5 }), repeat: true }
F14: { label: "Hue -", action: "{Left}", repeat: true }       // action: spec string
F15: { label: "Legacy", action: { key: "batchplay", value: { channel: "hue", delta: -1 } } }
```

Binding keys themselves use the key vocabulary below (`F13`, `Numpad1`,
`t`, …). The table form also accepts `detail` as a label alias and `cmd`
as an `action` alias.

## Action grammar

A spec string is parsed in this order (`config::parse_action`):

1. *(empty)* / `none` → no action.
2. `sound:<path>` → play a sound file (relative paths resolve against the
   config directory).
3. `run:<command line>` → launch a program.
4. `call:<name>` → built-ins: `cycleapp+` (alt-tab forward), `cycleapp-`
   (alt-tab back), `cyclelayer`/`layer` (cycle the latched layer),
   `reload`, `pause`, `toggleapponly`/`apponly` (flip the overlay's
   app-only scope — see `overlay_app_only`), `mo<n>` such as `call:mo3`
   (momentary layer while held), `layer<n>` such as `call:layer2`
   (latch layer *n*, 0 = base).
5. `MO(n)` / `MO1` / `M(3)` written straight into a binding → momentary
   layer (layers are 1..=15).
6. Otherwise the string is a **send spec** (below). A retired
   `<namespace>:<payload>` user-action string is an error at load with a
   migration hint — use the constructor call instead.

### Send specs

A send spec is a sequence of steps. Modifier prefixes apply to the next
step only and then reset:

| Prefix | Modifier |
|---|---|
| `^` | Ctrl |
| `!` | Alt |
| `+` | Shift |
| `#` | Win |

Each step is either a literal character (typed through the current
keyboard layout) or a braced named key `{Name}`, optionally with a
repeat count: `{Down 3}` presses Down three times (count clamped
1..=100). `{{}` and `{}}` type literal braces. Dangling modifiers,
missing `}` and unknown names are load warnings.

```ntek
F16: "New Tab|^+t"        // Ctrl+Shift+T
F14: "New Folder|^+n"
F15: "Alt+Left|!{Left}"
Numpad7: "Prev Frame|,"   // literal comma
```

### Named keys

Names are case-insensitive. A single character is its own key name
(`a`, `7`, `,`, `;`, …).

- Function: `F1`..`F24`
- Numpad: `Numpad0`..`Numpad9`, `NumpadEnter`, `NumpadMul`/
  `NumpadMultiply`/`Numpad*`, `NumpadAdd`/`NumpadPlus`/`Numpad+`,
  `NumpadSub`/`NumpadMinus`/`Numpad-`, `NumpadDot`/`NumpadDecimal`/
  `Numpad.`, `NumpadDiv`/`NumpadDivide`/`Numpad/`
- Navigation/editing: `Enter`/`Return`, `Tab`, `Esc`/`Escape`,
  `Space`/`Spacebar`, `Backspace`/`BS`, `Delete`/`Del`, `Insert`/`Ins`,
  `Home`, `End`, `PgUp`/`PageUp`, `PgDn`/`PageDown`, `Up`, `Down`,
  `Left`, `Right`, `PrintScreen`/`PrtSc`/`Print`, `CapsLock`, `NumLock`,
  `ScrollLock`/`Scroll`, `Pause`/`Break`, `Help`, `Sleep`
- Modifiers as keys: `Ctrl`/`Control`, `LCtrl`/`LControl`,
  `RCtrl`/`RControl`, `Alt`, `LAlt`, `RAlt`, `Shift`, `LShift`,
  `RShift`, `Win`/`LWin`, `RWin`, `Apps`/`Menu`/`ContextMenu`
- Punctuation by name: `Semicolon`, `Equals`/`Equal`, `Comma`,
  `Minus`/`Dash`, `Period`/`Dot`, `Slash`/`ForwardSlash`,
  `Backtick`/`Grave`/`Tilde`, `LBracket`/`LeftBracket`, `Backslash`,
  `RBracket`/`RightBracket`, `Quote`/`Apostrophe`,
  `OEM102`/`AngleBracket`
- Media/volume: `Volume_Up`, `Volume_Down`, `Volume_Mute`,
  `Media_Play_Pause`, `Media_Next`, `Media_Prev`, `Media_Stop`,
  `Launch_Mail`, `Launch_Media`, `Launch_App1`, `Launch_App2`
- Browser: `Browser_Back`, `Browser_Forward`, `Browser_Refresh`,
  `Browser_Stop`, `Browser_Search`, `Browser_Favorites`, `Browser_Home`
- Mouse wheel: `WheelUp`, `WheelDown`

## Host user actions (constructors)

Hosts register action namespaces with `Builder::on_action` /
`on_actions` (optionally with a load-time payload validator). In an ntek
config a registered namespace is called like a function:
`batchplay({ channel: "hue", delta: -1 })` produces a marker that becomes
`Action::UserEvent { name, payload }`, validated once at load. The
legacy table form `{ key: "batchplay", value: <any JSON> }` still works;
for the built-ins `run`/`sound`/`call` the table `value` must be a string
(the text after the prefix). The old `"namespace:payload"` string form
was retired and now errors at load with a hint to use the constructor.

QuickRestore registers `batchplay` (typed `{channel, delta, range?}` or
raw descriptors), `script` (a script file name), `call_fn` (a call into
the config script, re-evaluated per dispatch), `eval_script` (raw JS
sent straight to the plugin) and `defer`.

`defer` rides the ntek `defer name(args)` keyword (see the ntek book):
the call is captured at config load — never run there — and arrives as
a marker carrying `{ fn, args }`. QuickRestore resolves it on keypress:
script function first, host function second. So a binding like
`action: defer local_func(10, "something")` runs config-defined logic
(or a host fn like `bring_to_front()`) exactly when the key fires,
with the arguments carried as data.

## QuickRestore `key_*` constructors

QuickRestore additionally registers plain functions on its shared ntek
engine that build send-spec strings, so bindings can be written
structurally instead of as spec literals. They work as a whole binding
(`F24: key_mo(1)`) and as a table `action:`. Argument errors are host
errors at config load; key *names* are still validated by remapme at
load, like hand-written specs.

| Function | Returns | Example |
|---|---|---|
| `key_mo(n: int)` | `MO(n)`, n in 1..=15 | `key_mo(1)` → `MO(1)` |
| `key_layer(n: int)` | `call:layer<n>`, n in 0..=15 | `key_layer(2)` |
| `key_cycle_layer()` | `call:cyclelayer` | |
| `key_call(name: str)` | `call:<name>` | `key_call("reload")` |
| `key_named(name: str)` | `{<name>}` | `key_named("Volume_Up")` |
| `key_chord(mods, key: str)` | modifiers + key | below |
| `key_cord(mods, key: str)` | alias of `key_chord` | |
| `key_raw(spec: str)` | spec unchanged | `key_raw("#n")` |
| `key_text(s: str)` | literal send text | `key_text("hello")` |
| `key_volume(up: bool)` | `{Volume_Up}` / `{Volume_Down}` | |
| `key_mute()` | `{Volume_Mute}` | |
| `key_media(name: str)` | `{Media_*}` | `key_media("next")`, `key_media("play_pause")` |
| `key_wheel(up: bool)` | `{WheelUp}` / `{WheelDown}` | |
| `key_down()`, `key_up()`, `key_left()`, `key_right()`, `key_home()`, `key_end()` | the named key | |

`key_chord` modifiers accept, in any mix: alias words (`"ctrl"`,
`"alt"`, `"shift"`, `"win"`), single letters (`"c"`, `"a"`, `"s"`,
`"w"`), spec chars (`"^"`, `"!"`, `"+"`, `"#"`), a whole string
(`"cs"`, `"c+s"`, `"^+!"`), or an array of those. Output is canonicalised
to `^!+#` order. The key is a single character as-is, or a name wrapped
in braces (`"Down"` → `{Down}`; already-braced passes through).
So `key_raw("#n")` and `key_cord(["w"], "n")` are the same spec.

### The `key` module (`key.ntek`)

QuickRestore generates a `key.ntek` module into the config directory at
startup (regenerated when stale; do not edit). `import key;` in a config
brings its constants and wrappers into scope unqualified:

```ntek
import key;

fn config(): json {
    return {
        default: {
            F24: MO1,
            F18: { label: "Down", action: DOWN },
            F4: { label: "New Folder", action: chord(CTRL_SHIFT, N) },
            F5: cord(CTRL_SHIFT_ALT, K5),
            F6: raw("#n"),
        },
    };
}
```

- Modifier constants: `CTRL` (`^`), `SHIFT` (`+`), `ALT` (`!`),
  `WIN` (`#`) and the underscore-joined combos (`CTRL_SHIFT`,
  `CTRL_ALT`, …, `CTRL_SHIFT_ALT_WIN`). Full words keep the single
  letters free: every letter `A`–`Z` is a letter-key constant
  holding itself (e.g. `A` is the `a` key, usable as
  `chord(CTRL_SHIFT, A)`). Likewise the host `key_chord` takes full
  modifier words (`"ctrl"`, `"shift"`, …) or spec chars (`^!+#`) —
  bare single letters are rejected instead of being read as mods.
- Letter constants `A`..`Z` and digit constants `K0`..`K9`.
- `MO1`..`MO15` constants (`MO(1)` … `MO(15)`).
- Named-key constants for every spelled-out key name the send
  parser accepts (generated from remapme's `send::NAMED_KEYS`), each
  holding its `{...}` spec string. The full assignable set:
  navigation/editing (`ENTER`, `TAB`, `ESC`, `SPACE`, `BACKSPACE`,
  `DELETE`, `INSERT`, `HOME`, `END`, `PAGEUP`, `PAGEDOWN`, `UP`,
  `DOWN`, `LEFT`, `RIGHT`, `PRINTSCREEN`, `CAPSLOCK`, `NUMLOCK`,
  `SCROLLLOCK`, `PAUSE`, `HELP`, `SLEEP`), punctuation by name
  (`SEMICOLON`, `EQUALS`, `COMMA`, `MINUS`, `PERIOD`, `SLASH`,
  `BACKTICK`, `LBRACKET`, `BACKSLASH`, `RBRACKET`, `QUOTE`,
  `OEM102`), numpad (`NUMPAD0`..`NUMPAD9`, `NUMPADMUL`,
  `NUMPADADD`, `NUMPADSUB`, `NUMPADDOT`, `NUMPADDIV`,
  `NUMPADENTER`), media/launch/browser (`VOLUMEUP`, `VOLUMEDOWN`,
  `VOLUMEMUTE`, `MEDIAPLAYPAUSE`, `MEDIANEXT`, `MEDIAPREV`,
  `MEDIASTOP`, `LAUNCHMAIL`, `LAUNCHMEDIA`, `LAUNCHAPP1`,
  `LAUNCHAPP2`, `BROWSERBACK`, `BROWSERFORWARD`, `BROWSERREFRESH`,
  `BROWSERSTOP`, `BROWSERSEARCH`, `BROWSERFAVORITES`,
  `BROWSERHOME`), modifier-as-key (`CTRLKEY`, `ALTKEY`, `SHIFTKEY`,
  `WINKEY`, `LCTRL`, `RCTRL`, `LALT`, `RAL​T`, `LSHIFT`, `RSHIFT`,
  `RWIN`, `APPS` — plain `CTRL`/`ALT`/`SHIFT`/`WIN` are the
  modifier-prefix constants above), legacy short aliases (`VOLUP`,
  `VOLDOWN`, `VOLMUTE`, `PLAYPAUSE`), wheel tokens
  (`WHEELUP`, `WHEELDOWN`), and `F1`..`F24`.
- Wrappers: `mo(n)`, `layer(n)`, `cycle_layer()`, `named(name)`,
  `chord(mods, k)`, `cord(mods, k)`, `raw(spec)`, `text(s)`,
  `volume(up)`, `mute()`, `media(name)`, `wheel(up)`, `call(name)` —
  delegating to the `key_*` host functions above.

## Embedding

```rust
remapme::builder()
    .config_dir(config_dir)                    // where config.ntek lives
    .config_loader(load_my_config_document)    // host: file -> config::Value
    .on_actions(|action: MyAction| { /* ... */ })
    .spawn();
```

Without a loader, `spawn()` fails with a clear message rather than
guessing a format. See `examples/ps.rs` for a complete host (ntek
engine, `include:` merging, typed payload structs).

### Overlay geometry and scope (host API)

Hosts that paint their own overlay (`Builder::on_overlay_view`) can ask
remapme for the exact geometry the built-in overlay window would use:

```rust
// (x, y, w, h) in physical px, plus the system DPI factor (DPI / 96):
// divide x/y for a logical-px window API, pass w/h to a device-px one.
if let Some(g) = remapme::overlay_geometry(Some(&view)) {
    window.set_position(g.x as f32 / g.scale, g.y as f32 / g.scale);
    window.set_size(g.w, g.h);
}
```

`overlay_geometry` resolves `overlay_align` against the foreground
app's monitor, picks the layout's size (`overlay_width`/`overlay_height`
for macropad; `list_overlay_size`, or the content measurement of the
passed view, for list), clamps to the work area, and returns `None`
before a config is loaded. Pass the view you are painting, or `None`
for the resting size. Re-applying it on every published view makes a
config reload (which republishes) move and resize the window, and makes
a foreground switch follow that app's monitor.

`remapme::toggle_app_only()` flips `overlay_app_only` on the live
config and returns the new state — the same switch as the
`call:toggleapponly` action and the tray's "Overlay: app keys only"
item. The overlay is republished, so a visible one rescopes at once; a
config reload resets the flag to the file's value. The other host
controls: `toggle_pause()`, `toggle_always_overlay()`, `reload_config()`,
`open_config()`, `reset_modifiers()`.
