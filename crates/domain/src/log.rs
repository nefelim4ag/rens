//! The lines of a log tab. The oldest ones go when there are too many.

use std::collections::VecDeque;
use std::ops::Deref;
use std::sync::Arc;

use jiff::Timestamp;

/// Freelens keeps as many lines in a tab.
pub const MAX_LINES: usize = 100_000;
/// The most text of all lines in a tab. A long line can have 64 KiB, so the number of lines alone is no limit.
const MAX_BYTES: usize = 64 << 20;

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub time: Timestamp,
    /// Index in the list of sources.
    pub source: u16,
    /// A search in the background shares it.
    pub text: Arc<str>,
}

impl Line {
    /// The time as the log shows it, in the time zone of this computer.
    pub fn stamp(&self) -> String {
        self.time.to_zoned(crate::format::zone()).strftime("%Y-%m-%dT%H:%M:%S%.3f%:z").to_string()
    }
}

/// The newest lines in the order of their time.
///
/// Each line has a number that stays the same while lines before it go away.
/// Only a late line, which comes between others, moves the numbers of the lines after it.
#[derive(Default)]
pub struct Log {
    lines: VecDeque<Line>,
    bytes: usize,
    start: u64,
}

impl Deref for Log {
    type Target = VecDeque<Line>;

    fn deref(&self) -> &VecDeque<Line> {
        &self.lines
    }
}

impl Log {
    /// The number of the first line.
    pub fn start(&self) -> u64 {
        self.start
    }

    /// The number of the next line.
    pub fn end(&self) -> u64 {
        self.start + self.lines.len() as u64
    }

    /// Where the line with this number is.
    pub fn place(&self, number: u64) -> Option<usize> {
        usize::try_from(number.checked_sub(self.start)?).ok().filter(|ix| *ix < self.lines.len())
    }

    /// Puts new lines in their place by time and keeps the newest ones.
    /// Returns the place of the first line that is not where it was, and then how many lines went away at the top.
    pub fn merge(&mut self, mut new: Vec<Line>) -> (usize, usize) {
        new.sort_by_key(|l| l.time);
        let Some(first) = new.first() else { return (self.lines.len(), 0) };
        let at = self.lines.partition_point(|l| l.time <= first.time);
        self.bytes += new.iter().map(|l| l.text.len()).sum::<usize>();
        if at < self.lines.len() {
            // The late lines go behind the old ones with the same time.
            let mut tail: Vec<_> = self.lines.drain(at..).collect();
            tail.append(&mut new);
            tail.sort_by_key(|l| l.time);
            new = tail;
        }
        self.lines.extend(new);
        let mut gone = 0;
        while self.lines.len() > MAX_LINES || self.bytes > MAX_BYTES {
            let Some(line) = self.lines.pop_front() else { break };
            self.bytes -= line.text.len();
            gone += 1;
        }
        self.start += gone as u64;
        (at, gone)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(second: i64, text: &str) -> Line {
        Line { time: Timestamp::from_second(second).unwrap(), source: 0, text: text.into() }
    }

    #[test]
    fn lines_go_to_their_time() {
        let mut log = Log::default();
        assert_eq!(log.merge(vec![line(3, "c"), line(1, "a")]), (0, 0));
        assert_eq!(log.merge(vec![line(2, "b"), line(3, "d"), line(4, "e")]), (1, 0));
        assert_eq!(log.merge(vec![]), (5, 0));
        assert_eq!(log.iter().map(|l| &*l.text).collect::<String>(), "abcde");
        assert_eq!(log.merge((5..5 + MAX_LINES as i64).map(|i| line(i, "x")).collect()), (5, 5));
        assert_eq!((log.len(), log[0].time.as_second()), (MAX_LINES, 5));
        // A line keeps its number when lines before it go away.
        assert_eq!((log.start(), log.end(), log.place(4), log.place(7)), (5, 5 + MAX_LINES as u64, None, Some(2)));
        assert_eq!(log.place(log.end()), None);
    }

    #[test]
    fn long_lines_have_a_limit_of_their_own() {
        let mut log = Log::default();
        let long = "x".repeat(64 << 10);
        let fit = MAX_BYTES / long.len();
        log.merge((0..fit as i64).map(|i| line(i, &long)).collect());
        assert_eq!(log.merge(vec![line(fit as i64, "end")]), (fit, 1));
        assert_eq!((log.len(), &*log[fit - 1].text), (fit, "end"));
        // The bytes of the lines that went away do not count.
        assert_eq!(log.merge(vec![line(fit as i64, &long[3..])]), (fit, 0));
    }
}
