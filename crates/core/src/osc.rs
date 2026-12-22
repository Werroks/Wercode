//! Picks what the emulator ignores out of the raw PTY stream: the shell's
//! working directory and a program's request for a notification.
//!
//! Shells announce the directory with `OSC 7 ; file://host/path` (most Unix
//! shells, when set up) or `OSC 9 ; 9 ; path` (the Windows convention).
//! Programs ask for a notification with `OSC 9 ; text` (iTerm2's way, which
//! Codex uses) or `OSC 777 ; notify ; title ; body` (urxvt's, used by Ghostty
//! and WezTerm). The bytes are scanned here on their way to the emulator.

use std::path::PathBuf;

use crate::commands::Mark;

/// Longest OSC payload worth keeping; anything longer is not a directory.
const MAX_PAYLOAD: usize = 4096;

#[derive(Default)]
enum State {
    #[default]
    Ground,
    /// Saw ESC.
    Escape,
    /// Inside `ESC ]` ... collecting the payload.
    Osc,
    /// Inside an OSC and saw ESC (expecting `\` to finish it).
    OscEscape,
}

#[derive(Default)]
pub struct OscScanner {
    state: State,
    payload: Vec<u8>,
}

/// What one chunk of output announced.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// The last working directory announced.
    pub cwd: Option<PathBuf>,
    /// A program asked for a notification.
    pub notification: bool,
    /// Where commands begin and end (`OSC 133`), each with the number of
    /// bytes of the chunk up to the end of the sequence that says so.
    pub marks: Vec<(usize, Mark)>,
}

impl OscScanner {
    /// Feeds a chunk of output. Sequences may be split across chunks.
    pub fn feed(&mut self, bytes: &[u8]) -> Found {
        let mut found = Found::default();
        for (at, &b) in bytes.iter().enumerate() {
            match self.state {
                State::Ground => {
                    if b == 0x1b {
                        self.state = State::Escape;
                    }
                }
                State::Escape => {
                    self.state = match b {
                        b']' => {
                            self.payload.clear();
                            State::Osc
                        }
                        0x1b => State::Escape,
                        _ => State::Ground,
                    };
                }
                State::Osc => match b {
                    0x07 => {
                        parse(&self.payload, at + 1, &mut found);
                        self.state = State::Ground;
                    }
                    0x1b => self.state = State::OscEscape,
                    _ => {
                        if self.payload.len() < MAX_PAYLOAD {
                            self.payload.push(b);
                        }
                    }
                },
                State::OscEscape => {
                    if b == b'\\' {
                        parse(&self.payload, at + 1, &mut found);
                    }
                    self.state = State::Ground;
                }
            }
        }
        found
    }
}

fn parse(payload: &[u8], end: usize, found: &mut Found) {
    let Ok(text) = std::str::from_utf8(payload) else { return };
    if let Some(mark) = Mark::parse(text) {
        found.marks.push((end, mark));
    } else if is_notification(text) {
        found.notification = true;
    } else if let Some(dir) = directory(text) {
        found.cwd = Some(dir);
    }
}

/// `9;text`, unless the text is one of ConEmu's numbered commands (`9;9;path`
/// for the directory, `9;4;state;progress` for progress), or `777;notify;…`.
fn is_notification(text: &str) -> bool {
    if let Some(rest) = text.strip_prefix("9;") {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let numbered = digits > 0 && matches!(rest.as_bytes().get(digits), None | Some(b';'));
        return !numbered && !rest.is_empty();
    }
    text.starts_with("777;notify;")
}

fn directory(text: &str) -> Option<PathBuf> {
    if let Some(path) = text.strip_prefix("9;9;") {
        let path = path.trim().trim_matches('"');
        return (!path.is_empty()).then(|| PathBuf::from(path));
    }
    let url = text.strip_prefix("7;")?;
    let rest = url.strip_prefix("file://")?;
    // Skip the host name: the path starts at the first slash.
    let path = &rest[rest.find('/')?..];
    let decoded = percent_decode(path);
    // `file:///C:/Users` on Windows: drop the slash before the drive letter.
    let bytes = decoded.as_bytes();
    let decoded = if bytes.len() >= 3 && bytes[0] == b'/' && bytes[2] == b':' {
        decoded[1..].to_string()
    } else {
        decoded
    };
    (!decoded.is_empty()).then(|| PathBuf::from(decoded))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(v) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Notices the Windows console asking for its own encoding of key presses
/// (`CSI ? 9001 h`, "win32 input mode") and dropping it again (`CSI ? 9001 l`).
/// The console under every Windows terminal (ConPTY) asks as it starts. Keys
/// sent that way reach the program as whole key presses, with Ctrl and Shift,
/// which a plain byte cannot carry. The emulator ignores the request, so the
/// bytes are scanned here on their way to it.
#[derive(Default)]
pub struct Win32InputScanner {
    /// The end of the last chunk, for a request split across two.
    tail: Vec<u8>,
}

const WIN32_ON: &[u8] = b"\x1b[?9001h";
const WIN32_OFF: &[u8] = b"\x1b[?9001l";

impl Win32InputScanner {
    /// Feeds a chunk of output. Returns whether the mode is on after it, if
    /// the chunk switched it.
    pub fn feed(&mut self, bytes: &[u8]) -> Option<bool> {
        let mut joined = std::mem::take(&mut self.tail);
        joined.extend_from_slice(bytes);
        let mut found = None;
        for window in joined.windows(WIN32_ON.len()) {
            if window == WIN32_ON {
                found = Some(true);
            } else if window == WIN32_OFF {
                found = Some(false);
            }
        }
        // Less than one whole request is kept, so none is counted twice.
        let keep = joined.len().min(WIN32_ON.len() - 1);
        self.tail = joined[joined.len() - keep..].to_vec();
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_come_with_their_place() {
        let mut s = OscScanner::default();
        let found = s.feed(b"\x1b]133;D;1\x07\x1b]133;A\x1b\\$ \x1b]133;");
        assert_eq!(found.marks, [(10, Mark::Done(Some(1))), (19, Mark::Prompt)]);
        assert_eq!(s.feed(b"B\x07ls").marks, [(2, Mark::Input)]);
    }

    fn cwd(s: &mut OscScanner, bytes: &[u8]) -> Option<PathBuf> {
        let found = s.feed(bytes);
        assert!(!found.notification);
        found.cwd
    }

    #[test]
    fn windows_style() {
        let mut s = OscScanner::default();
        let got = cwd(&mut s, b"text\x1b]9;9;C:\\Users\\me\\proj\x07PS> ");
        assert_eq!(got, Some(PathBuf::from("C:\\Users\\me\\proj")));
    }

    #[test]
    fn osc7_with_escapes_and_st_terminator() {
        let mut s = OscScanner::default();
        let got = cwd(&mut s, b"\x1b]7;file://host/home/me/my%20dir\x1b\\$ ");
        assert_eq!(got, Some(PathBuf::from("/home/me/my dir")));
        let got = cwd(&mut s, b"\x1b]7;file:///C:/Users/me\x07");
        assert_eq!(got, Some(PathBuf::from("C:/Users/me")));
    }

    #[test]
    fn split_across_chunks_and_other_osc_ignored() {
        let mut s = OscScanner::default();
        assert_eq!(cwd(&mut s, b"\x1b]0;window title\x07\x1b]9;9;D:\\wo"), None);
        assert_eq!(cwd(&mut s, b"rk\x07"), Some(PathBuf::from("D:\\work")));
        assert_eq!(cwd(&mut s, b"\x1b[31mred\x1b[0m"), None);
    }

    /// Git Bash's `pwd -W` ends the path with a line break; a shell where
    /// it fails reports nothing, and that is not a notification either.
    #[test]
    fn a_line_break_after_the_path_is_dropped() {
        let mut s = OscScanner::default();
        let got = cwd(&mut s, b"\x1b]9;9;C:/Users/me/my dir\n\x07");
        assert_eq!(got, Some(PathBuf::from("C:/Users/me/my dir")));
        assert_eq!(cwd(&mut s, b"\x1b]9;9;\x07"), None);
    }

    /// Codex and others ask for a notification; ConEmu's numbered commands
    /// (progress, the directory) are not one.
    #[test]
    fn notifications() {
        let mut s = OscScanner::default();
        let asks = |s: &mut OscScanner, bytes: &[u8]| s.feed(bytes).notification;
        assert!(asks(&mut s, b"\x1b]9;Codex wants your approval\x07"));
        assert!(asks(&mut s, b"\x1b]9;3 tests failed\x1b\\"));
        assert!(asks(&mut s, b"\x1b]777;notify;Claude;Done\x07"));
        assert!(!asks(&mut s, b"\x1b]777;noti"), "not finished yet");
        assert!(asks(&mut s, b"fy;t;b\x07"), "split across chunks");
        assert!(!asks(&mut s, b"\x1b]9;4;1;50\x07"), "progress");
        assert!(!asks(&mut s, b"\x1b]9;12\x07"));
        assert!(!asks(&mut s, b"\x1b]9;\x07"), "nothing to say");
        assert!(!asks(&mut s, b"\x1b]0;title\x07\x1b]777;preexec\x07"));
        let found = s.feed(b"\x1b]9;9;C:\\work\x07\x1b]9;done\x07");
        assert_eq!(found, Found { cwd: Some(PathBuf::from("C:\\work")), notification: true, marks: Vec::new() });
    }

    #[test]
    fn the_console_asks_for_win32_input_and_drops_it() {
        let mut s = Win32InputScanner::default();
        // What ConPTY writes first, once the cursor position is answered.
        assert_eq!(s.feed(b"\x1b[6n"), None);
        assert_eq!(s.feed(b"\x1b[?9001h\x1b[?1004h\x1b[m"), Some(true));
        assert_eq!(s.feed(b"plain output"), None);
        // Split across two chunks, and counted once.
        assert_eq!(s.feed(b"bye\x1b[?90"), None);
        assert_eq!(s.feed(b"01l"), Some(false));
        assert_eq!(s.feed(b"\x1b[?25h"), None);
        assert_eq!(s.feed(b"\x1b[?9001l\x1b[?9001h"), Some(true), "the last one counts");
    }
}
