//! harness-input SOCKET SWAY_PID: one virtual keyboard, open until stdin closes.
//!
//! Each line on stdin is a command whose fields are separated by tabs. Each gets one line on stdout:
//! "ok", or "fail" and a reason. QUIET is how many milliseconds the screen must hold still to count as
//! settled, LIMIT how many to wait at most. A blinking text cursor doesn't count as a change.
//!
//! - `keys EXPECT QUIET LIMIT ARGS...` types ARGS (see keys.rs), then waits. EXPECT is `change` (fail
//!   unless every single key changes the screen), `same` (fail if it changes within QUIET) or `any`.
//! - `settle QUIET LIMIT` waits for the screen to hold still.
//! - `change QUIET LIMIT` waits until the screen differs from the end of the last command, then settles.

mod frame;
mod keys;
mod screen;

use std::io::{BufRead, Write};
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant};

use frame::Frame;
use screen::{Result, Screen};

const POLL: Duration = Duration::from_millis(16);
/// How still the screen must be before keys go out, so that a change can be put down to them.
const BEFORE_KEYS: Duration = Duration::from_millis(80);

struct Session {
    screen: Screen,
    /// How the screen looked when the last command ended.
    last: Frame,
}

fn main() -> Result<()> {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let [socket, server] = arguments.as_slice() else { return Err("usage: harness-input SOCKET SWAY_PID".into()) };
    let server = server.to_str().and_then(|s| s.parse().ok()).ok_or("SWAY_PID is not a number")?;
    let mut screen = Screen::connect(Path::new(socket), server)?;
    let last = screen.capture()?;
    let mut session = Session { screen, last };
    let mut stdout = std::io::stdout();
    writeln!(stdout, "ok")?;
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let fields: Vec<&str> = line.split('\t').collect();
        match session.run(&fields) {
            Ok(()) => writeln!(stdout, "ok")?,
            Err(e) => writeln!(stdout, "fail\t{}", e.to_string().replace('\n', " "))?,
        }
    }
    Ok(())
}

fn milliseconds(text: &str) -> Result<Duration> {
    Ok(Duration::from_millis(text.parse().map_err(|_| format!("{text:?} is not a number of milliseconds"))?))
}

impl Session {
    fn run(&mut self, fields: &[&str]) -> Result<()> {
        match fields {
            ["keys", expect, quiet, limit, arguments @ ..] => {
                self.keys(expect, milliseconds(quiet)?, milliseconds(limit)?, &keys::parse(arguments)?)
            }
            ["settle", quiet, limit] => self.settle(milliseconds(quiet)?, milliseconds(limit)?),
            ["change", quiet, limit] => {
                let before = self.last.clone();
                self.change(&before, milliseconds(limit)?)?;
                self.settle(milliseconds(quiet)?, milliseconds(limit)?)
            }
            _ => Err(format!("unknown command {:?}", fields.join(" ")).into()),
        }
    }

    fn keys(&mut self, expect: &str, quiet: Duration, limit: Duration, actions: &[keys::Action]) -> Result<()> {
        if !matches!(expect, "change" | "same" | "any") {
            return Err(format!("{expect:?} is not change, same or any").into());
        }
        if expect != "any" {
            self.settle(BEFORE_KEYS, limit).map_err(|e| format!("before the keys: {e}"))?;
        }
        if expect == "change" {
            let count = actions.iter().filter(|a| **a == keys::Action::Typed).count();
            for (i, key) in actions.split_inclusive(|a| *a == keys::Action::Typed).enumerate() {
                let before = self.last.clone();
                self.screen.play(key)?;
                // What is left after the last key only lets go of modifiers.
                if i < count {
                    self.change(&before, limit).map_err(|e| format!("key {} of {count}: {e}", i + 1))?;
                }
                if i + 1 < count {
                    self.settle(BEFORE_KEYS, limit).map_err(|e| format!("after key {} of {count}: {e}", i + 1))?;
                }
            }
            return self.settle(quiet, limit);
        }
        let before = self.screen.capture()?;
        self.screen.play(actions)?;
        if expect == "any" {
            return self.settle(quiet, limit);
        }
        let start = Instant::now();
        while start.elapsed() < quiet {
            sleep(POLL);
            self.last = self.screen.capture()?;
            if let Some(area) = self.last.changed_from(&before) {
                return Err(format!("the screen changed, which this step rules out: {}", describe(area)).into());
            }
        }
        Ok(())
    }

    fn change(&mut self, before: &Frame, limit: Duration) -> Result<()> {
        let start = Instant::now();
        loop {
            self.last = self.screen.capture()?;
            if self.last.changed_from(before).is_some() {
                return Ok(());
            }
            if start.elapsed() > limit {
                return Err(format!("the screen never changed within {} ms", limit.as_millis()).into());
            }
            sleep(POLL);
        }
    }

    fn settle(&mut self, quiet: Duration, limit: Duration) -> Result<()> {
        let start = Instant::now();
        let mut still = Instant::now();
        self.last = self.screen.capture()?;
        while still.elapsed() < quiet {
            sleep(POLL);
            let now = self.screen.capture()?;
            if let Some(area) = now.changed_from(&self.last) {
                if start.elapsed() > limit {
                    let (limit, area) = (limit.as_millis(), describe(area));
                    return Err(format!("the screen never settled within {limit} ms: still changing {area}").into());
                }
                still = Instant::now();
                self.last = now;
            }
        }
        Ok(())
    }
}

fn describe(area: frame::Area) -> String {
    format!("{}x{} pixels at {},{}", area.width, area.height, area.x, area.y)
}
