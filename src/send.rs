//! AutoHotkey-style send-string parser + SendInput, sound and run helpers.

use std::path::Path;
use std::time::Duration;

use windows::{
    Win32::{
        Media::Multimedia::mciSendStringW,
        UI::{
            Input::KeyboardAndMouse::*, Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL,
        },
    },
    core::{HSTRING, PCWSTR, w},
};

pub const CTRL: u8 = 1;
pub const ALT: u8 = 2;
pub const SHIFT: u8 = 4;
pub const WIN: u8 = 8;

#[derive(Clone, Debug)]
pub enum Kind {
    /// virtual key, needs the extended-key flag
    Vk(u16, bool),
    Char(char),
    Wheel(i32),
}

#[derive(Clone, Debug)]
pub struct Step {
    pub mods: u8,
    pub kind: Kind,
}

/// A single literal character as a key: letters, digits and the punctuation
/// keys of a US-layout 100% keyboard. `name` is already lower-cased.
fn char_vk(name: &str) -> Option<(u16, bool)> {
    let mut chars = name.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let vk = match c {
        'a'..='z' => 0x41 + (c as u16 - 'a' as u16),
        '0'..='9' => 0x30 + (c as u16 - '0' as u16),
        ';' => VK_OEM_1.0,
        '=' => VK_OEM_PLUS.0,
        ',' => VK_OEM_COMMA.0,
        '-' => VK_OEM_MINUS.0,
        '.' => VK_OEM_PERIOD.0,
        '/' => VK_OEM_2.0,
        '`' => VK_OEM_3.0,
        '[' => VK_OEM_4.0,
        '\\' => VK_OEM_5.0,
        ']' => VK_OEM_6.0,
        '\'' => VK_OEM_7.0,
        _ => return None,
    };
    Some((vk, false))
}

/// Name -> (virtual key, extended). Used for `{Name}` and for config key names.
///
/// Covers the whole 100% keyboard: A-Z, 0-9, the OEM punctuation keys (written
/// literally or by name), F1-F24, the navigation cluster, the numeric keypad
/// (including its operators) and the usual media/browser keys.
pub fn key_vk(name: &str) -> Option<(u16, bool)> {
    let name = name.trim();
    let n = name.to_ascii_lowercase();

    if let Some(num) = n.strip_prefix('f').and_then(|x| x.parse::<u16>().ok()) {
        if (1..=24).contains(&num) {
            return Some((0x70 + num - 1, false));
        }
    }
    if let Some(num) = n.strip_prefix('k').and_then(|x| x.parse::<u16>().ok()) {
        if (0..=9).contains(&num) {
            return Some((0x30 + num, false));
        }
    }
    if let Some(num) = n.strip_prefix("numpad").and_then(|x| x.parse::<u16>().ok()) {
        if num <= 9 {
            return Some((0x60 + num, false));
        }
    }
    // A, z, 7, ";", "," ... — a literal character is its own key name.
    if let Some(vk) = char_vk(&n) {
        return Some(vk);
    }

    let (vk, ext) = match n.as_str() {
        "enter" | "return" => (VK_RETURN, false),
        "tab" => (VK_TAB, false),
        "esc" | "escape" => (VK_ESCAPE, false),
        "space" | "spacebar" => (VK_SPACE, false),
        "backspace" | "bs" => (VK_BACK, false),
        "delete" | "del" => (VK_DELETE, true),
        "insert" | "ins" => (VK_INSERT, true),
        "home" => (VK_HOME, true),
        "end" => (VK_END, true),
        "pgup" | "pageup" => (VK_PRIOR, true),
        "pgdn" | "pagedown" => (VK_NEXT, true),
        "up" => (VK_UP, true),
        "down" => (VK_DOWN, true),
        "left" => (VK_LEFT, true),
        "right" => (VK_RIGHT, true),
        "printscreen" | "prtsc" | "print" => (VK_SNAPSHOT, true),
        "capslock" => (VK_CAPITAL, false),
        "numlock" => (VK_NUMLOCK, true),
        "scrolllock" | "scroll" => (VK_SCROLL, false),
        "pause" | "break" => (VK_PAUSE, false),
        "help" => (VK_HELP, false),
        "sleep" => (VK_SLEEP, false),
        "ctrl" | "control" => (VK_CONTROL, false),
        "lctrl" | "lcontrol" => (VK_LCONTROL, false),
        "rctrl" | "rcontrol" => (VK_RCONTROL, true),
        "alt" => (VK_MENU, false),
        "lalt" => (VK_LMENU, false),
        "ralt" => (VK_RMENU, true),
        "shift" => (VK_SHIFT, false),
        "lshift" => (VK_LSHIFT, false),
        "rshift" => (VK_RSHIFT, true),
        "win" | "lwin" => (VK_LWIN, true),
        "rwin" => (VK_RWIN, true),
        "apps" | "menu" | "contextmenu" => (VK_APPS, true),
        // Punctuation by name (the literal characters above also work).
        "semicolon" => (VK_OEM_1, false),
        "equals" | "equal" => (VK_OEM_PLUS, false),
        "comma" => (VK_OEM_COMMA, false),
        "minus" | "dash" => (VK_OEM_MINUS, false),
        "period" | "dot" => (VK_OEM_PERIOD, false),
        "slash" | "forwardslash" => (VK_OEM_2, false),
        "backtick" | "grave" | "tilde" => (VK_OEM_3, false),
        "lbracket" | "leftbracket" => (VK_OEM_4, false),
        "backslash" => (VK_OEM_5, false),
        "rbracket" | "rightbracket" => (VK_OEM_6, false),
        "quote" | "apostrophe" => (VK_OEM_7, false),
        "oem102" | "anglebracket" => (VK_OEM_102, false),
        // Numeric keypad operators.
        "numpadmul" | "numpadmultiply" | "numpad*" => (VK_MULTIPLY, false),
        "numpadadd" | "numpadplus" | "numpad+" => (VK_ADD, false),
        "numpadsub" | "numpadminus" | "numpad-" => (VK_SUBTRACT, false),
        "numpaddot" | "numpaddecimal" | "numpad." => (VK_DECIMAL, false),
        "numpaddiv" | "numpaddivide" | "numpad/" => (VK_DIVIDE, true),
        "numpadenter" => (VK_RETURN, true),
        "volume_up" => (VK_VOLUME_UP, false),
        "volume_down" => (VK_VOLUME_DOWN, false),
        "volume_mute" => (VK_VOLUME_MUTE, false),
        "media_play_pause" => (VK_MEDIA_PLAY_PAUSE, false),
        "media_next" => (VK_MEDIA_NEXT_TRACK, false),
        "media_prev" => (VK_MEDIA_PREV_TRACK, false),
        "media_stop" => (VK_MEDIA_STOP, false),
        "launch_mail" => (VK_LAUNCH_MAIL, false),
        "launch_media" => (VK_LAUNCH_MEDIA_SELECT, false),
        "launch_app1" => (VK_LAUNCH_APP1, false),
        "launch_app2" => (VK_LAUNCH_APP2, false),
        "browser_back" => (VK_BROWSER_BACK, false),
        "browser_forward" => (VK_BROWSER_FORWARD, false),
        "browser_refresh" => (VK_BROWSER_REFRESH, false),
        "browser_stop" => (VK_BROWSER_STOP, false),
        "browser_search" => (VK_BROWSER_SEARCH, false),
        "browser_favorites" => (VK_BROWSER_FAVORITES, false),
        "browser_home" => (VK_BROWSER_HOME, false),
        _ => return None,
    };
    Some((vk.0, ext))
}

/// Every spelled-out name [`key_vk`] accepts, one canonical name per
/// key (aliases like `return`/`escape` resolve too but are not
/// listed). Hosts generating config constants (QuickRestore's
/// `key.ntek`) iterate this list; `F1`–`F24`, `Numpad0`–`9`, and
/// single characters are handled dynamically by `key_vk` itself.
pub const NAMED_KEYS: &[&str] = &[
    "enter",
    "tab",
    "esc",
    "space",
    "backspace",
    "delete",
    "insert",
    "home",
    "end",
    "pageup",
    "pagedown",
    "up",
    "down",
    "left",
    "right",
    "printscreen",
    "capslock",
    "numlock",
    "scrolllock",
    "pause",
    "help",
    "sleep",
    "ctrl",
    "lctrl",
    "rctrl",
    "alt",
    "lalt",
    "ralt",
    "shift",
    "lshift",
    "rshift",
    "win",
    "rwin",
    "apps",
    "semicolon",
    "equals",
    "comma",
    "minus",
    "period",
    "slash",
    "backtick",
    "lbracket",
    "backslash",
    "rbracket",
    "quote",
    "oem102",
    "numpadmul",
    "numpadadd",
    "numpadsub",
    "numpaddot",
    "numpaddiv",
    "numpadenter",
    "volume_up",
    "volume_down",
    "volume_mute",
    "media_play_pause",
    "media_next",
    "media_prev",
    "media_stop",
    "launch_mail",
    "launch_media",
    "launch_app1",
    "launch_app2",
    "browser_back",
    "browser_forward",
    "browser_refresh",
    "browser_stop",
    "browser_search",
    "browser_favorites",
    "browser_home",
];

/// Display name for a virtual key, e.g. `0x7C` -> "F13", `0x41` -> "A". Used by
/// the list overlay; keys that are not in the config vocabulary fall back to hex.
pub fn vk_name(vk: u16) -> String {
    match vk {
        0x70..=0x87 => return format!("F{}", vk - 0x70 + 1),
        0x60..=0x69 => return format!("Numpad{}", vk - 0x60),
        0x41..=0x5A => return char::from(vk as u8).to_string(),
        0x30..=0x39 => return char::from(vk as u8).to_string(),
        _ => {}
    }
    let name = match vk {
        0x0D => "Enter",
        0x09 => "Tab",
        0x1B => "Esc",
        0x20 => "Space",
        0x08 => "Backspace",
        0x2E => "Delete",
        0x2D => "Insert",
        0x24 => "Home",
        0x23 => "End",
        0x21 => "PgUp",
        0x22 => "PgDn",
        0x26 => "Up",
        0x28 => "Down",
        0x25 => "Left",
        0x27 => "Right",
        0x2C => "PrintScreen",
        0x14 => "CapsLock",
        0x90 => "NumLock",
        0x91 => "ScrollLock",
        0x13 => "Pause",
        0x2F => "Help",
        0x5F => "Sleep",
        0x11 => "Ctrl",
        0xA2 => "LCtrl",
        0xA3 => "RCtrl",
        0x12 => "Alt",
        0xA4 => "LAlt",
        0xA5 => "RAlt",
        0x10 => "Shift",
        0xA0 => "LShift",
        0xA1 => "RShift",
        0x5B => "Win",
        0x5C => "RWin",
        0x5D => "Menu",
        // OEM punctuation, using the character itself as the key name.
        0xBA => ";",
        0xBB => "=",
        0xBC => ",",
        0xBD => "-",
        0xBE => ".",
        0xBF => "/",
        0xC0 => "`",
        0xDB => "[",
        0xDC => "\\",
        0xDD => "]",
        0xDE => "'",
        0xE2 => "OEM102",
        // Numeric keypad operators.
        0x6A => "Numpad*",
        0x6B => "Numpad+",
        0x6D => "Numpad-",
        0x6E => "Numpad.",
        0x6F => "Numpad/",
        0xAF => "Volume Up",
        0xAE => "Volume Down",
        0xAD => "Volume Mute",
        0xB3 => "Media Play/Pause",
        0xB0 => "Media Next",
        0xB1 => "Media Prev",
        0xB2 => "Media Stop",
        0xB4 => "Launch Mail",
        0xB5 => "Launch Media",
        0xB6 => "Launch App1",
        0xB7 => "Launch App2",
        0xA6 => "Browser Back",
        0xA7 => "Browser Forward",
        0xA8 => "Browser Refresh",
        0xA9 => "Browser Stop",
        0xAA => "Browser Search",
        0xAB => "Browser Favorites",
        0xAC => "Browser Home",
        _ => return format!("0x{vk:02X}"),
    };
    name.to_string()
}

fn kind_of(name: &str) -> Result<Kind, String> {
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return Ok(Kind::Char(c));
    }
    match name.to_ascii_lowercase().as_str() {
        "wheelup" => return Ok(Kind::Wheel(120)),
        "wheeldown" => return Ok(Kind::Wheel(-120)),
        _ => {}
    }
    key_vk(name)
        .map(|(vk, ext)| Kind::Vk(vk, ext))
        .ok_or_else(|| format!("unknown key {{{name}}}"))
}

pub fn parse(s: &str) -> Result<Vec<Step>, String> {
    let cs: Vec<char> = s.chars().collect();
    let (mut out, mut mods, mut i) = (Vec::new(), 0u8, 0usize);

    while i < cs.len() {
        match cs[i] {
            '^' => {
                mods |= CTRL;
                i += 1;
            }
            '!' => {
                mods |= ALT;
                i += 1;
            }
            '+' => {
                mods |= SHIFT;
                i += 1;
            }
            '#' => {
                mods |= WIN;
                i += 1;
            }
            '{' => {
                // skip(i+2) so that "{}}" and "{{}" work as literal braces
                let end = cs
                    .iter()
                    .enumerate()
                    .skip(i + 2)
                    .find(|&(_, &c)| c == '}')
                    .map(|(n, _)| n)
                    .ok_or_else(|| format!("missing }} in `{s}`"))?;
                let inner: String = cs[i + 1..end].iter().collect();
                let mut parts = inner.split_whitespace();
                let name = parts.next().unwrap_or(" ");
                let count = parts
                    .next()
                    .and_then(|n| n.parse::<usize>().ok())
                    .unwrap_or(1)
                    .clamp(1, 100);
                let kind = kind_of(name)?;
                for _ in 0..count {
                    out.push(Step {
                        mods,
                        kind: kind.clone(),
                    });
                }
                mods = 0;
                i = end + 1;
            }
            c => {
                out.push(Step {
                    mods,
                    kind: Kind::Char(c),
                });
                mods = 0;
                i += 1;
            }
        }
    }
    if mods != 0 {
        return Err(format!("dangling modifier at end of `{s}`"));
    }
    Ok(out)
}

// ----------------------------------------------------------------- SendInput

fn key(vk: u16, ext: bool, up: bool) -> INPUT {
    let mut f = KEYBD_EVENT_FLAGS(0);
    if ext {
        f |= KEYEVENTF_EXTENDEDKEY;
    }
    if up {
        f |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: f,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn unicode(unit: u16, up: bool) -> INPUT {
    let mut f = KEYEVENTF_UNICODE;
    if up {
        f |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: unit,
                dwFlags: f,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn wheel(delta: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: delta as u32,
                dwFlags: MOUSEEVENTF_WHEEL,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

pub fn send_steps(steps: &[Step]) {
    let mut v: Vec<INPUT> = Vec::new();

    for s in steps {
        let mut mods = s.mods;
        let mut body: Vec<INPUT> = Vec::new();

        match &s.kind {
            Kind::Vk(vk, ext) => {
                body.push(key(*vk, *ext, false));
                body.push(key(*vk, *ext, true));
            }
            Kind::Wheel(d) => body.push(wheel(*d)),
            Kind::Char(c) => {
                let r: i16 = if (*c as u32) <= 0xFFFF {
                    unsafe { VkKeyScanW(*c as u16) }
                } else {
                    -1
                };
                if r == -1 {
                    // not on the current layout: type it as unicode
                    let mut buf = [0u16; 2];
                    for u in c.encode_utf16(&mut buf) {
                        body.push(unicode(*u, false));
                        body.push(unicode(*u, true));
                    }
                } else {
                    let vk = (r & 0xFF) as u16;
                    let st = (r >> 8) & 0xFF;
                    if st & 1 != 0 {
                        mods |= SHIFT;
                    }
                    if st & 2 != 0 {
                        mods |= CTRL;
                    }
                    if st & 4 != 0 {
                        mods |= ALT;
                    }
                    body.push(key(vk, false, false));
                    body.push(key(vk, false, true));
                }
            }
        }

        let table = [
            (CTRL, VK_CONTROL),
            (ALT, VK_MENU),
            (SHIFT, VK_SHIFT),
            (WIN, VK_LWIN),
        ];
        for &(m, vk) in &table {
            if mods & m != 0 {
                v.push(key(vk.0, false, false));
            }
        }
        v.extend(body);
        for &(m, vk) in table.iter().rev() {
            if mods & m != 0 {
                v.push(key(vk.0, false, true));
            }
        }
    }

    if !v.is_empty() {
        unsafe {
            SendInput(&v, std::mem::size_of::<INPUT>() as i32);
        }
    }
}

/// Resync modifier state in the foreground app by tapping every
/// modifier key (Ctrl/Alt/Shift/Win, both sides): a down/up pair per
/// key as *separate* SendInput calls with a gap between them. Some
/// apps (Photoshop) track modifier state in their own keyboard hook
/// and can miss the key-up of a chord — leaving e.g. Win stuck-down
/// until the app restarts. Fresh tap pairs while the app is focused
/// resync it; doing the pairs in one atomic batch (like a normal
/// chord) risks the same miss, hence the separate calls and delays.
pub fn reset_modifiers() {
    for vk in [
        VK_LWIN,
        VK_RWIN,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_LMENU,
        VK_RMENU,
        VK_LSHIFT,
        VK_RSHIFT,
    ] {
        for up in [false, true] {
            let input = key(vk.0, false, up);
            unsafe {
                SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }
}

// ------------------------------------------------------------- sound / run

pub fn play_sound(path: &Path) {
    let is_mp3 = path
        .extension()
        .map(|e| e.eq_ignore_ascii_case("mp3"))
        .unwrap_or(false);
    let kind = if is_mp3 { " type mpegvideo" } else { "" };
    let cmd = format!("open \"{}\"{} alias macropad_snd", path.display(), kind);
    unsafe {
        let _ = mciSendStringW(w!("close macropad_snd"), None, None);
        if mciSendStringW(&HSTRING::from(cmd), None, None) == 0 {
            let _ = mciSendStringW(w!("play macropad_snd"), None, None);
        }
    }
}

pub fn run(cmd: &str) {
    let cmd = cmd.trim();
    let (file, args) = if let Some(rest) = cmd.strip_prefix('"') {
        match rest.split_once('"') {
            Some((f, a)) => (f, a.trim()),
            None => (rest, ""),
        }
    } else {
        cmd.split_once(' ')
            .map(|(f, a)| (f, a.trim()))
            .unwrap_or((cmd, ""))
    };
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            &HSTRING::from(file),
            &HSTRING::from(args),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{key_vk, vk_name};

    fn vk(name: &str) -> Option<u16> {
        key_vk(name).map(|(vk, _)| vk)
    }

    #[test]
    fn letters_digits_and_punctuation_are_keys() {
        assert_eq!(vk("a"), Some(0x41));
        assert_eq!(vk("A"), Some(0x41));
        assert_eq!(vk("z"), Some(0x5A));
        assert_eq!(vk("0"), Some(0x30));
        assert_eq!(vk("9"), Some(0x39));

        // Literal punctuation and its spelled-out alias map to the same VK.
        for (ch, name) in [
            (";", "semicolon"),
            ("=", "equals"),
            (",", "comma"),
            ("-", "minus"),
            (".", "period"),
            ("/", "slash"),
            ("`", "backtick"),
            ("[", "lbracket"),
            ("\\", "backslash"),
            ("]", "rbracket"),
            ("'", "quote"),
        ] {
            assert_eq!(vk(ch), vk(name), "{ch} vs {name}");
        }
    }

    #[test]
    fn function_and_numpad_keys_still_work() {
        assert_eq!(vk("F13"), Some(0x7C));
        assert_eq!(vk("f24"), Some(0x87));
        assert_eq!(vk("F25"), None);
        assert_eq!(vk("numpad0"), Some(0x60));
        assert_eq!(vk("Numpad9"), Some(0x69));
        assert_eq!(vk("numpadadd"), Some(0x6B));
        assert_eq!(vk("numpadenter"), Some(0x0D));
    }

    #[test]
    fn common_layout_keys_are_supported() {
        assert_eq!(vk("numlock"), Some(0x90));
        assert_eq!(vk("scrolllock"), Some(0x91));
        assert_eq!(vk("pause"), Some(0x13));
        assert_eq!(vk("menu"), Some(0x5D));
        assert_eq!(vk("lshift"), Some(0xA0));
        assert_eq!(vk("rctrl"), Some(0xA3));
        assert_eq!(vk("browser_home"), Some(0xAC));
        assert_eq!(vk("launch_mail"), Some(0xB4));
        assert_eq!(vk("notakey"), None);
    }

    #[test]
    fn vk_names_round_trip_to_key_names() {
        for vk in [
            0x41u16, 0x5A, 0x30, 0x39, 0xBA, 0xBB, 0xBC, 0xBD, 0xBE, 0xBF, 0xC0, 0xDB, 0xDC, 0xDD,
            0xDE, 0x60, 0x69, 0x6A, 0x6B, 0x6D, 0x6E, 0x6F, 0x70, 0x87, 0x90, 0x91, 0x5D,
        ] {
            let name = vk_name(vk);
            assert_eq!(
                key_vk(&name).map(|(v, _)| v),
                Some(vk),
                "{vk:#04X} -> {name}"
            );
        }
    }
}

#[cfg(test)]
mod named_keys_tests {
    use super::{NAMED_KEYS, key_vk};

    #[test]
    fn every_named_key_resolves_and_is_unique() {
        let mut seen = std::collections::HashSet::new();
        for name in NAMED_KEYS {
            assert!(key_vk(name).is_some(), "`{name}` must resolve via key_vk");
            assert!(seen.insert(*name), "duplicate `{name}` in NAMED_KEYS");
        }
    }
}
