//! The status bar's message, and what stands to its left and right.

use rune::{Tx, WakeKey};
use scout_core::entry::{human_size, permission_string};
use scout_core::listing::SortKey;
use scout_core::logging;
use scout_core::theme::Rgb;

use crate::window::Scout;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Success,
    Warning,
    Error,
}

pub struct Message {
    pub text: String,
    pub level: Level,
    until: f64,
}

const EXPIRY: WakeKey = WakeKey::new(1);

pub fn count(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

impl Scout {
    /// Shows the message until there is another.
    pub fn keep_message(&mut self) {
        if let Some(message) = &mut self.message {
            message.until = f64::INFINITY;
        }
    }

    /// Errors and warnings also go to scout.log.
    pub fn say(&mut self, level: Level, text: impl Into<String>, tx: &mut Tx) {
        let text = text.into();
        match level {
            Level::Error => logging::error(&text),
            Level::Warning => logging::warning(&text),
            Level::Info | Level::Success => {}
        }
        let until = tx.clock() + if level == Level::Error { 7.0 } else { 3.5 };
        tx.wake_at_key(EXPIRY, until);
        self.message = Some(Message { text, level, until });
    }
    pub fn info(&mut self, text: impl Into<String>, tx: &mut Tx) {
        self.say(Level::Info, text, tx);
    }
    pub fn error(&mut self, text: impl Into<String>, tx: &mut Tx) {
        self.say(Level::Error, text, tx);
    }

    /// True when the message's time is up.
    pub fn expire_message(&mut self, now: f64) -> bool {
        let over = self.message.as_ref().is_some_and(|m| now >= m.until);
        if over {
            self.message = None;
        }
        over
    }

    pub fn status_left(&self) -> Vec<String> {
        let Some(entry) = self.current.at_cursor() else { return Vec::new() };
        let mut left = vec![permission_string(entry.mode)];
        if !entry.is_dir {
            left.push(human_size(entry.size));
        }
        left.push(format_time(entry.mtime));
        if let Some(target) = &entry.link_target {
            left.push(format!("→ {}", target.display()));
        }
        left
    }

    pub fn status_right(&self) -> Vec<(String, Rgb)> {
        let p = self.look.palette();
        let mut right = Vec::new();
        if !self.marks.is_empty() {
            right.push((format!("{} marked", self.marks.len()), p.yellow));
        }
        let taken = &self.files.register;
        if !taken.paths.is_empty() {
            right.push((format!("{} {}", taken.paths.len(), if taken.cut { "cut" } else { "copied" }), p.subtext));
        }
        let options = self.options;
        if options.sort != SortKey::Name || options.reverse {
            let name = match options.sort {
                SortKey::Name => "name",
                SortKey::Size => "size",
                SortKey::Modified => "modified",
                SortKey::Extension => "extension",
            };
            right.push((format!("sort: {name}{}", if options.reverse { " ↑" } else { "" }), p.subtext));
        }
        if options.show_hidden {
            right.push(("hidden".into(), p.subtext));
        }
        if !self.current.filter().is_empty() {
            right.push((format!("filter: {}", self.current.filter()), p.subtext));
        }
        if let Some(tasks) = self.files.status() {
            right.push((tasks, p.subtext));
        }
        if let Some(actions) = self.programs.status() {
            right.push((actions, p.yellow));
        }
        if self.keys.is_pending() {
            right.push((self.keys.pending_display(), p.yellow));
        }
        let rows = self.current.len();
        right.push((format!("{}/{rows}", if rows == 0 { 0 } else { self.current.cursor + 1 }), p.subtext));
        right
    }
}

/// "2026-12-24 18:30", in local time.
pub fn format_time(seconds: i64) -> String {
    jiff::Timestamp::from_second(seconds)
        .map(|t| t.to_zoned(jiff::tz::TimeZone::system()).strftime("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}
