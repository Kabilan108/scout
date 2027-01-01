//! Timestamps and the signal line, formatted without allocating so the crash handler can use them.

use std::fmt::{self, Write};
use std::time::{SystemTime, UNIX_EPOCH};

/// Text in a fixed buffer. What doesn't fit is dropped.
pub struct Line<'a> {
    buffer: &'a mut [u8],
    length: usize,
}

impl<'a> Line<'a> {
    pub fn new(buffer: &'a mut [u8]) -> Self {
        Line { buffer, length: 0 }
    }
    pub fn bytes(&self) -> &[u8] {
        &self.buffer[..self.length]
    }
    pub fn push(&mut self, bytes: &[u8]) {
        let n = bytes.len().min(self.buffer.len() - self.length);
        self.buffer[self.length..self.length + n].copy_from_slice(&bytes[..n]);
        self.length += n;
    }
    /// Drops the end so that `room` more bytes fit.
    pub fn leave_room(&mut self, room: usize) {
        self.length = self.length.min(self.buffer.len().saturating_sub(room));
    }
}

impl Write for Line<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.push(text.as_bytes());
        Ok(())
    }
}

/// "2026-10-28 19:20:01.234"
pub struct Stamp {
    pub epoch_ms: i64,
    pub utc_offset_seconds: i64,
}

impl fmt::Display for Stamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Civil date from days since the epoch (Howard Hinnant's algorithm); localtime() isn't signal-safe.
        let local = self.epoch_ms.div_euclid(1000) + self.utc_offset_seconds;
        let (days, seconds) = (local.div_euclid(86400), local.rem_euclid(86400));
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = yoe + era * 400 + i64::from(month <= 2);
        let (hour, minute, second) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
        write!(f, "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}.{:03}", self.epoch_ms.rem_euclid(1000))
    }
}

pub fn now(utc_offset: impl Fn(i64) -> i64) -> Stamp {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let epoch_ms = i64::try_from(since.as_millis()).unwrap_or(i64::MAX);
    Stamp { epoch_ms, utc_offset_seconds: utc_offset(epoch_ms / 1000) }
}

pub fn signal_line(line: &mut Line, signal: i32, name: &str, crash: bool, pid: u32, stamp: &Stamp) {
    let (what, end) = if crash { ("F crash: signal", ", backtrace follows") } else { ("W terminated by signal", "") };
    let _ = writeln!(line, "{stamp} [{pid}] {what} {signal} ({name}){end}");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(size: usize, signal: i32, name: &str, crash: bool, pid: u32, epoch_ms: i64, utc_offset_seconds: i64) -> String {
        let mut buffer = vec![0; size];
        let mut line = Line::new(&mut buffer);
        signal_line(&mut line, signal, name, crash, pid, &Stamp { epoch_ms, utc_offset_seconds });
        String::from_utf8(line.bytes().to_vec()).unwrap()
    }

    #[test]
    fn signal_lines_match_qt() {
        // 2026-10-28 23:20:01.234 UTC, shown at UTC-4.
        assert_eq!(
            line(160, 11, "SIGSEGV", true, 4242, 1_793_229_601_234, -4 * 3600),
            "2026-10-28 19:20:01.234 [4242] F crash: signal 11 (SIGSEGV), backtrace follows\n"
        );
        assert_eq!(line(160, 15, "SIGTERM", false, 1, 0, 0), "1970-01-01 00:00:00.000 [1] W terminated by signal 15 (SIGTERM)\n");
        assert_eq!(line(11, 15, "SIGTERM", false, 1, 0, 0), "1970-01-01 ");
    }

    #[test]
    fn stamps_cover_leap_days_and_the_past() {
        let show = |epoch_ms| Stamp { epoch_ms, utc_offset_seconds: 0 }.to_string();
        assert_eq!(show(1_709_164_800_000), "2024-02-29 00:00:00.000");
        assert_eq!(show(951_868_799_999), "2000-02-29 23:59:59.999");
        assert_eq!(show(-1), "1969-12-31 23:59:59.999");
    }
}
