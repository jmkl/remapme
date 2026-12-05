//! AutoHotkey-style send-string parser + SendInput, sound and run helpers.

use std::path::Path;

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

/// Name -> (virtual key, extended). Used for `{Name}` and for config key names.
pub fn key_vk(name: &str) -> Option<(u16, bool)> {
    let n = name.to_ascii_lowercase();

    if let Some(num) = n.strip_prefix('f').and_then(|x| x.parse::<u16>().ok()) {
        if (1..=24).contains(&num) {
            return Some((0x70 + num - 1, false));
        }
    }
    if let Some(num) = n.strip_prefix("numpad").and_then(|x| x.parse::<u16>().ok()) {
        if num <= 9 {
            return Some((0x60 + num, false));
        }
    }

    let (vk, ext) = match n.as_str() {
        "enter" | "return" => (VK_RETURN, false),
        "tab" => (VK_TAB, false),
        "esc" | "escape" => (VK_ESCAPE, false),
        "space" => (VK_SPACE, false),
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
        "printscreen" | "prtsc" => (VK_SNAPSHOT, true),
        "capslock" => (VK_CAPITAL, false),
        "ctrl" | "control" => (VK_CONTROL, false),
        "alt" => (VK_MENU, false),
        "shift" => (VK_SHIFT, false),
        "win" | "lwin" => (VK_LWIN, true),
        "volume_up" => (VK_VOLUME_UP, false),
        "volume_down" => (VK_VOLUME_DOWN, false),
        "volume_mute" => (VK_VOLUME_MUTE, false),
        "media_play_pause" => (VK_MEDIA_PLAY_PAUSE, false),
        "media_next" => (VK_MEDIA_NEXT_TRACK, false),
        "media_prev" => (VK_MEDIA_PREV_TRACK, false),
        "media_stop" => (VK_MEDIA_STOP, false),
        "browser_back" => (VK_BROWSER_BACK, false),
        "browser_forward" => (VK_BROWSER_FORWARD, false),
        "browser_refresh" => (VK_BROWSER_REFRESH, false),
        _ => return None,
    };
    Some((vk.0, ext))
}

/// Display name for a virtual key, e.g. `0x7C` -> "F13". Used by the list
/// overlay; keys that are not in the config vocabulary fall back to hex.
pub fn vk_name(vk: u16) -> String {
    match vk {
        0x70..=0x87 => return format!("F{}", vk - 0x70 + 1),
        0x60..=0x69 => return format!("Numpad{}", vk - 0x60),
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
        0x11 => "Ctrl",
        0x12 => "Alt",
        0x10 => "Shift",
        0x5B => "Win",
        0xAF => "Volume Up",
        0xAE => "Volume Down",
        0xAD => "Volume Mute",
        0xB3 => "Media Play/Pause",
        0xB0 => "Media Next",
        0xB1 => "Media Prev",
        0xB2 => "Media Stop",
        0xA6 => "Browser Back",
        0xA7 => "Browser Forward",
        0xA8 => "Browser Refresh",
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
