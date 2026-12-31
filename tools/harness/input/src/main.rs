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
//!
//! These are for `tools/bench`. Their "ok" is followed by a tab and a number or a line of JSON; see timing.rs.
//!
//! - `area NAME X Y WIDTH HEIGHT` names a part of the screen.
//! - `keep NAME` remembers the screen as the last command left it.
//! - `differing NAME AREA` counts the pixels of an area that differ from a kept picture.
//! - `colored AREA RRGGBB TOLERANCE` counts the pixels of an area that have a color.
//! - `pace MICROSECONDS ARGS...` types ARGS at a fixed rate without looking at the screen.
//! - `time QUIET LIMIT PID PAUSE AWAIT ARGS...` sends one key and times every picture that follows. PID is a process
//!   to stop just before the key, for PAUSE milliseconds, or 0. AWAIT is `AREA:RRGGBB:TOLERANCE:COUNT`, a color the
//!   last picture must have, or `-`.
//! - `rows STRIP RRGGBB MICROSECONDS QUIET LIMIT PID PAUSE ARGS...` types ARGS at a fixed rate and times every move of
//!   a band of that color along a strip. PID and PAUSE are as in `time`.
//! - `hold CLOCK DATA MS QUIET LIMIT ARGS...` holds the key that ARGS types down for MS, answers `ok released`, and
//!   follows the barcode of a preview, whose columns are at CLOCK and DATA within the area `preview-strip`. It has a
//!   second answer.
//! - `code CLOCK DATA` reads that barcode.
//! - `changes AREA MS` counts the pictures that change an area within so many milliseconds.
//! - `opening AREA MOST READY ACTED LIMIT ARGS...` answers `ok armed`, then times a window that opens, sends it a key
//!   once it looks like the kept picture READY, and times when it looks like ACTED. It has a second answer.
//!
//! `harness-input --control` is a program to measure instead of scout; see control.rs.

mod control;
mod frame;
mod keys;
mod screen;
mod timing;

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant};

use frame::{Area, Frame};
use screen::{Result, Screen};

const POLL: Duration = Duration::from_millis(16);
/// How still the screen must be before keys go out, so that a change can be put down to them.
const BEFORE_KEYS: Duration = Duration::from_millis(80);

struct Session {
    screen: Screen,
    /// How the screen looked when the last command ended.
    last: Frame,
    /// Named parts of the screen, and pictures to compare with.
    areas: Vec<(String, Area)>,
    kept: HashMap<String, Frame>,
    /// Where a barcode's two columns are in a picture of its strip.
    columns: [usize; 2],
}

fn main() -> Result<()> {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    if arguments == ["--control"] {
        return control::run();
    }
    let [socket, server] = arguments.as_slice() else { return Err("usage: harness-input SOCKET SWAY_PID".into()) };
    let server = server.to_str().and_then(|s| s.parse().ok()).ok_or("SWAY_PID is not a number")?;
    let mut screen = Screen::connect(Path::new(socket), server)?;
    let last = screen.capture()?;
    let mut session = Session { screen, last, areas: Vec::new(), kept: HashMap::new(), columns: [0; 2] };
    let mut stdout = std::io::stdout();
    writeln!(stdout, "ok")?;
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let fields: Vec<&str> = line.split('\t').collect();
        match session.run(&fields) {
            Ok(answer) if answer.is_empty() => writeln!(stdout, "ok")?,
            Ok(answer) => writeln!(stdout, "ok\t{answer}")?,
            Err(e) => writeln!(stdout, "fail\t{}", e.to_string().replace('\n', " "))?,
        }
    }
    Ok(())
}

fn milliseconds(text: &str) -> Result<Duration> {
    Ok(Duration::from_millis(text.parse().map_err(|_| format!("{text:?} is not a number of milliseconds"))?))
}

impl Session {
    fn run(&mut self, fields: &[&str]) -> Result<String> {
        match fields {
            ["area", name, numbers @ ..] => return self.set_area(name, numbers),
            ["keep", name] => return self.keep(name),
            ["differing", name, area] => return self.differing(name, area),
            ["colored", area, color, tolerance] => return self.colored(area, color, tolerance),
            ["pace", interval, arguments @ ..] => {
                return self.pace(Duration::from_micros(interval.parse()?), &keys::parse(arguments)?);
            }
            ["time", quiet, limit, pid, pause, awaited, arguments @ ..] => {
                let held = timing::held(pid, milliseconds(pause)?)?;
                let awaited = self.awaited(awaited)?;
                return self.time(milliseconds(quiet)?, milliseconds(limit)?, held, awaited.as_ref(), &keys::parse(arguments)?);
            }
            ["rows", strip, color, interval, quiet, limit, pid, pause, arguments @ ..] => {
                let held = timing::held(pid, milliseconds(pause)?)?;
                let interval = Duration::from_micros(interval.parse()?);
                let waits = [milliseconds(quiet)?, milliseconds(limit)?];
                return self.rows(strip, color, interval, waits, held, &keys::parse(arguments)?);
            }
            ["hold", clock, data, hold, quiet, limit, arguments @ ..] => {
                let waits = [milliseconds(quiet)?, milliseconds(limit)?];
                let key = keys::parse(arguments)?.into_iter().next().ok_or("no key to hold")?;
                return self.hold(key, milliseconds(hold)?, waits, [clock.parse()?, data.parse()?]);
            }
            ["code", clock, data] => return self.code([clock.parse()?, data.parse()?]),
            ["changes", area, time] => return self.changes(area, milliseconds(time)?),
            ["opening", area, most, ready, acted, limit, arguments @ ..] => {
                return self.opening(area, most.parse()?, [ready, acted], milliseconds(limit)?, &keys::parse(arguments)?);
            }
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
        }?;
        Ok(String::new())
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
