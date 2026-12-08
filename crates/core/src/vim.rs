//! Vim's keys for the editor, worked out on plain text so they are tested
//! without a window: Normal, Insert, Visual and Visual Line modes; counts;
//! the operators `d c y > <` with motions and text objects; one register;
//! `.` to repeat a change; and a few `:` commands.
//!
//! The editor hands each key over with its text and cursor (byte offsets);
//! an [`Outcome`] says what to change. The cursor of Normal mode stands on a
//! character: the editor's caret just before it.

use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Normal,
    Insert,
    Visual,
    VisualLine,
}

/// What the editor does besides changing the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Undo,
    Redo,
    Save,
    Close,
    SaveAndClose,
    /// Open the editor's search.
    Search,
    /// A `:` command Vim has and this does not.
    Unknown(String),
}

/// What one key does.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Replace this byte range of the text with this text.
    pub edit: Option<(Range<usize>, String)>,
    /// Where the caret goes, in the text after the edit.
    pub cursor: Option<usize>,
    /// What is selected after the edit, and whether the caret is at its start.
    pub selection: Option<(Range<usize>, bool)>,
    pub command: Option<Command>,
    /// The key was used up: the editor must not see it.
    pub taken: bool,
}

impl Outcome {
    fn taken() -> Self {
        Self { taken: true, ..Self::default() }
    }

    fn at(cursor: usize) -> Self {
        Self { cursor: Some(cursor), taken: true, ..Self::default() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Exclusive,
    Inclusive,
    Linewise,
}

#[derive(Debug, Clone, Copy)]
struct Motion {
    to: usize,
    kind: Kind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    /// `dd`, `cc`, `yy`, `>>`: whole lines.
    Lines,
    Motion(Vec<String>),
    /// `iw`, `a(` and so on: inner or around, and the object's key.
    Object(bool, String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Cmd {
    Move { count: usize, counted: bool, motion: Vec<String> },
    Operate { op: char, count: usize, counted: bool, target: Target },
    /// A key that does something by itself, maybe with a character after it (`r`).
    Plain { count: usize, key: String, arg: Option<String> },
}

enum Parsed {
    Wait,
    Bad,
    Done(Cmd),
}

/// The last change, for `.`: its keys and what was typed after them.
#[derive(Debug, Clone)]
struct Change {
    keys: Vec<String>,
    inserted: Option<String>,
}

/// One editor's Vim: its mode and what it remembers between keys.
#[derive(Debug, Default)]
pub struct Vim {
    pub mode: Mode,
    /// The keys of a command not finished yet.
    pending: Vec<String>,
    /// What `y`, `d` and `c` took, and whether it is whole lines.
    register: (String, bool),
    /// Visual modes: where the selection started, and its moving end.
    anchor: usize,
    head: usize,
    /// The column `j` and `k` keep to.
    column: Option<usize>,
    /// The last `f`, `F`, `t` or `T` and its character, for `;` and `,`.
    last_find: Option<(char, char)>,
    last_change: Option<Change>,
    /// A change that went on into Insert mode: its keys, where typing began,
    /// and how long the text was then.
    recording: Option<(Vec<String>, usize, usize)>,
    /// The `:` line being typed.
    pub command_line: Option<String>,
    /// How many lines the editor shows, for `ctrl-d` and `ctrl-u`.
    pub view_lines: usize,
}

impl Vim {
    pub fn new() -> Self {
        Self { view_lines: 40, ..Self::default() }
    }

    /// The keys typed so far of a command, to show while it waits.
    pub fn pending(&self) -> String {
        self.pending.concat()
    }

    /// The selection was made some other way, by the mouse: Visual mode
    /// over it. `head` is the character at its moving end.
    pub fn select(&mut self, anchor: usize, head: usize) {
        self.mode = Mode::Visual;
        self.anchor = anchor;
        self.head = head;
        self.pending.clear();
    }

    /// Back to Normal mode, forgetting a command half typed.
    pub fn reset(&mut self) {
        self.mode = Mode::Normal;
        self.pending.clear();
        self.command_line = None;
        self.recording = None;
    }

    /// A key, in the editor's names: one character (`a`, `A`, `$`) or
    /// `escape`, `enter`, `backspace`, `left`, `ctrl-r` and the like.
    pub fn press(&mut self, key: &str, text: &str, cursor: usize) -> Outcome {
        let cursor = clip(text, cursor);
        if let Some(line) = self.command_line.as_mut() {
            return match key {
                "escape" => {
                    self.command_line = None;
                    Outcome::taken()
                }
                "backspace" => {
                    if line.pop().is_none() {
                        self.command_line = None;
                    }
                    Outcome::taken()
                }
                "enter" => {
                    let line = self.command_line.take().unwrap_or_default();
                    self.run_line(line.trim(), text)
                }
                _ if key.chars().count() == 1 => {
                    line.push_str(key);
                    Outcome::taken()
                }
                _ => Outcome::taken(),
            };
        }
        // Delete is `x` outside Insert mode.
        let key = if key == "delete" && self.mode != Mode::Insert { "x" } else { key };
        match self.mode {
            Mode::Insert => {
                if key != "escape" {
                    return Outcome::default();
                }
                self.leave_insert(text, cursor)
            }
            Mode::Normal => {
                if key == "escape" {
                    self.pending.clear();
                    return Outcome::default();
                }
                if is_ctrl(key) && !matches!(key, "ctrl-r" | "ctrl-d" | "ctrl-u") {
                    return Outcome::default();
                }
                self.pending.push(key.to_string());
                match parse(&self.pending) {
                    Parsed::Wait => Outcome::taken(),
                    Parsed::Bad => {
                        self.pending.clear();
                        Outcome::taken()
                    }
                    Parsed::Done(cmd) => {
                        let keys = std::mem::take(&mut self.pending);
                        let pos = normal_spot(text, cursor);
                        self.run(cmd, keys, text, pos, false)
                    }
                }
            }
            Mode::Visual | Mode::VisualLine => {
                if is_ctrl(key) && !matches!(key, "ctrl-d" | "ctrl-u") {
                    return Outcome::default();
                }
                self.pending.push(key.to_string());
                match parse_visual(&self.pending) {
                    Parsed::Wait => Outcome::taken(),
                    Parsed::Bad => {
                        self.pending.clear();
                        Outcome::taken()
                    }
                    Parsed::Done(cmd) => {
                        self.pending.clear();
                        self.run_visual(cmd, text)
                    }
                }
            }
        }
    }

    fn leave_insert(&mut self, text: &str, cursor: usize) -> Outcome {
        self.mode = Mode::Normal;
        if let Some((keys, from, len)) = self.recording.take() {
            // What was typed, if it was only typed in one place.
            let inserted = (cursor >= from && text.len() >= len && text.len() - len == cursor - from)
                .then(|| text[from..cursor].to_string());
            self.last_change = Some(Change { keys, inserted });
        }
        let back = if cursor > line_start(text, cursor) { prev(text, cursor) } else { cursor };
        // The editor also hears Escape, to close what it has open.
        Outcome { cursor: Some(back), ..Outcome::default() }
    }

    fn run_line(&mut self, line: &str, text: &str) -> Outcome {
        let command = match line {
            "" => return Outcome::taken(),
            "w" | "write" | "w!" => Command::Save,
            "q" | "quit" | "q!" | "quit!" | "close" => Command::Close,
            "wq" | "x" | "xit" | "exit" | "wq!" => Command::SaveAndClose,
            _ => {
                if let Ok(number) = line.parse::<usize>() {
                    let start = line_start_of(text, number.saturating_sub(1));
                    return Outcome::at(normal_spot(text, first_non_blank(text, start)));
                }
                Command::Unknown(line.to_string())
            }
        };
        Outcome { command: Some(command), ..Outcome::taken() }
    }

    fn run(&mut self, cmd: Cmd, keys: Vec<String>, text: &str, pos: usize, replay: bool) -> Outcome {
        let change = is_change(&cmd);
        let mut out = match cmd {
            Cmd::Move { count, counted, motion } => {
                let Some(m) = self.motion(text, pos, &motion, count, counted, false) else { return Outcome::taken() };
                if !matches!(motion[0].as_str(), "j" | "k" | "down" | "up" | "ctrl-d" | "ctrl-u") {
                    self.column = None;
                }
                let to = if m.kind == Kind::Linewise && !matches!(motion[0].as_str(), "j" | "k" | "down" | "up" | "ctrl-d" | "ctrl-u") {
                    first_non_blank(text, line_start(text, m.to))
                } else {
                    m.to
                };
                Outcome::at(normal_spot(text, to))
            }
            Cmd::Operate { op, count, counted, target } => self.operate(op, target, count, counted, text, pos),
            Cmd::Plain { count, key, arg } => self.plain(&key, arg.as_deref(), count, text, pos, replay),
        };
        if change && !replay {
            if self.mode == Mode::Insert {
                let len = edited_len(text, &out.edit);
                self.recording = out.cursor.map(|at| (keys, at, len));
            } else {
                self.last_change = Some(Change { keys, inserted: None });
            }
        }
        out.taken = true;
        out
    }

    /// Where a motion goes from `from`, or `None` where it cannot.
    fn motion(&mut self, text: &str, from: usize, keys: &[String], count: usize, counted: bool, operator: bool) -> Option<Motion> {
        let ls = line_start(text, from);
        let le = line_end(text, from);
        let exclusive = |to| Some(Motion { to, kind: Kind::Exclusive });
        let inclusive = |to| Some(Motion { to, kind: Kind::Inclusive });
        let linewise = |to| Some(Motion { to, kind: Kind::Linewise });
        match keys[0].as_str() {
            "h" | "left" | "backspace" => {
                let mut to = from;
                for _ in 0..count {
                    if to > ls {
                        to = prev(text, to);
                    }
                }
                exclusive(to)
            }
            "l" | "right" | " " => {
                let limit = if operator || le == ls { le } else { prev(text, le) };
                let mut to = from;
                for _ in 0..count {
                    if to < limit {
                        to = next(text, to);
                    }
                }
                exclusive(to)
            }
            key @ ("j" | "k" | "down" | "up" | "ctrl-d" | "ctrl-u") => {
                let down = matches!(key, "j" | "down" | "ctrl-d");
                let lines = if key.starts_with("ctrl") { (self.view_lines / 2).max(1) } else { count };
                let here = line_index(text, from);
                let last = line_index(text, text.len());
                let target = if down { (here + lines).min(last) } else { here.saturating_sub(lines) };
                if target == here && !key.starts_with("ctrl") {
                    return None;
                }
                let column = *self.column.get_or_insert_with(|| column(text, from));
                linewise(at_column(text, line_start_of(text, target), column, !operator))
            }
            key @ ("enter" | "+" | "-" | "_") => {
                let here = line_index(text, from);
                let last = line_index(text, text.len());
                let target = match key {
                    "-" => here.checked_sub(count)?,
                    "_" => (here + count - 1).min(last),
                    _ if here + count > last => return None,
                    _ => here + count,
                };
                linewise(first_non_blank(text, line_start_of(text, target)))
            }
            key @ ("w" | "W") => {
                let mut to = from;
                for _ in 0..count {
                    to = word_forward(text, to, key == "W");
                }
                exclusive(to)
            }
            key @ ("e" | "E") => {
                let mut to = from;
                for _ in 0..count {
                    to = word_end(text, to, key == "E");
                }
                inclusive(to)
            }
            key @ ("b" | "B") => {
                let mut to = from;
                for _ in 0..count {
                    to = word_back(text, to, key == "B");
                }
                exclusive(to)
            }
            "0" | "home" => exclusive(ls),
            "^" => exclusive(first_non_blank(text, ls)),
            "$" | "end" => {
                self.column = Some(usize::MAX);
                let start = line_start_of(text, (line_index(text, from) + count - 1).min(line_index(text, text.len())));
                let end = line_end(text, start);
                if end == start { exclusive(start) } else { inclusive(prev(text, end)) }
            }
            "G" => {
                let last = line_index(text, text.len());
                let target = if counted { (count - 1).min(last) } else { last };
                linewise(first_non_blank(text, line_start_of(text, target)))
            }
            "g" if keys.get(1).is_some_and(|k| k == "g") => {
                let target = if counted { count - 1 } else { 0 };
                linewise(first_non_blank(text, line_start_of(text, target)))
            }
            key @ ("f" | "F" | "t" | "T") => {
                let ch = keys.get(1)?.chars().next()?;
                let kind = key.chars().next()?;
                self.last_find = Some((kind, ch));
                find(text, from, kind, ch, count, false)
            }
            key @ (";" | ",") => {
                let (kind, ch) = self.last_find?;
                let kind = if key == "," { flip(kind) } else { kind };
                find(text, from, kind, ch, count, true)
            }
            "%" => inclusive(matching_bracket(text, from)?),
            _ => None,
        }
    }

    fn operate(&mut self, op: char, target: Target, count: usize, counted: bool, text: &str, pos: usize) -> Outcome {
        let (range, lines) = match target {
            Target::Lines => {
                let here = line_index(text, pos);
                let last = line_index(text, text.len());
                (line_start(text, pos)..line_end(text, line_start_of(text, (here + count - 1).min(last))), true)
            }
            Target::Object(inner, key) => match object(text, pos, inner, &key) {
                Some(range) => (range, false),
                None => return Outcome::taken(),
            },
            Target::Motion(mut keys) => {
                // `cw` on a word changes to its end, as `ce` does.
                let on_word = char_at(text, pos).is_some_and(|c| !c.is_whitespace());
                if op == 'c' && on_word && (keys[0] == "w" || keys[0] == "W") {
                    keys[0] = if keys[0] == "w" { "e".into() } else { "E".into() };
                }
                let Some(m) = self.motion(text, pos, &keys, count, counted, true) else { return Outcome::taken() };
                let mut to = m.to;
                // An exclusive motion that ends at the start of a later line
                // ends at the end of the line before it.
                if m.kind == Kind::Exclusive && to > pos && to == line_start(text, to) && line_index(text, to) > line_index(text, pos) {
                    to = prev(text, to);
                }
                let (low, high) = (pos.min(to), pos.max(to));
                match m.kind {
                    Kind::Linewise => (line_start(text, low)..line_end(text, high), true),
                    Kind::Exclusive => (low..high, false),
                    Kind::Inclusive => (low..next(text, high).max(high), false),
                }
            }
        };
        self.apply_operator(op, range, lines, text, pos)
    }

    /// `op` over `range`; `lines` means whole lines, from the start of the
    /// first to the end of the last (its line break not included).
    fn apply_operator(&mut self, op: char, range: Range<usize>, lines: bool, text: &str, pos: usize) -> Outcome {
        match op {
            'y' => {
                self.register = if lines { (format!("{}\n", &text[range.clone()]), true) } else { (text[range.clone()].to_string(), false) };
                let to = if lines { at_column(text, range.start, column(text, pos), true).min(pos.max(range.start)) } else { range.start };
                Outcome::at(normal_spot(text, to))
            }
            'd' => {
                if lines {
                    self.register = (format!("{}\n", &text[range.clone()]), true);
                    let cut = whole_lines(text, range);
                    let at = cut.start;
                    let after = replaced(text, &cut, "");
                    let to = first_non_blank(&after, line_start(&after, at.min(after.len())));
                    finish(text, (cut, String::new()), normal_spot(&after, to), &after)
                } else {
                    self.register = (text[range.clone()].to_string(), false);
                    let after = replaced(text, &range, "");
                    let to = normal_spot(&after, range.start);
                    finish(text, (range, String::new()), to, &after)
                }
            }
            'c' => {
                self.mode = Mode::Insert;
                if lines {
                    self.register = (format!("{}\n", &text[range.clone()]), true);
                    let indent = indentation(text, range.start).to_string();
                    let to = range.start + indent.len();
                    Outcome { edit: Some((range, indent)), cursor: Some(to), ..Outcome::taken() }
                } else {
                    self.register = (text[range.clone()].to_string(), false);
                    let to = range.start;
                    Outcome { edit: Some((range, String::new())), cursor: Some(to), ..Outcome::taken() }
                }
            }
            '>' | '<' => {
                let start = line_start(text, range.start);
                let end = line_end(text, range.end.max(start));
                let block = &text[start..end];
                let unit = if block.starts_with('\t') { "\t" } else { "    " };
                let shifted: Vec<String> = block
                    .split('\n')
                    .map(|line| {
                        if op == '>' {
                            if line.trim().is_empty() { line.to_string() } else { format!("{unit}{line}") }
                        } else if let Some(rest) = line.strip_prefix('\t') {
                            rest.to_string()
                        } else {
                            let spaces = line.len() - line.trim_start_matches(' ').len();
                            line[spaces.min(4)..].to_string()
                        }
                    })
                    .collect();
                let new = shifted.join("\n");
                let after = replaced(text, &(start..end), &new);
                let to = first_non_blank(&after, start);
                finish(text, (start..end, new), normal_spot(&after, to), &after)
            }
            '~' | 'u' | 'U' => {
                let new: String = text[range.clone()]
                    .chars()
                    .map(|c| match op {
                        'u' => c.to_lowercase().collect::<String>(),
                        'U' => c.to_uppercase().collect(),
                        _ if c.is_uppercase() => c.to_lowercase().collect(),
                        _ => c.to_uppercase().collect(),
                    })
                    .collect();
                let after = replaced(text, &range, &new);
                let to = normal_spot(&after, range.start);
                finish(text, (range, new), to, &after)
            }
            _ => Outcome::taken(),
        }
    }

    fn plain(&mut self, key: &str, arg: Option<&str>, count: usize, text: &str, pos: usize, replay: bool) -> Outcome {
        let ls = line_start(text, pos);
        let le = line_end(text, pos);
        let insert = |vim: &mut Self, at: usize| {
            vim.mode = Mode::Insert;
            Outcome::at(at)
        };
        match key {
            "i" => insert(self, pos),
            "a" => insert(self, if pos < le { next(text, pos) } else { pos }),
            "I" => insert(self, first_non_blank(text, ls)),
            "A" => insert(self, le),
            "o" | "O" => {
                self.mode = Mode::Insert;
                let indent = indentation(text, ls).to_string();
                if key == "o" {
                    let new = format!("\n{indent}");
                    let to = le + new.len();
                    Outcome { edit: Some((le..le, new)), cursor: Some(to), ..Outcome::taken() }
                } else {
                    let to = ls + indent.len();
                    Outcome { edit: Some((ls..ls, format!("{indent}\n"))), cursor: Some(to), ..Outcome::taken() }
                }
            }
            "x" => self.operate('d', Target::Motion(vec!["l".into()]), count, false, text, pos),
            "X" => self.operate('d', Target::Motion(vec!["h".into()]), count, false, text, pos),
            "D" => self.operate('d', Target::Motion(vec!["$".into()]), count, false, text, pos),
            "C" => self.operate('c', Target::Motion(vec!["$".into()]), count, false, text, pos),
            "s" => self.operate('c', Target::Motion(vec!["l".into()]), count, false, text, pos),
            "S" => self.operate('c', Target::Lines, count, false, text, pos),
            "Y" => self.operate('y', Target::Lines, count, false, text, pos),
            "p" | "P" => self.put(key == "p", count, text, pos),
            "J" => self.join(count.max(2), text, pos),
            "r" => {
                let Some(ch) = arg.and_then(|a| a.chars().next()) else { return Outcome::taken() };
                let mut end = pos;
                for _ in 0..count {
                    if end >= le {
                        return Outcome::taken();
                    }
                    end = next(text, end);
                }
                let new: String = std::iter::repeat_n(ch, count).collect();
                let after = replaced(text, &(pos..end), &new);
                let to = pos + new.len() - ch.len_utf8();
                finish(text, (pos..end, new), to, &after)
            }
            "~" => {
                let mut end = pos;
                for _ in 0..count {
                    if end < le {
                        end = next(text, end);
                    }
                }
                if end == pos {
                    return Outcome::taken();
                }
                let out = self.apply_operator('~', pos..end, false, text, pos);
                let after = match &out.edit {
                    Some((range, new)) => replaced(text, range, new),
                    None => text.to_string(),
                };
                Outcome { cursor: Some(normal_spot(&after, end)), ..out }
            }
            "u" => Outcome { command: Some(Command::Undo), ..Outcome::taken() },
            "ctrl-r" => Outcome { command: Some(Command::Redo), ..Outcome::taken() },
            "v" | "V" => {
                self.mode = if key == "v" { Mode::Visual } else { Mode::VisualLine };
                self.anchor = pos;
                self.head = pos;
                self.selection(text)
            }
            "." if !replay => self.repeat(text, pos),
            ":" => {
                self.command_line = Some(String::new());
                Outcome::taken()
            }
            "/" => Outcome { command: Some(Command::Search), ..Outcome::taken() },
            "Z" => match arg {
                Some("Z") => Outcome { command: Some(Command::SaveAndClose), ..Outcome::taken() },
                Some("Q") => Outcome { command: Some(Command::Close), ..Outcome::taken() },
                _ => Outcome::taken(),
            },
            _ => Outcome::taken(),
        }
    }

    fn put(&mut self, after: bool, count: usize, text: &str, pos: usize) -> Outcome {
        let (saved, lines) = self.register.clone();
        if saved.is_empty() {
            return Outcome::taken();
        }
        let many = saved.repeat(count);
        if lines {
            let (at, new) = if after {
                let le = line_end(text, pos);
                if le == text.len() {
                    // The last line has no line break to put the lines after.
                    (le, format!("\n{}", many.strip_suffix('\n').unwrap_or(&many)))
                } else {
                    (le + 1, many)
                }
            } else {
                (line_start(text, pos), many)
            };
            let first = if new.starts_with('\n') { at + 1 } else { at };
            let result = replaced(text, &(at..at), &new);
            let to = first_non_blank(&result, first);
            finish(text, (at..at, new), normal_spot(&result, to), &result)
        } else {
            let at = if after && pos < line_end(text, pos) { next(text, pos) } else { pos };
            let result = replaced(text, &(at..at), &many);
            let to = prev(&result, at + many.len()).max(at);
            finish(text, (at..at, many), to, &result)
        }
    }

    fn join(&mut self, lines: usize, text: &str, pos: usize) -> Outcome {
        let start = line_start(text, pos);
        let mut out = String::new();
        let mut end = line_end(text, start);
        out.push_str(&text[start..end]);
        let mut joint = None;
        for _ in 1..lines {
            if end >= text.len() {
                break;
            }
            let next_start = end + 1;
            let next_end = line_end(text, next_start);
            let rest = text[next_start..next_end].trim_start();
            let trimmed = out.trim_end_matches([' ', '\t']).len();
            out.truncate(trimmed);
            joint = Some(start + out.len());
            if !rest.is_empty() && !rest.starts_with(')') && !out.is_empty() {
                out.push(' ');
            }
            out.push_str(rest);
            end = next_end;
        }
        let Some(joint) = joint else { return Outcome::taken() };
        let result = replaced(text, &(start..end), &out);
        finish(text, (start..end, out), normal_spot(&result, joint), &result)
    }

    fn repeat(&mut self, text: &str, pos: usize) -> Outcome {
        let Some(change) = self.last_change.clone() else { return Outcome::taken() };
        let Parsed::Done(cmd) = parse(&change.keys) else { return Outcome::taken() };
        let out = self.run(cmd, change.keys.clone(), text, pos, true);
        if self.mode != Mode::Insert {
            return out;
        }
        // Type again what was typed, then leave Insert mode as Escape does.
        self.mode = Mode::Normal;
        let mut result = match &out.edit {
            Some((range, new)) => replaced(text, range, new),
            None => text.to_string(),
        };
        let mut at = out.cursor.unwrap_or(pos);
        if let Some(typed) = &change.inserted {
            result.insert_str(at, typed);
            at += typed.len();
        }
        let at = if at > line_start(&result, at) { prev(&result, at) } else { at };
        let edit = diff(text, &result);
        Outcome { edit: Some(edit), cursor: Some(normal_spot(&result, at)), ..Outcome::taken() }
    }

    fn run_visual(&mut self, cmd: Cmd, text: &str) -> Outcome {
        self.anchor = clip(text, self.anchor);
        self.head = clip(text, self.head);
        match cmd {
            Cmd::Move { count, counted, motion } => {
                let Some(m) = self.motion(text, self.head, &motion, count, counted, false) else { return self.selection(text) };
                self.head = normal_spot(text, m.to);
                self.selection(text)
            }
            Cmd::Operate { target: Target::Object(inner, key), .. } => {
                if let Some(range) = object(text, self.head, inner, &key).filter(|r| !r.is_empty()) {
                    self.anchor = range.start;
                    self.head = prev(text, range.end);
                }
                self.selection(text)
            }
            Cmd::Plain { key, .. } => {
                let lines = self.mode == Mode::VisualLine;
                let (low, high) = (self.anchor.min(self.head), self.anchor.max(self.head));
                let range = if lines { line_start(text, low)..line_end(text, high) } else { low..next(text, high).max(high) };
                match key.as_str() {
                    "escape" => {
                        self.mode = Mode::Normal;
                        Outcome { cursor: Some(normal_spot(text, self.head)), ..Outcome::default() }
                    }
                    "v" | "V" => {
                        let wanted = if key == "v" { Mode::Visual } else { Mode::VisualLine };
                        if self.mode == wanted {
                            self.mode = Mode::Normal;
                            return Outcome::at(normal_spot(text, self.head));
                        }
                        self.mode = wanted;
                        self.selection(text)
                    }
                    "o" => {
                        std::mem::swap(&mut self.anchor, &mut self.head);
                        self.selection(text)
                    }
                    "d" | "x" | "X" | "D" => {
                        self.mode = Mode::Normal;
                        let lines = lines || key == "X" || key == "D";
                        let range = if lines { line_start(text, low)..line_end(text, high) } else { range };
                        self.apply_operator('d', range, lines, text, low)
                    }
                    "y" => {
                        self.mode = Mode::Normal;
                        self.apply_operator('y', range.clone(), lines, text, range.start)
                    }
                    "c" | "s" => self.apply_operator('c', range, lines, text, low),
                    ">" | "<" => {
                        self.mode = Mode::Normal;
                        self.apply_operator(key.chars().next().unwrap_or('>'), range, true, text, low)
                    }
                    "~" | "u" | "U" => {
                        self.mode = Mode::Normal;
                        self.apply_operator(key.chars().next().unwrap_or('~'), range, false, text, low)
                    }
                    "J" => {
                        self.mode = Mode::Normal;
                        let count = line_index(text, high) - line_index(text, low) + 1;
                        self.join(count.max(2), text, low)
                    }
                    "p" | "P" => {
                        self.mode = Mode::Normal;
                        let saved = self.register.0.clone();
                        let cut = if lines { whole_lines(text, range.clone()) } else { range.clone() };
                        // Over whole lines the text goes in as lines, with the
                        // line break the cut took on the same side.
                        let body = saved.strip_suffix('\n').unwrap_or(&saved);
                        let new = if !lines {
                            saved.clone()
                        } else if cut.end > range.end {
                            format!("{body}\n")
                        } else if cut.start < range.start {
                            format!("\n{body}")
                        } else {
                            body.to_string()
                        };
                        self.register = (text[range.clone()].to_string(), lines);
                        let result = replaced(text, &cut, &new);
                        finish(text, (cut.clone(), new), normal_spot(&result, cut.start), &result)
                    }
                    ":" => {
                        self.mode = Mode::Normal;
                        self.command_line = Some(String::new());
                        Outcome::at(normal_spot(text, self.head))
                    }
                    _ => self.selection(text),
                }
            }
            Cmd::Operate { .. } => self.selection(text),
        }
    }

    /// The selection of a Visual mode, as the editor shows it.
    fn selection(&self, text: &str) -> Outcome {
        let (low, high) = (self.anchor.min(self.head), self.anchor.max(self.head));
        let range = if self.mode == Mode::VisualLine {
            let end = line_end(text, high);
            line_start(text, low)..if end < text.len() { end + 1 } else { end }
        } else {
            low..next(text, high).max(high)
        };
        Outcome { selection: Some((range, self.head < self.anchor)), ..Outcome::taken() }
    }
}

/// Whether a command changes the text, for `.` to repeat.
fn is_change(cmd: &Cmd) -> bool {
    match cmd {
        Cmd::Move { .. } => false,
        Cmd::Operate { op, .. } => *op != 'y',
        Cmd::Plain { key, .. } => matches!(
            key.as_str(),
            "i" | "a" | "I" | "A" | "o" | "O" | "x" | "X" | "D" | "C" | "s" | "S" | "p" | "P" | "J" | "r" | "~"
        ),
    }
}

fn is_ctrl(key: &str) -> bool {
    key.starts_with("ctrl-")
}

fn flip(kind: char) -> char {
    match kind {
        'f' => 'F',
        'F' => 'f',
        't' => 'T',
        _ => 't',
    }
}

/// A count at `keys[from..]`: digits, the first not 0.
fn count(keys: &[String], from: usize) -> (Option<usize>, usize) {
    let mut i = from;
    let mut value: Option<usize> = None;
    while let Some(key) = keys.get(i) {
        let Some(digit) = key.parse::<usize>().ok().filter(|_| key.len() == 1) else { break };
        if digit == 0 && value.is_none() {
            break;
        }
        value = Some(value.unwrap_or(0).saturating_mul(10).saturating_add(digit).min(99_999));
        i += 1;
    }
    (value, i)
}

/// Whether `keys` make a whole motion.
fn motion_status(keys: &[String]) -> Parsed {
    let Some(first) = keys.first() else { return Parsed::Wait };
    let one = |done: bool| if done { Parsed::Done(Cmd::Plain { count: 1, key: String::new(), arg: None }) } else { Parsed::Bad };
    match first.as_str() {
        "h" | "j" | "k" | "l" | "w" | "W" | "b" | "B" | "e" | "E" | "0" | "^" | "$" | "G" | "%" | ";" | "," | "+" | "-" | "_"
        | "left" | "right" | "up" | "down" | "home" | "end" | "enter" | "backspace" | " " | "ctrl-d" | "ctrl-u" => one(keys.len() == 1),
        "g" => match keys.get(1).map(String::as_str) {
            None => Parsed::Wait,
            Some("g") => one(keys.len() == 2),
            Some(_) => Parsed::Bad,
        },
        "f" | "F" | "t" | "T" => match keys.get(1) {
            None => Parsed::Wait,
            Some(ch) => one(keys.len() == 2 && ch.chars().count() == 1),
        },
        _ => Parsed::Bad,
    }
}

fn operator(key: &str) -> Option<char> {
    match key {
        "d" | "c" | "y" | ">" | "<" => key.chars().next(),
        _ => None,
    }
}

fn is_object(key: &str) -> bool {
    matches!(key, "w" | "W" | "\"" | "'" | "`" | "(" | ")" | "b" | "{" | "}" | "B" | "[" | "]" | "<" | ">")
}

fn parse(keys: &[String]) -> Parsed {
    let (first, mut i) = count(keys, 0);
    let Some(key) = keys.get(i).map(String::as_str) else { return Parsed::Wait };
    if let Some(op) = operator(key) {
        i += 1;
        let (second, j) = count(keys, i);
        i = j;
        let Some(next) = keys.get(i).map(String::as_str) else { return Parsed::Wait };
        let count = first.unwrap_or(1).saturating_mul(second.unwrap_or(1));
        let counted = first.is_some() || second.is_some();
        if next == key {
            return if i + 1 == keys.len() { Parsed::Done(Cmd::Operate { op, count, counted, target: Target::Lines }) } else { Parsed::Bad };
        }
        if next == "i" || next == "a" {
            return match keys.get(i + 1) {
                None => Parsed::Wait,
                Some(object) if is_object(object) && i + 2 == keys.len() => {
                    Parsed::Done(Cmd::Operate { op, count, counted, target: Target::Object(next == "i", object.clone()) })
                }
                Some(_) => Parsed::Bad,
            };
        }
        return match motion_status(&keys[i..]) {
            Parsed::Done(_) => Parsed::Done(Cmd::Operate { op, count, counted, target: Target::Motion(keys[i..].to_vec()) }),
            other => other,
        };
    }
    let counted = first.is_some();
    let count = first.unwrap_or(1);
    match motion_status(&keys[i..]) {
        Parsed::Done(_) => return Parsed::Done(Cmd::Move { count, counted, motion: keys[i..].to_vec() }),
        Parsed::Wait => return Parsed::Wait,
        Parsed::Bad => {}
    }
    let plain = |arg: Option<String>| Parsed::Done(Cmd::Plain { count, key: key.to_string(), arg });
    match key {
        "r" | "Z" => match keys.get(i + 1) {
            None => Parsed::Wait,
            Some(arg) if arg.chars().count() == 1 && i + 2 == keys.len() => plain(Some(arg.clone())),
            Some(_) => Parsed::Bad,
        },
        "i" | "a" | "I" | "A" | "o" | "O" | "x" | "X" | "D" | "C" | "s" | "S" | "Y" | "p" | "P" | "u" | "J" | "~" | "v" | "V" | "."
        | ":" | "/" | "ctrl-r"
            if i + 1 == keys.len() =>
        {
            plain(None)
        }
        _ => Parsed::Bad,
    }
}

fn parse_visual(keys: &[String]) -> Parsed {
    let (first, i) = count(keys, 0);
    let Some(key) = keys.get(i).map(String::as_str) else { return Parsed::Wait };
    if key == "i" || key == "a" {
        return match keys.get(i + 1) {
            None => Parsed::Wait,
            Some(object) if is_object(object) => {
                Parsed::Done(Cmd::Operate { op: 'v', count: 1, counted: false, target: Target::Object(key == "i", object.clone()) })
            }
            Some(_) => Parsed::Bad,
        };
    }
    match motion_status(&keys[i..]) {
        Parsed::Done(_) => {
            return Parsed::Done(Cmd::Move { count: first.unwrap_or(1), counted: first.is_some(), motion: keys[i..].to_vec() });
        }
        Parsed::Wait => return Parsed::Wait,
        Parsed::Bad => {}
    }
    match key {
        "escape" | "v" | "V" | "o" | "d" | "x" | "X" | "D" | "y" | "c" | "s" | ">" | "<" | "~" | "u" | "U" | "J" | "p" | "P" | ":" => {
            Parsed::Done(Cmd::Plain { count: 1, key: key.to_string(), arg: None })
        }
        _ => Parsed::Bad,
    }
}

// Places in the text, as byte offsets on character boundaries.

fn clip(text: &str, pos: usize) -> usize {
    let mut pos = pos.min(text.len());
    while !text.is_char_boundary(pos) {
        pos -= 1;
    }
    pos
}

fn next(text: &str, pos: usize) -> usize {
    text[pos..].chars().next().map_or(pos, |c| pos + c.len_utf8())
}

fn prev(text: &str, pos: usize) -> usize {
    text[..pos].chars().next_back().map_or(pos, |c| pos - c.len_utf8())
}

fn char_at(text: &str, pos: usize) -> Option<char> {
    text.get(pos..)?.chars().next()
}

fn line_start(text: &str, pos: usize) -> usize {
    text[..pos].rfind('\n').map_or(0, |i| i + 1)
}

fn line_end(text: &str, pos: usize) -> usize {
    text[pos..].find('\n').map_or(text.len(), |i| pos + i)
}

fn line_index(text: &str, pos: usize) -> usize {
    text[..pos].matches('\n').count()
}

/// The start of line `index`, or of the last line.
fn line_start_of(text: &str, index: usize) -> usize {
    if index == 0 {
        return 0;
    }
    text.match_indices('\n').nth(index - 1).map_or_else(|| line_start(text, text.len()), |(i, _)| i + 1)
}

fn indentation(text: &str, line_start: usize) -> &str {
    let end = line_end(text, line_start);
    let line = &text[line_start..end];
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

fn first_non_blank(text: &str, line_start: usize) -> usize {
    line_start + indentation(text, line_start).len()
}

fn column(text: &str, pos: usize) -> usize {
    text[line_start(text, pos)..pos].chars().count()
}

/// The place `column` characters into a line, or its end; in Normal mode
/// not past its last character.
fn at_column(text: &str, line_start: usize, column: usize, normal: bool) -> usize {
    let end = line_end(text, line_start);
    let mut pos = line_start;
    for _ in 0..column {
        if pos >= end {
            break;
        }
        pos = next(text, pos);
    }
    if normal && pos == end && pos > line_start { prev(text, pos) } else { pos }
}

/// Where Normal mode's cursor can stand: on a character, not on the line
/// break of a line that has characters.
fn normal_spot(text: &str, pos: usize) -> usize {
    let pos = clip(text, pos);
    if pos == line_end(text, pos) && pos > line_start(text, pos) { prev(text, pos) } else { pos }
}

/// Whole lines with a line break, for deleting them: the one after them,
/// or for the last lines the one before.
fn whole_lines(text: &str, range: Range<usize>) -> Range<usize> {
    if range.end < text.len() {
        range.start..range.end + 1
    } else if range.start > 0 {
        range.start - 1..range.end
    } else {
        range
    }
}

fn replaced(text: &str, range: &Range<usize>, new: &str) -> String {
    let mut out = String::with_capacity(text.len() + new.len());
    out.push_str(&text[..range.start]);
    out.push_str(new);
    out.push_str(&text[range.end..]);
    out
}

fn edited_len(text: &str, edit: &Option<(Range<usize>, String)>) -> usize {
    match edit {
        Some((range, new)) => text.len() - range.len() + new.len(),
        None => text.len(),
    }
}

fn finish(_text: &str, edit: (Range<usize>, String), cursor: usize, _after: &str) -> Outcome {
    Outcome { edit: Some(edit), cursor: Some(cursor), ..Outcome::taken() }
}

/// The one replacement that turns `old` into `new`.
fn diff(old: &str, new: &str) -> (Range<usize>, String) {
    let mut start = old.bytes().zip(new.bytes()).take_while(|(a, b)| a == b).count();
    while !old.is_char_boundary(start) || !new.is_char_boundary(start) {
        start -= 1;
    }
    let most = old.len().min(new.len()) - start;
    let mut tail = old.bytes().rev().zip(new.bytes().rev()).take(most).take_while(|(a, b)| a == b).count();
    while !old.is_char_boundary(old.len() - tail) || !new.is_char_boundary(new.len() - tail) {
        tail -= 1;
    }
    (start..old.len() - tail, new[start..new.len() - tail].to_string())
}

fn class(c: char, big: bool) -> u8 {
    if c.is_whitespace() {
        0
    } else if big || c.is_alphanumeric() || c == '_' {
        1
    } else {
        2
    }
}

fn word_forward(text: &str, mut pos: usize, big: bool) -> usize {
    let Some(c) = char_at(text, pos) else { return pos };
    let kind = class(c, big);
    if kind != 0 {
        while char_at(text, pos).is_some_and(|c| class(c, big) == kind) {
            pos = next(text, pos);
        }
    }
    while let Some(c) = char_at(text, pos) {
        if !c.is_whitespace() {
            break;
        }
        let after = next(text, pos);
        // An empty line is a word of its own.
        if c == '\n' && char_at(text, after) == Some('\n') {
            return after;
        }
        pos = after;
    }
    pos
}

fn word_end(text: &str, pos: usize, big: bool) -> usize {
    let mut pos = next(text, pos);
    while char_at(text, pos).is_some_and(char::is_whitespace) {
        pos = next(text, pos);
    }
    let Some(c) = char_at(text, pos) else { return prev(text, pos) };
    let kind = class(c, big);
    loop {
        let after = next(text, pos);
        match char_at(text, after) {
            Some(c) if class(c, big) == kind => pos = after,
            _ => return pos,
        }
    }
}

fn word_back(text: &str, pos: usize, big: bool) -> usize {
    if pos == 0 {
        return 0;
    }
    let mut pos = prev(text, pos);
    while pos > 0 && char_at(text, pos).is_some_and(char::is_whitespace) {
        if char_at(text, pos) == Some('\n') && text.as_bytes()[pos - 1] == b'\n' {
            return pos;
        }
        pos = prev(text, pos);
    }
    let Some(c) = char_at(text, pos) else { return pos };
    let kind = class(c, big);
    while pos > 0 {
        let before = prev(text, pos);
        if char_at(text, before).is_some_and(|c| class(c, big) == kind) {
            pos = before;
        } else {
            break;
        }
    }
    pos
}

/// `f`, `F`, `t` or `T` within the line. `again` is `;` or `,`, which steps
/// over the character `t` stopped beside.
fn find(text: &str, from: usize, kind: char, ch: char, count: usize, again: bool) -> Option<Motion> {
    let ls = line_start(text, from);
    let le = line_end(text, from);
    let mut pos = from;
    for i in 0..count {
        if kind == 'f' || kind == 't' {
            let mut start = next(text, pos);
            if kind == 't' && (i > 0 || again) {
                start = next(text, start);
            }
            let found = text.get(start..le)?.find(ch)? + start;
            pos = found;
        } else {
            let mut end = pos;
            if kind == 'T' && (i > 0 || again) {
                end = prev(text, end);
            }
            let found = text.get(ls..end)?.rfind(ch)? + ls;
            pos = found;
        }
    }
    match kind {
        'f' => Some(Motion { to: pos, kind: Kind::Inclusive }),
        't' => Some(Motion { to: prev(text, pos), kind: Kind::Inclusive }),
        'F' => Some(Motion { to: pos, kind: Kind::Exclusive }),
        _ => Some(Motion { to: next(text, pos), kind: Kind::Exclusive }),
    }
}

fn matching_bracket(text: &str, from: usize) -> Option<usize> {
    let le = line_end(text, from);
    let (at, open) = text[from..le].char_indices().find(|(_, c)| "()[]{}".contains(*c))?;
    let at = from + at;
    let (opening, closing, forward) = match open {
        '(' => ('(', ')', true),
        '[' => ('[', ']', true),
        '{' => ('{', '}', true),
        ')' => ('(', ')', false),
        ']' => ('[', ']', false),
        _ => ('{', '}', false),
    };
    let mut depth = 0usize;
    if forward {
        for (i, c) in text[at..].char_indices() {
            if c == opening {
                depth += 1;
            } else if c == closing {
                depth -= 1;
                if depth == 0 {
                    return Some(at + i);
                }
            }
        }
    } else {
        for (i, c) in text[..=at].char_indices().rev() {
            if c == closing {
                depth += 1;
            } else if c == opening {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
        }
    }
    None
}

/// The bracket that closes the one at `open`.
fn closing_of(text: &str, open: usize, opening: char, closing: char) -> Option<usize> {
    let mut depth = 0usize;
    for (i, c) in text[open..].char_indices() {
        if c == opening {
            depth += 1;
        } else if c == closing {
            depth -= 1;
            if depth == 0 {
                return Some(open + i);
            }
        }
    }
    None
}

/// The range of a text object at `pos`: `inner` or around.
fn object(text: &str, pos: usize, inner: bool, key: &str) -> Option<Range<usize>> {
    match key {
        "w" | "W" => {
            let big = key == "W";
            let c = char_at(text, pos).filter(|c| *c != '\n')?;
            let kind = class(c, big);
            let same = |p: usize| char_at(text, p).is_some_and(|c| c != '\n' && class(c, big) == kind);
            let mut start = pos;
            while start > 0 && same(prev(text, start)) {
                start = prev(text, start);
            }
            let mut end = pos;
            while same(end) {
                end = next(text, end);
            }
            if inner {
                return Some(start..end);
            }
            // Around: with the blanks after it, or else the ones before.
            let blank = |p: usize| char_at(text, p).is_some_and(|c| c == ' ' || c == '\t');
            let mut around = end;
            while blank(around) {
                around = next(text, around);
            }
            if around > end {
                return Some(start..around);
            }
            while start > line_start(text, start) && blank(prev(text, start)) {
                start = prev(text, start);
            }
            Some(start..end)
        }
        "\"" | "'" | "`" => {
            let quote = key.chars().next()?;
            let ls = line_start(text, pos);
            let le = line_end(text, pos);
            let quotes: Vec<usize> = text[ls..le].match_indices(quote).map(|(i, _)| ls + i).collect();
            let pair = quotes
                .chunks(2)
                .filter(|pair| pair.len() == 2)
                .map(|pair| (pair[0], pair[1]))
                .find(|&(_, close)| pos <= close)?;
            Some(if inner { pair.0 + 1..pair.1 } else { pair.0..pair.1 + 1 })
        }
        _ => {
            let (opening, closing) = match key {
                "(" | ")" | "b" => ('(', ')'),
                "{" | "}" | "B" => ('{', '}'),
                "[" | "]" => ('[', ']'),
                _ => ('<', '>'),
            };
            // The opening bracket around `pos`, counting pairs inside.
            let mut depth = 0usize;
            let mut open = None;
            let here = char_at(text, pos);
            if here == Some(opening) {
                open = Some(pos);
            } else {
                let start = if here == Some(closing) { pos } else { next(text, pos) };
                for (i, c) in text[..start].char_indices().rev() {
                    if c == closing && i != pos {
                        depth += 1;
                    } else if c == opening {
                        if depth == 0 {
                            open = Some(i);
                            break;
                        }
                        depth -= 1;
                    }
                }
            }
            let open = open?;
            let close = closing_of(text, open, opening, closing)?;
            Some(if inner { open + opening.len_utf8()..close } else { open..close + closing.len_utf8() })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Command, Mode, Outcome, Vim, diff};

    /// Types `keys` (space between them) into `text`, the cursor at the `|`.
    /// Gives the text after, with the cursor marked again.
    fn typed(start: &str, keys: &str) -> String {
        let mut vim = Vim::new();
        typed_with(&mut vim, start, keys)
    }

    fn typed_with(vim: &mut Vim, start: &str, keys: &str) -> String {
        let mut cursor = start.find('|').expect("a cursor");
        let mut text = start.replacen('|', "", 1);
        for key in keys.split(' ').filter(|k| !k.is_empty()) {
            let key = if key == "<space>" { " " } else { key };
            let out = vim.press(key, &text, cursor);
            apply(&mut text, &mut cursor, out);
        }
        let mut marked = text.clone();
        marked.insert(cursor, '|');
        marked
    }

    fn apply(text: &mut String, cursor: &mut usize, out: Outcome) {
        if let Some((range, new)) = out.edit {
            text.replace_range(range, &new);
        }
        if let Some((range, reversed)) = out.selection {
            *cursor = if reversed { range.start } else { range.end };
        }
        if let Some(at) = out.cursor {
            *cursor = at;
        }
    }

    /// Typing in Insert mode, as the editor does it.
    fn insert(vim: &mut Vim, text: &mut String, cursor: &mut usize, typed: &str) {
        assert_eq!(vim.mode, Mode::Insert);
        text.insert_str(*cursor, typed);
        *cursor += typed.len();
    }

    #[test]
    fn motions_move_the_cursor() {
        assert_eq!(typed("|one two three", "w"), "one |two three");
        assert_eq!(typed("|one two three", "2 w"), "one two |three");
        assert_eq!(typed("one two |three", "b b"), "|one two three");
        assert_eq!(typed("|one two", "e"), "on|e two");
        assert_eq!(typed("|foo.bar baz", "w w"), "foo.|bar baz");
        assert_eq!(typed("|foo.bar baz", "W"), "foo.bar |baz");
        assert_eq!(typed("  |one two", "$"), "  one tw|o");
        assert_eq!(typed("  one t|wo", "0"), "|  one two");
        assert_eq!(typed("  one t|wo", "^"), "  |one two");
        assert_eq!(typed("|abc\ndefgh\nij", "l l j"), "abc\nde|fgh\nij");
        // `j` keeps its column through a shorter line.
        assert_eq!(typed("abcd|e\nxy\nabcdef", "j j"), "abcde\nxy\nabcd|ef");
        assert_eq!(typed("a\nb\nc|\nd", "g g"), "|a\nb\nc\nd");
        assert_eq!(typed("|a\nb\n  c\nd", "3 G"), "a\nb\n  |c\nd");
        assert_eq!(typed("|a\nb\nc", "G"), "a\nb\n|c");
        assert_eq!(typed("|a(b)c, d", "f ,"), "a(b)c|, d");
        assert_eq!(typed("|a(b)c, d", "t ,"), "a(b)|c, d");
        assert_eq!(typed("|a,b,c,d", "f , ;"), "a,b|,c,d");
        assert_eq!(typed("|if (a(b)) {", "%"), "if (a(b)|) {");
        // `l` stops on the last character; an empty line is a word.
        assert_eq!(typed("a|b", "l l"), "a|b");
        assert_eq!(typed("|one\n\ntwo", "w"), "one\n|\ntwo");
    }

    #[test]
    fn operators_take_motions_and_objects() {
        assert_eq!(typed("|one two three", "d w"), "|two three");
        assert_eq!(typed("one |two three", "d 2 w"), "one| ");
        assert_eq!(typed("one |two", "d w"), "one| ");
        assert_eq!(typed("one tw|o\nthree", "d w"), "one t|w\nthree");
        assert_eq!(typed("one t|wo three", "d i w"), "one | three");
        assert_eq!(typed("one t|wo three", "d a w"), "one |three");
        assert_eq!(typed("say(\"he|llo\")", "d i \""), "say(\"|\")");
        assert_eq!(typed("f(a, |b)", "d i ("), "f(|)");
        assert_eq!(typed("f(a, |b)", "d a b"), "|f");
        assert_eq!(typed("one |two three", "d $"), "one| ");
        assert_eq!(typed("one |two three", "D"), "one| ");
        assert_eq!(typed("a|bc", "x x"), "|a");
        assert_eq!(typed("ab|c", "X"), "a|c");
        assert_eq!(typed("one\nt|wo\nthree", "d d"), "one\n|three");
        assert_eq!(typed("one\ntwo\nthr|ee", "d d"), "one\n|two");
        assert_eq!(typed("o|ne\ntwo\nthree", "2 d d"), "|three");
        assert_eq!(typed("o|ne\ntwo\nthree", "d j"), "|three");
        assert_eq!(typed("one\n  tw|o\nthree", "> >"), "one\n      |two\nthree");
        assert_eq!(typed("one\n      tw|o", "< <"), "one\n  |two");
    }

    #[test]
    fn changes_go_into_insert_mode() {
        let mut vim = Vim::new();
        assert_eq!(typed_with(&mut vim, "one |two three", "c w"), "one | three");
        assert_eq!(vim.mode, Mode::Insert);
        assert_eq!(typed("one |two three", "c i w"), "one | three");
        assert_eq!(typed("  one t|wo", "c c"), "  |");
        assert_eq!(typed("  one t|wo", "S"), "  |");
        assert_eq!(typed("one |two three", "C"), "one |");
        assert_eq!(typed("|ab", "s"), "|b");
        assert_eq!(typed("  o|ne\ntwo", "o"), "  one\n  |\ntwo");
        assert_eq!(typed("one\n  t|wo", "O"), "one\n  |\n  two");
        assert_eq!(typed("  o|ne", "I"), "  |one");
        assert_eq!(typed("o|ne", "A"), "one|");
        assert_eq!(typed("o|ne", "a"), "on|e");
        // Escape leaves Insert mode one character back.
        let mut vim = Vim::new();
        let out = vim.press("i", "abc", 2);
        assert_eq!(out.cursor, Some(2));
        let out = vim.press("escape", "abc", 2);
        assert_eq!((vim.mode, out.cursor, out.taken), (Mode::Normal, Some(1), false));
    }

    #[test]
    fn yank_put_and_the_rest() {
        assert_eq!(typed("|one two", "y w P"), "one| one two");
        assert_eq!(typed("|one two", "y w $ p"), "one twoone| ");
        assert_eq!(typed("o|ne\ntwo", "y y j p"), "one\ntwo\n|one");
        assert_eq!(typed("o|ne\ntwo", "y y P"), "|one\none\ntwo");
        assert_eq!(typed("o|ne\ntwo", "d d p"), "two\n|one");
        assert_eq!(typed("a|b", "x p"), "a|b");
        assert_eq!(typed("o|ne\n  two\nthree", "J"), "one| two\nthree");
        assert_eq!(typed("o|ne\ntwo\nthree", "3 J"), "one two| three");
        assert_eq!(typed("|abc", "r x"), "|xbc");
        assert_eq!(typed("|abc", "2 r x"), "x|xc");
        assert_eq!(typed("|aBc", "~ ~"), "Ab|c");
        let mut vim = Vim::new();
        assert_eq!(vim.press("u", "a", 0).command, Some(Command::Undo));
        assert_eq!(vim.press("ctrl-r", "a", 0).command, Some(Command::Redo));
    }

    #[test]
    fn a_dot_repeats_the_last_change() {
        assert_eq!(typed("|a b c d", "d w ."), "|c d");
        assert_eq!(typed("|abcd", "x . ."), "|d");
        // A change with typing: `cw`, a word typed, Escape, then `.` on the next word.
        let mut vim = Vim::new();
        let mut text = "one two three".to_string();
        let mut cursor = 0;
        for key in ["c", "w"] {
            let out = vim.press(key, &text, cursor);
            apply(&mut text, &mut cursor, out);
        }
        insert(&mut vim, &mut text, &mut cursor, "ONE");
        let out = vim.press("escape", &text, cursor);
        apply(&mut text, &mut cursor, out);
        assert_eq!((text.as_str(), cursor), ("ONE two three", 2));
        for key in ["w", "."] {
            let out = vim.press(key, &text, cursor);
            apply(&mut text, &mut cursor, out);
        }
        assert_eq!((text.as_str(), cursor), ("ONE ONE three", 6));
    }

    #[test]
    fn visual_modes_select_and_act() {
        let mut vim = Vim::new();
        let out = vim.press("v", "one two", 0);
        assert_eq!(out.selection, Some((0..1, false)));
        let out = vim.press("e", "one two", 0);
        assert_eq!(out.selection, Some((0..3, false)));
        assert_eq!(vim.mode, Mode::Visual);
        assert_eq!(typed("|one two", "v e d"), "| two");
        assert_eq!(typed("one t|wo three", "v i w y P"), "one tw|otwo three");
        assert_eq!(typed("one\nt|wo\nthree", "V d"), "one\n|three");
        assert_eq!(typed("one\nt|wo\nthree", "V j d"), "|one");
        assert_eq!(typed("|ab cd", "v e U"), "|AB cd");
        assert_eq!(typed("o|ne\ntwo", "V j >"), "    |one\n    two");
        let mut vim = Vim::new();
        let out = vim.press("V", "a\nb", 0);
        assert_eq!(out.selection, Some((0..2, false)));
        let out = vim.press("escape", "a\nb", 0);
        assert_eq!((vim.mode, out.cursor), (Mode::Normal, Some(0)));
        // A selection made with the mouse becomes Visual mode.
        let mut vim = Vim::new();
        vim.select(4, 6);
        let out = vim.press("d", "one two three", 7);
        assert_eq!(out.edit, Some((4..7, String::new())));
    }

    #[test]
    fn the_command_line_saves_and_closes() {
        let mut vim = Vim::new();
        let run = |vim: &mut Vim, keys: &[&str]| keys.iter().map(|k| vim.press(k, "a\nb\nc", 0)).last().unwrap();
        assert_eq!(run(&mut vim, &[":", "w", "enter"]).command, Some(Command::Save));
        assert_eq!(run(&mut vim, &[":", "w", "q", "enter"]).command, Some(Command::SaveAndClose));
        assert_eq!(run(&mut vim, &[":", "q", "enter"]).command, Some(Command::Close));
        assert_eq!(run(&mut vim, &[":", "3", "enter"]).cursor, Some(4));
        assert_eq!(run(&mut vim, &[":", "x", "y", "z", "enter"]).command, Some(Command::Unknown("xyz".into())));
        assert_eq!(vim.press(":", "", 0).taken, true);
        assert_eq!(vim.command_line.as_deref(), Some(""));
        vim.press("escape", "", 0);
        assert_eq!(vim.command_line, None);
        assert_eq!(run(&mut vim, &["Z", "Z"]).command, Some(Command::SaveAndClose));
    }

    #[test]
    fn keys_vim_does_not_know_are_kept_from_the_text() {
        let mut vim = Vim::new();
        // A letter with no command is still taken: it must not be typed.
        assert!(vim.press("q", "abc", 0).taken);
        assert!(vim.press("d", "abc", 0).taken);
        assert_eq!(vim.pending(), "d");
        assert!(vim.press("escape", "abc", 0).edit.is_none());
        assert_eq!(vim.pending(), "");
        // Shortcuts with Ctrl go on to the editor.
        assert!(!vim.press("ctrl-s", "abc", 0).taken);
        // In Insert mode everything but Escape goes to the editor.
        vim.press("i", "abc", 0);
        assert!(!vim.press("q", "abc", 0).taken);
        // Multibyte text.
        assert_eq!(typed("|жук и пёс", "w x"), "жук | пёс");
    }

    #[test]
    fn diff_finds_the_one_change() {
        assert_eq!(diff("abcdef", "abXYef"), (2..4, "XY".to_string()));
        assert_eq!(diff("aaa", "aaaa"), (3..3, "a".to_string()));
        assert_eq!(diff("пёс", "пос"), (2..4, "о".to_string()));
    }
}
