//! Tells when a terminal that was busy printing goes quiet: a command or an
//! agent finished, or an agent stopped to wait for an answer. Claude Code
//! sends a terminal it does not know no signal of its own, but while it works
//! its spinner keeps printing, so the silence after it says as much.

use std::time::{Duration, Instant};

/// Silence this long ends a stretch of output.
pub const QUIET: Duration = Duration::from_secs(3);
/// Output must have gone on this long to count as work: a prompt drawn again
/// or the answer of a short command does not.
pub const WORKING: Duration = Duration::from_secs(4);

#[derive(Debug, Default)]
pub struct Activity {
    /// When the current stretch of output began, while it lasts.
    since: Option<Instant>,
    /// The last output.
    last: Option<Instant>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Quiet {
    /// Not quiet yet: look again after this long.
    Wait(Duration),
    /// The output stopped after going on long enough to be work.
    Finished,
    /// It stopped after too little to count, or there was none.
    Nothing,
}

impl Activity {
    /// The program printed something at `now`.
    pub fn output(&mut self, now: Instant) {
        let resumed = self.last.is_none_or(|last| now.saturating_duration_since(last) >= QUIET);
        if resumed || self.since.is_none() {
            self.since = Some(now);
        }
        self.last = Some(now);
    }

    /// Whether the output has stopped. Once it has said so, that stretch is over.
    pub fn check(&mut self, now: Instant) -> Quiet {
        let (Some(since), Some(last)) = (self.since, self.last) else { return Quiet::Nothing };
        let silent = now.saturating_duration_since(last);
        if silent < QUIET {
            return Quiet::Wait(QUIET - silent);
        }
        self.since = None;
        if last.saturating_duration_since(since) >= WORKING { Quiet::Finished } else { Quiet::Nothing }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    #[test]
    fn long_output_then_silence_is_finished_work() {
        let start = Instant::now();
        let mut a = Activity::default();
        // A spinner every 100 ms for five seconds.
        for ms in (0..=5000).step_by(100) {
            a.output(at(start, ms));
        }
        assert_eq!(a.check(at(start, 6000)), Quiet::Wait(Duration::from_millis(2000)));
        assert_eq!(a.check(at(start, 8000)), Quiet::Finished);
        assert_eq!(a.check(at(start, 9000)), Quiet::Nothing, "said once");
    }

    #[test]
    fn a_short_answer_is_not_work() {
        let start = Instant::now();
        let mut a = Activity::default();
        a.output(at(start, 0));
        a.output(at(start, 500));
        assert_eq!(a.check(at(start, 3500)), Quiet::Nothing);
        assert_eq!(Activity::default().check(start), Quiet::Nothing);
    }

    #[test]
    fn pauses_shorter_than_the_silence_keep_one_stretch() {
        let start = Instant::now();
        let mut a = Activity::default();
        // A line every two seconds: one stretch, not many short ones.
        for ms in [0, 2000, 4000] {
            a.output(at(start, ms));
            assert!(matches!(a.check(at(start, ms + 100)), Quiet::Wait(_)));
        }
        assert_eq!(a.check(at(start, 7000)), Quiet::Finished);
        // Output after the silence starts a new stretch.
        a.output(at(start, 20_000));
        assert_eq!(a.check(at(start, 23_000)), Quiet::Nothing);
    }
}
