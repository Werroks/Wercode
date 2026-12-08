//! Turning key presses into the bytes a terminal program expects.
//!
//! Behaviour follows xterm conventions, the same ones VS Code's terminal uses.

use gpui_kit::Keystroke;
use wercode_core::process::KeyReader;

/// xterm modifier parameter: 1 + shift(1) + alt(2) + ctrl(4).
fn modifier_param(ks: &Keystroke) -> u8 {
    let m = &ks.modifiers;
    1 + (m.shift as u8) + 2 * (m.alt as u8) + 4 * (m.control as u8)
}

/// What Shift+Enter and Ctrl+Enter type: a new line in a prompt rather than
/// "send". The programs disagree on it; each was tried, under an English and
/// a Russian keyboard layout.
///
/// Outside the Windows console (`reader` is `None`: macOS, Linux) and for
/// Linux programs behind WSL, the line feed byte, which is Ctrl+J: Claude
/// Code, Codex and Linux shells all take it so. Under the Windows console
/// Claude Code reads Enter without Shift, so it gets a whole Ctrl+Enter press;
/// everything else (Codex, PowerShell) gets the Shift+Enter press itself, as
/// in Windows Terminal. Codex there reads key presses and ignores a bare line
/// feed, PowerShell takes the line feed for "new line above", and a Ctrl+J
/// press is read through the keyboard layout (a Cyrillic letter in Russian).
pub fn new_line(reader: Option<KeyReader>) -> Vec<u8> {
    // ESC [ key code ; scan code ; character ; down ; modifiers ; repeat _
    match reader {
        None | Some(KeyReader::Linux) => vec![b'\n'],
        Some(KeyReader::Claude) => b"\x1b[13;28;10;1;8;1_\x1b[13;28;10;0;8;1_".to_vec(),
        Some(KeyReader::Console) => b"\x1b[13;28;13;1;16;1_\x1b[13;28;13;0;16;1_".to_vec(),
    }
}

/// What a lone ESC byte (Escape, Ctrl+[) becomes. ESC also starts every
/// escape sequence, and once the Windows console has been sent one whole key
/// press (Shift+Enter is one, see [`new_line`]) it takes an ESC that ends a
/// write for half of a sequence and holds it: the program never gets Escape
/// and reads the next key as Alt+key. So under the Windows console
/// (`win32_input`) Escape goes as a whole press too, as Windows Terminal
/// sends it.
pub fn escape(win32_input: bool) -> Vec<u8> {
    // ESC [ key code ; scan code ; character ; down ; modifiers ; repeat _
    if win32_input { b"\x1b[27;1;27;1;0;1_\x1b[27;1;27;0;0;1_".to_vec() } else { vec![0x1b] }
}

/// Ctrl+letter as one whole key press carrying the Latin letter, for
/// Windows PowerShell 5.1 at its prompt. Its PSReadLine reads a press that
/// carries the control character (what the console makes of the bare byte,
/// and what Windows Terminal sends) through the keyboard layout: Ctrl+C
/// under a Russian layout typed "с" instead of throwing the line away. The
/// letter it takes as it is. Stopping a running command does not depend on
/// it: the console sees Ctrl and the key C.
///
/// Everything else keeps the control byte: Claude Code, for one, reads the
/// character of a press and would get a plain letter.
pub fn ctrl_letter(key: &str) -> Option<Vec<u8>> {
    // Scan codes of A to Z (set 1), the same under every layout.
    const SCAN: [u8; 26] =
        [30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44];
    let &[letter] = key.as_bytes() else { return None };
    if !letter.is_ascii_alphabetic() {
        return None;
    }
    let vk = letter.to_ascii_uppercase();
    let scan = SCAN[(vk - b'A') as usize];
    let ch = vk.to_ascii_lowercase();
    // ESC [ key code ; scan code ; character ; down ; modifiers ; repeat _
    Some(format!("\x1b[{vk};{scan};{ch};1;8;1_\x1b[{vk};{scan};{ch};0;8;1_").into_bytes())
}

/// Returns the bytes to send for a key press, or `None` if the key means
/// nothing to a terminal (a lone modifier, for example). Shift+Enter and
/// Ctrl+Enter give the line feed here; the terminal asks [`new_line`] first
/// when it knows more about the program reading the keys.
pub fn encode(ks: &Keystroke, app_cursor: bool) -> Option<Vec<u8>> {
    let m = &ks.modifiers;
    let mods = modifier_param(ks);
    let plain = mods == 1;
    let key = ks.key.as_str();

    let csi_letter = |letter: char| -> Vec<u8> {
        if plain {
            if app_cursor {
                format!("\x1bO{letter}").into_bytes()
            } else {
                format!("\x1b[{letter}").into_bytes()
            }
        } else {
            format!("\x1b[1;{mods}{letter}").into_bytes()
        }
    };
    let csi_tilde = |n: u8| -> Vec<u8> {
        if plain {
            format!("\x1b[{n}~").into_bytes()
        } else {
            format!("\x1b[{n};{mods}~").into_bytes()
        }
    };
    let with_alt = |mut bytes: Vec<u8>| -> Vec<u8> {
        if m.alt {
            bytes.insert(0, 0x1b);
        }
        bytes
    };

    let bytes = match key {
        // Shift+Enter and Ctrl+Enter start a new line in the prompt of an
        // agent instead of sending what is typed.
        "enter" if (m.control || m.shift) && !m.alt => new_line(None),
        "enter" => with_alt(vec![b'\r']),
        "tab" if m.shift => b"\x1b[Z".to_vec(),
        "tab" => vec![b'\t'],
        "escape" => vec![0x1b],
        "backspace" if m.control => {
            // ConPTY reads 0x08 as Ctrl+Backspace; Unix shells expect ^W.
            vec![if cfg!(windows) { 0x08 } else { 0x17 }]
        }
        "backspace" => with_alt(vec![0x7f]),
        "up" => csi_letter('A'),
        "down" => csi_letter('B'),
        "right" => csi_letter('C'),
        "left" => csi_letter('D'),
        "home" => csi_letter('H'),
        "end" => csi_letter('F'),
        "insert" => csi_tilde(2),
        "delete" => csi_tilde(3),
        "pageup" => csi_tilde(5),
        "pagedown" => csi_tilde(6),
        "f1" | "f2" | "f3" | "f4" => {
            let letter = (b'P' + key.as_bytes()[1] - b'1') as char;
            if plain {
                format!("\x1bO{letter}").into_bytes()
            } else {
                format!("\x1b[1;{mods}{letter}").into_bytes()
            }
        }
        "f5" => csi_tilde(15),
        "f6" => csi_tilde(17),
        "f7" => csi_tilde(18),
        "f8" => csi_tilde(19),
        "f9" => csi_tilde(20),
        "f10" => csi_tilde(21),
        "f11" => csi_tilde(23),
        "f12" => csi_tilde(24),
        _ => {
            // Ctrl+Alt together is AltGr on many layouts: treat it as typing.
            let altgr = m.control && m.alt;
            if m.control && !altgr {
                let b = control_byte(key)?;
                return Some(vec![b]);
            }
            let text = match (&ks.key_char, key) {
                (Some(c), _) if !c.is_empty() => c.clone(),
                (_, "space") => " ".to_string(),
                (None, k) if m.alt && k.chars().count() == 1 => k.to_string(),
                _ => return None,
            };
            let mut bytes = text.into_bytes();
            if m.alt && !altgr {
                bytes.insert(0, 0x1b);
            }
            bytes
        }
    };
    Some(bytes)
}

/// The control character for Ctrl+key.
fn control_byte(key: &str) -> Option<u8> {
    match key {
        "space" | "2" | "@" => Some(0x00),
        "[" | "3" => Some(0x1b),
        "\\" | "4" => Some(0x1c),
        "]" | "5" => Some(0x1d),
        "6" | "^" => Some(0x1e),
        "/" | "7" | "_" | "-" => Some(0x1f),
        "8" | "?" => Some(0x7f),
        k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphabetic() => {
            Some(k.as_bytes()[0].to_ascii_lowercase() & 0x1f)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::Modifiers;

    fn ks(key: &str, ch: Option<&str>, control: bool, alt: bool, shift: bool) -> Keystroke {
        Keystroke {
            modifiers: Modifiers { control, alt, shift, ..Default::default() },
            key: key.into(),
            key_char: ch.map(Into::into),
        }
    }

    #[test]
    fn typing_and_control() {
        assert_eq!(encode(&ks("a", Some("a"), false, false, false), false).unwrap(), b"a");
        assert_eq!(encode(&ks("ф", Some("ф"), false, false, false), false).unwrap(), "ф".as_bytes());
        assert_eq!(encode(&ks("c", None, true, false, false), false).unwrap(), [0x03]);
        assert_eq!(encode(&ks("enter", None, false, false, false), false).unwrap(), b"\r");
        assert_eq!(encode(&ks("b", None, false, true, false), false).unwrap(), b"\x1bb");
    }

    #[test]
    fn ctrl_or_shift_enter_starts_a_new_line() {
        assert_eq!(encode(&ks("enter", None, true, false, false), false).unwrap(), b"\n");
        assert_eq!(encode(&ks("enter", None, false, false, true), false).unwrap(), b"\n");
        assert_eq!(encode(&ks("enter", None, false, true, false), false).unwrap(), b"\x1b\r");
    }

    #[test]
    fn a_new_line_suits_the_program_reading_the_keys() {
        assert_eq!(new_line(None), b"\n");
        assert_eq!(new_line(Some(KeyReader::Linux)), b"\n");
        // Whole key presses for the Windows console, down and up.
        assert_eq!(new_line(Some(KeyReader::Claude)), b"\x1b[13;28;10;1;8;1_\x1b[13;28;10;0;8;1_");
        assert_eq!(new_line(Some(KeyReader::Console)), b"\x1b[13;28;13;1;16;1_\x1b[13;28;13;0;16;1_");
    }

    #[test]
    fn escape_is_a_whole_key_press_for_the_windows_console() {
        assert_eq!(escape(false), [0x1b]);
        assert_eq!(escape(true), b"\x1b[27;1;27;1;0;1_\x1b[27;1;27;0;0;1_");
    }

    #[test]
    fn ctrl_letters_carry_the_letter_for_windows_powershell() {
        assert_eq!(ctrl_letter("c").unwrap(), b"\x1b[67;46;99;1;8;1_\x1b[67;46;99;0;8;1_");
        assert_eq!(ctrl_letter("r").unwrap(), b"\x1b[82;19;114;1;8;1_\x1b[82;19;114;0;8;1_");
        assert!(ctrl_letter("1").is_none() && ctrl_letter("enter").is_none() && ctrl_letter("ф").is_none());
    }

    #[test]
    fn arrows_and_modes() {
        assert_eq!(encode(&ks("up", None, false, false, false), false).unwrap(), b"\x1b[A");
        assert_eq!(encode(&ks("up", None, false, false, false), true).unwrap(), b"\x1bOA");
        assert_eq!(encode(&ks("right", None, true, false, false), true).unwrap(), b"\x1b[1;5C");
        assert_eq!(encode(&ks("delete", None, false, false, false), false).unwrap(), b"\x1b[3~");
        assert_eq!(encode(&ks("f1", None, false, false, false), false).unwrap(), b"\x1bOP");
        assert_eq!(encode(&ks("f5", None, false, false, true), false).unwrap(), b"\x1b[15;2~");
        assert_eq!(encode(&ks("tab", None, false, false, true), false).unwrap(), b"\x1b[Z");
    }

    #[test]
    fn lone_modifier_sends_nothing() {
        assert!(encode(&ks("shift", None, false, false, true), false).is_none());
    }
}
