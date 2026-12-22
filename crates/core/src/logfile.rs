//! The log: a text file on this computer with what went wrong, for the user
//! to read or to attach to a report. Nothing is ever sent anywhere.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use log::{Level, LevelFilter, Log, Metadata, Record};

/// A log larger than this is put aside when Wercode starts.
const ROTATE_AT: u64 = 1024 * 1024;
/// No more than this is written in one run, whatever repeats itself.
const MOST: u64 = 8 * 1024 * 1024;

struct Logger {
    out: Mutex<Out>,
}

struct Out {
    file: File,
    written: u64,
    last: String,
}

impl Log for Logger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        // Of the libraries only what they complain about.
        metadata.level() <= if metadata.target().starts_with("wercode") { Level::Info } else { Level::Warn }
    }

    fn log(&self, record: &Record) {
        if self.enabled(record.metadata()) {
            let text = format!("{} {}: {}", record.level(), record.target(), record.args());
            eprintln!("{text}");
            self.out.lock().unwrap_or_else(PoisonError::into_inner).line(&text);
        }
    }

    fn flush(&self) {}
}

impl Out {
    fn line(&mut self, text: &str) {
        // The same complaint on every frame says no more than one does.
        if self.last == text || self.written > MOST {
            return;
        }
        self.last = text.to_string();
        let line = format!("{} {}\n", timestamp(SystemTime::now()), without_home(text));
        self.written += line.len() as u64;
        let _ = self.file.write_all(line.as_bytes());
    }
}

/// A log is likely to be shown to others; the name of the user, which the
/// home folder usually has in it, is nobody's business.
fn without_home(text: &str) -> String {
    let Some(home) = directories::BaseDirs::new().map(|dirs| dirs.home_dir().to_string_lossy().into_owned()) else {
        return text.to_string();
    };
    replace_home(text, &home)
}

fn replace_home(text: &str, home: &str) -> String {
    if home.len() < 2 {
        return text.to_string();
    }
    // Paths are also written with their backslashes doubled, or turned round.
    text.replace(home, "~").replace(&home.replace('\\', "\\\\"), "~").replace(&home.replace('\\', "/"), "~")
}

/// `2026-12-22 09:05:01Z`
fn timestamp(at: SystemTime) -> String {
    let seconds = at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // Days since 0000-03-01, in eras of 400 years (Howard Hinnant's civil_from_days).
    let days = days + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let date = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year + era * 400 + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{date:02} {:02}:{:02}:{:02}Z", rest / 3600, rest / 60 % 60, rest % 60)
}

pub fn log_path() -> Option<PathBuf> {
    crate::config::data_dir().map(|dir| dir.join("wercode.log"))
}

fn open(path: &Path) -> std::io::Result<File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if std::fs::metadata(path).is_ok_and(|m| m.len() > ROTATE_AT) {
        // Another Wercode may hold it open; then it grows for one more run.
        let _ = std::fs::rename(path, path.with_extension("old.log"));
    }
    OpenOptions::new().create(true).append(true).open(path)
}

/// Starts writing to the log. `version` goes to its first line.
pub fn start(path: &Path, version: &str) -> std::io::Result<()> {
    let out = Out { file: open(path)?, written: 0, last: String::new() };
    if log::set_boxed_logger(Box::new(Logger { out: Mutex::new(out) })).is_ok() {
        log::set_max_level(LevelFilter::Info);
    }
    log::info!(target: "wercode", "Wercode {version} on {} {}", std::env::consts::OS, std::env::consts::ARCH);
    Ok(())
}

/// Writes every panic to the log, with where it came from, and leaves
/// `mark` behind for the next start to find.
pub fn catch_panics(mark: Option<PathBuf>) {
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let trace = std::backtrace::Backtrace::force_capture();
        log::error!(target: "wercode", "{info}\nthread: {}\n{trace}", thread.name().unwrap_or("unnamed"));
        if let Some(mark) = &mark {
            let _ = std::fs::write(mark, "");
        }
        before(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn times_are_written_as_dates() {
        let at = |seconds| timestamp(UNIX_EPOCH + Duration::from_secs(seconds));
        assert_eq!(at(0), "1970-01-01 00:00:00Z");
        assert_eq!(at(951_782_399), "2000-02-28 23:59:59Z");
        assert_eq!(at(951_782_400), "2000-02-29 00:00:00Z");
        assert_eq!(at(1_798_675_200), "2026-12-31 00:00:00Z");
    }

    #[test]
    fn the_home_folder_is_left_out() {
        let home = r"C:\Users\me";
        assert_eq!(replace_home(r"could not read C:\Users\me\a.txt", home), r"could not read ~\a.txt");
        assert_eq!(replace_home(r#""C:\\Users\\me\\a.txt""#, home), r#""~\\a.txt""#);
        assert_eq!(replace_home("C:/Users/me/a.txt", home), "~/a.txt");
        assert_eq!(replace_home("/home/me/a.txt", "/home/me"), "~/a.txt");
        assert_eq!(replace_home("/a", "/"), "/a");
    }

    #[test]
    fn a_line_that_repeats_is_written_once_and_a_large_log_is_put_aside() {
        let dir = std::env::temp_dir().join(format!("wercode-log-{}", std::process::id()));
        let path = dir.join("wercode.log");
        let mut out = Out { file: open(&path).unwrap(), written: 0, last: String::new() };
        for text in ["one", "one", "two"] {
            out.line(text);
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 2);
        drop(out);
        std::fs::write(&path, vec![b'x'; ROTATE_AT as usize + 1]).unwrap();
        drop(open(&path).unwrap());
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
        assert!(dir.join("wercode.old.log").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
