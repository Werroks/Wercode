//! Where each command in a terminal began and ended, as its shell says with
//! `OSC 133`: `A` before the prompt, `B` after it, `C` when a command starts
//! and `D` with its exit code when it is over.
//!
//! The place of a prompt must survive scrolling, a full history and lines
//! that wrap anew in a narrower window. So it is not counted in lines: the
//! cells of the prompt carry the number of the command, in the attribute
//! made for links, and the emulator moves them about with the text.
//!
//! After a change of size the Windows console prints the whole screen again,
//! and a shell its prompt, as plain text without the numbers. So the lines of
//! the prompts are noted before, and found again by their text.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::{Dimensions as _, Scroll};
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::Term;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::vte::ansi::{Handler as _, Hyperlink};

const TAG: &str = "wercode-prompt";
/// More commands than this are not remembered; their output still is.
const KEPT: usize = 10_000;
/// How long after a change of size the screen may still be printed again.
const REPRINT: Duration = Duration::from_secs(3);

/// What a shell said at one point of its output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// The prompt begins.
    Prompt,
    /// The prompt is over; what follows is typed by the user.
    Input,
    /// The command has been sent off; what follows is its output.
    Output,
    /// The command is over, with its exit code if the shell told.
    Done(Option<i32>),
}

impl Mark {
    /// Reads the text of an OSC sequence.
    pub fn parse(text: &str) -> Option<Mark> {
        let mut parts = text.strip_prefix("133;")?.split(';');
        Some(match parts.next()? {
            "A" => Mark::Prompt,
            "B" => Mark::Input,
            "C" => Mark::Output,
            "D" => Mark::Done(parts.next().and_then(|code| code.trim().parse().ok())),
            _ => return None,
        })
    }
}

/// How a command went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Running,
    /// Over, with its exit code if known.
    Done(Option<i32>),
}

/// A command whose prompt is on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shown {
    pub number: u64,
    /// The row of the screen its prompt starts on.
    pub row: usize,
    /// `None` for one the shell says nothing about: an empty line, or one
    /// still being typed.
    pub outcome: Option<Outcome>,
    pub took: Option<Duration>,
    /// The one the user went to last.
    pub chosen: bool,
}

struct Ran {
    /// Lines from the start of the prompt to the output, a wrapped one
    /// counting once.
    above: usize,
    started: Instant,
    took: Option<Duration>,
    outcome: Outcome,
}

/// A prompt as it was before a change of size.
struct Noted {
    number: u64,
    /// The prompt alone, and its whole line with what was typed after it.
    prompt: String,
    line: String,
}

/// The commands of one terminal.
#[derive(Default)]
pub struct Commands {
    last: u64,
    running: Option<u64>,
    ran: BTreeMap<u64, Ran>,
    chosen: Option<u64>,
    noted: Vec<Noted>,
    /// Until when the noted prompts are looked for.
    reprint_until: Option<Instant>,
}

impl Commands {
    /// The size is about to change: notes where the prompts on screen are.
    pub fn before_resize<T>(&mut self, term: &Term<T>, now: Instant) {
        let mut noted: Vec<Noted> = prompts(term, near_screen(term))
            .into_iter()
            .map(|(number, line)| {
                let (prompt, line) = texts(term, line, number);
                Noted { number, prompt, line }
            })
            .collect();
        // In the middle of a drag some may be lost and not found again yet.
        if self.reprint_until.is_some_and(|until| now < until) {
            for old in self.noted.drain(..) {
                if noted.iter().all(|n| n.number != old.number) {
                    noted.push(old);
                }
            }
            noted.sort_by_key(|n| n.number);
        }
        self.noted = noted;
        self.reprint_until = Some(now + REPRINT);
    }

    /// Gives the prompts printed again their numbers back. Called after
    /// every piece of output; does nothing unless the size has just changed.
    pub fn after_output<T>(&mut self, term: &mut Term<T>, now: Instant) {
        match self.reprint_until {
            Some(until) if now < until => {}
            Some(_) => {
                self.reprint_until = None;
                self.noted.clear();
                return;
            }
            None => return,
        }
        let top = near_screen(term);
        let there = prompts(term, top);
        // From the newest up: each is above the one after it.
        let mut below = term.bottommost_line() + 1i32;
        for noted in self.noted.iter().rev() {
            if let Some((_, line)) = there.iter().find(|(number, _)| *number == noted.number) {
                below = *line;
                continue;
            }
            // Not above an older one that kept its number.
            let floor = there.iter().rev().find(|(number, _)| *number < noted.number).map_or(top, |(_, line)| *line + 1i32);
            let mut line = below - 1i32;
            while line >= floor {
                let starts = line == term.topmost_line() || !wraps(term, line - 1i32);
                if starts && number_in(term, line).is_none() {
                    let text = whole_line(term, line);
                    // In the last one the user may have typed on.
                    let same = text == noted.line || (noted.number == self.last && text.starts_with(&noted.prompt));
                    if same && !noted.prompt.is_empty() {
                        give_number(term, line, noted.prompt.chars().count(), noted.number);
                        below = line;
                        break;
                    }
                }
                line -= 1i32;
            }
        }
    }

    /// Takes in what the shell said, with the emulator exactly that far.
    pub fn mark<T: EventListener>(&mut self, mark: Mark, term: &mut Term<T>, now: Instant) {
        // Whatever comes after a prompt is not part of it.
        term.set_hyperlink(None);
        match mark {
            Mark::Prompt => {
                self.last += 1;
                term.set_hyperlink(Some(Hyperlink { id: Some(TAG.into()), uri: self.last.to_string() }));
            }
            Mark::Input => {}
            Mark::Output if self.last > 0 => {
                let ran = Ran { above: lines_since(term, self.last), started: now, took: None, outcome: Outcome::Running };
                self.ran.insert(self.last, ran);
                self.running = Some(self.last);
                if self.ran.len() > KEPT {
                    self.ran.pop_first();
                }
            }
            Mark::Output => {}
            // Shells say it before every prompt, also when nothing ran.
            Mark::Done(code) => {
                if let Some(ran) = self.running.take().and_then(|number| self.ran.get_mut(&number)) {
                    ran.took = Some(now.saturating_duration_since(ran.started));
                    ran.outcome = Outcome::Done(code);
                }
            }
        }
    }

    /// The user is typing again: no command is chosen any more.
    pub fn forget_choice(&mut self) {
        self.chosen = None;
    }

    pub fn shown<T: EventListener>(&self, term: &Term<T>) -> Vec<Shown> {
        let top = -(term.grid().display_offset() as i32);
        // A prompt of several lines may have begun above the screen.
        let mut before = (Line(top - 1) >= term.topmost_line()).then(|| number_in(term, Line(top - 1))).flatten();
        let mut shown = Vec::new();
        for row in 0..term.screen_lines() {
            let Some(number) = number_in(term, Line(top + row as i32)) else { continue };
            if before.replace(number) == Some(number) {
                continue;
            }
            let ran = self.ran.get(&number);
            shown.push(Shown {
                number,
                row,
                outcome: ran.map(|ran| ran.outcome),
                took: ran.and_then(|ran| ran.took),
                chosen: self.chosen == Some(number),
            });
        }
        shown
    }

    /// The prompts that a command was run at, with the lines they start on.
    fn places<T: EventListener>(&self, term: &Term<T>) -> Vec<(u64, Line)> {
        let mut all = prompts(term, term.topmost_line());
        if self.ran.is_empty() {
            // A shell that does not tell when a command starts (cmd): each
            // prompt but the one waiting now.
            all.retain(|(number, _)| *number != self.last);
        } else {
            all.retain(|(number, _)| self.ran.contains_key(number));
        }
        all
    }

    /// Goes to the command before the chosen one, or after it, and scrolls
    /// it into view. With none chosen it starts from the last. Past the last
    /// one it goes back to the bottom. False if there is nowhere to go.
    pub fn step<T: EventListener>(&mut self, older: bool, term: &mut Term<T>) -> bool {
        let places = self.places(term);
        let at = self.chosen.and_then(|chosen| places.iter().position(|(number, _)| *number == chosen));
        let next = match (at, older) {
            (None, true) => places.last(),
            (Some(at), true) => at.checked_sub(1).and_then(|at| places.get(at)),
            (Some(at), false) => places.get(at + 1),
            (None, false) => None,
        };
        match next {
            Some(&(number, line)) => {
                self.chosen = Some(number);
                let offset = term.grid().display_offset() as i32;
                let row = line.0 + offset;
                if row < 0 || row >= term.screen_lines() as i32 {
                    // Its prompt goes to the top, so the output shows below it.
                    term.scroll_display(Scroll::Delta((-line.0).max(0) - offset));
                }
                true
            }
            None if !older && at.is_some() => {
                self.chosen = None;
                term.scroll_display(Scroll::Bottom);
                true
            }
            None => false,
        }
    }

    /// What a command printed: the one with this number, else the chosen
    /// one, else the last. `None` when it printed nothing.
    pub fn output<T: EventListener>(&self, number: Option<u64>, term: &Term<T>) -> Option<String> {
        let number = number.or(self.chosen).or_else(|| self.places(term).last().map(|(number, _)| *number))?;
        let all = prompts(term, term.topmost_line());
        let at = all.iter().position(|(n, _)| *n == number)?;
        let first = all[at].1;
        let end = match all.get(at + 1) {
            Some((_, next)) => *next - 1i32,
            None => term.grid().cursor.point.line,
        };
        let mut start = first;
        match self.ran.get(&number) {
            Some(ran) => {
                let mut left = ran.above;
                while left > 0 && start <= end {
                    left -= usize::from(!wraps(term, start));
                    start += 1i32;
                }
            }
            None => {
                // Below the last line of the prompt and what was typed there.
                let same = |line: Line| line <= end && number_in(term, line) == Some(number);
                while same(start + 1i32) {
                    start += 1i32;
                }
                while start <= end && wraps(term, start) {
                    start += 1i32;
                }
                start += 1i32;
            }
        }
        if start > end {
            return None;
        }
        let text = term.bounds_to_string(Point::new(start, Column(0)), Point::new(end, term.last_column()));
        let text = text.trim_end();
        (!text.is_empty()).then(|| text.to_string())
    }
}

fn number_of(cell: &Cell) -> Option<u64> {
    let link = cell.hyperlink()?;
    (link.id() == TAG).then(|| link.uri().parse().ok()).flatten()
}

/// The command whose prompt has cells on this line.
fn number_in<T>(term: &Term<T>, line: Line) -> Option<u64> {
    let row = &term.grid()[line];
    (0..term.columns()).find_map(|column| number_of(&row[Column(column)]))
}

fn wraps<T>(term: &Term<T>, line: Line) -> bool {
    term.grid()[line][term.last_column()].flags.contains(Flags::WRAPLINE)
}

/// The top of the part a change of size can touch: the screen, and as much
/// above it as may slide in.
fn near_screen<T>(term: &Term<T>) -> Line {
    Line(-(term.screen_lines() as i32)).max(term.topmost_line())
}

/// The cells of a line and of those it wraps into, without the second halves
/// of wide characters.
fn cells<T>(term: &Term<T>, first: Line) -> Vec<(Point, &Cell)> {
    let mut found = Vec::new();
    let mut line = first;
    loop {
        for column in (0..term.columns()).map(Column) {
            let cell = &term.grid()[line][column];
            if !cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                found.push((Point::new(line, column), cell));
            }
        }
        if !wraps(term, line) || line >= term.bottommost_line() {
            return found;
        }
        line += 1i32;
    }
}

fn whole_line<T>(term: &Term<T>, line: Line) -> String {
    cells(term, line).iter().map(|(_, cell)| cell.c).collect::<String>().trim_end().to_string()
}

/// The prompt with this number on a line, and the whole line.
fn texts<T>(term: &Term<T>, line: Line, number: u64) -> (String, String) {
    let cells = cells(term, line);
    let end = cells.iter().rposition(|(_, cell)| number_of(cell) == Some(number)).map_or(0, |at| at + 1);
    let prompt = cells[..end].iter().map(|(_, cell)| cell.c).collect::<String>().trim_end().to_string();
    (prompt, whole_line(term, line))
}

fn give_number<T>(term: &mut Term<T>, line: Line, length: usize, number: u64) {
    let link: alacritty_terminal::term::cell::Hyperlink =
        Hyperlink { id: Some(TAG.into()), uri: number.to_string() }.into();
    let points: Vec<Point> = cells(term, line).into_iter().take(length).map(|(point, _)| point).collect();
    for point in points {
        term.grid_mut()[point].set_hyperlink(Some(link.clone()));
    }
}

/// Every prompt from line `top` down, oldest first, with the line it starts on.
fn prompts<T>(term: &Term<T>, top: Line) -> Vec<(u64, Line)> {
    let mut found: Vec<(u64, Line)> = Vec::new();
    for line in top.0..=term.bottommost_line().0 {
        if let Some(number) = number_in(term, Line(line))
            && found.last().is_none_or(|(last, _)| *last != number)
        {
            found.push((number, Line(line)));
        }
    }
    found
}

/// The lines from the start of a prompt to the cursor.
fn lines_since<T>(term: &Term<T>, number: u64) -> usize {
    let cursor = term.grid().cursor.point.line;
    let mut first = None;
    let mut line = cursor;
    while line >= term.topmost_line() {
        match number_in(term, line) {
            Some(n) if n == number => first = Some(line),
            // Another prompt: this one's is no longer there.
            Some(_) => break,
            None => {}
        }
        // Its own lines are all found once something else is above them.
        if first.is_some_and(|first| first - line > 3) {
            break;
        }
        line -= 1i32;
    }
    let Some(first) = first else { return 1 };
    (first.0..cursor.0).filter(|line| !wraps(term, Line(*line))).count()
}

#[cfg(test)]
mod tests {
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::Config;
    use alacritty_terminal::term::test::TermSize;
    use alacritty_terminal::vte::ansi::Processor;

    use super::*;

    struct Shell {
        term: Term<VoidListener>,
        parser: Processor,
        commands: Commands,
        now: Instant,
    }

    impl Shell {
        fn new(columns: usize, rows: usize) -> Shell {
            let config = Config { scrolling_history: 100, ..Config::default() };
            Shell {
                term: Term::new(config, &TermSize::new(columns, rows), VoidListener),
                parser: Processor::new(),
                commands: Commands::default(),
                now: Instant::now(),
            }
        }

        fn print(&mut self, text: &str) {
            self.parser.advance(&mut self.term, text.as_bytes());
        }

        fn mark(&mut self, mark: Mark) {
            self.commands.mark(mark, &mut self.term, self.now);
        }

        fn prompt(&mut self) {
            self.mark(Mark::Prompt);
            self.print("$ ");
            self.mark(Mark::Input);
        }

        fn run(&mut self, command: &str, output: &str, code: i32) {
            self.print(&format!("{command}\r\n"));
            self.mark(Mark::Output);
            self.print(output);
            self.now += Duration::from_secs(2);
            self.mark(Mark::Done(Some(code)));
            self.prompt();
        }

        fn output(&self) -> Option<String> {
            self.commands.output(None, &self.term)
        }
    }

    #[test]
    fn marks_are_read_with_and_without_extras() {
        assert_eq!(Mark::parse("133;A"), Some(Mark::Prompt));
        assert_eq!(Mark::parse("133;A;click_events=1"), Some(Mark::Prompt));
        assert_eq!(Mark::parse("133;B"), Some(Mark::Input));
        assert_eq!(Mark::parse("133;C;cmdline=ls"), Some(Mark::Output));
        assert_eq!(Mark::parse("133;D"), Some(Mark::Done(None)));
        assert_eq!(Mark::parse("133;D;-1073741510"), Some(Mark::Done(Some(-1073741510))));
        assert_eq!(Mark::parse("133;Z"), None);
        assert_eq!(Mark::parse("9;9;C:\\"), None);
    }

    #[test]
    fn commands_are_found_with_how_they_went() {
        let mut s = Shell::new(20, 10);
        s.prompt();
        s.run("make", "one\r\ntwo\r\n", 0);
        s.run("false", "", 1);
        // Enter on an empty line runs nothing.
        s.print("\r\n");
        s.mark(Mark::Done(Some(1)));
        s.prompt();
        let shown: Vec<_> = s.commands.shown(&s.term).iter().map(|c| (c.row, c.outcome, c.took)).collect();
        let two = Some(Duration::from_secs(2));
        assert_eq!(
            shown,
            [
                (0, Some(Outcome::Done(Some(0))), two),
                (3, Some(Outcome::Done(Some(1))), two),
                (4, None, None),
                (5, None, None),
            ]
        );
        assert_eq!(s.output(), None, "false prints nothing");
        assert!(s.commands.step(true, &mut s.term));
        assert!(s.commands.step(true, &mut s.term));
        assert_eq!(s.output().as_deref(), Some("one\ntwo"));
        assert!(!s.commands.step(true, &mut s.term), "that was the first");
        assert!(s.commands.step(false, &mut s.term));
        assert!(s.commands.step(false, &mut s.term), "back to the prompt");
        assert!(!s.commands.step(false, &mut s.term));
    }

    #[test]
    fn output_is_found_after_scrolling_and_wrapping() {
        let mut s = Shell::new(20, 5);
        s.prompt();
        s.run("echo a long command", "a line longer than ten\r\nend\r\n", 0);
        s.run("seq", &(0..20).map(|n| format!("{n}\r\n")).collect::<String>(), 0);
        s.term.resize(TermSize::new(10, 5));
        s.commands.step(true, &mut s.term);
        assert!(s.output().unwrap().starts_with("0\n1\n") && s.output().unwrap().ends_with("\n19"));
        s.commands.step(true, &mut s.term);
        assert_eq!(s.output().as_deref(), Some("a line longer than ten\nend"));
        assert_eq!(s.commands.shown(&s.term)[0].row, 0, "scrolled to the top");
        assert!(s.commands.shown(&s.term)[0].chosen);
        assert!(s.term.grid().display_offset() > 0);
    }

    #[test]
    fn prompts_printed_again_after_a_resize_keep_their_numbers() {
        let mut s = Shell::new(20, 8);
        s.prompt();
        s.run("ls", "a\r\n", 0);
        s.run("ls", "b\r\n", 1);
        s.commands.before_resize(&s.term, s.now);
        s.term.resize(TermSize::new(30, 8));
        // As the Windows console does it.
        s.print("\x1b[H$ ls\x1b[K\r\na\x1b[K\r\n$ ls\x1b[K\r\nb\x1b[K\r\n$ \x1b[K");
        assert!(s.commands.shown(&s.term).is_empty());
        s.commands.after_output(&mut s.term, s.now);
        let shown: Vec<_> = s.commands.shown(&s.term).iter().map(|c| (c.number, c.row, c.outcome)).collect();
        assert_eq!(shown, [(1, 0, Some(Outcome::Done(Some(0)))), (2, 2, Some(Outcome::Done(Some(1)))), (3, 4, None)]);
        assert_eq!(s.output().as_deref(), Some("b"));
        // The command typed at the prompt that was printed again.
        s.run("pwd", "/p\r\n", 0);
        assert_eq!(s.output().as_deref(), Some("/p"));
        // Later the same text is only text.
        s.now += REPRINT;
        s.print("$ ls\r\n");
        s.commands.after_output(&mut s.term, s.now);
        assert_eq!(s.commands.shown(&s.term).len(), 4);
    }

    #[test]
    fn a_shell_that_only_marks_its_prompts_will_do() {
        let mut s = Shell::new(20, 10);
        for (command, output) in [("dir", "a.txt\r\nb.txt\r\n"), ("ver", "10.0\r\n")] {
            s.prompt();
            s.print(&format!("{command}\r\n{output}"));
        }
        s.prompt();
        assert_eq!(s.output().as_deref(), Some("10.0"));
        s.commands.step(true, &mut s.term);
        s.commands.step(true, &mut s.term);
        assert_eq!(s.output().as_deref(), Some("a.txt\nb.txt"));
    }

    #[test]
    fn a_running_command_has_its_output_so_far() {
        let mut s = Shell::new(20, 10);
        s.prompt();
        s.print("make\r\n");
        s.mark(Mark::Output);
        s.print("half");
        assert_eq!(s.output().as_deref(), Some("half"));
        assert_eq!(s.commands.shown(&s.term)[0].outcome, Some(Outcome::Running));
    }
}
