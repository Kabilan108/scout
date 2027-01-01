//! What `scout --diagnostics` prints.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::fs::File;
use std::io::Read;
use std::os::fd::AsFd;
use std::path::Path;

use jiff::{Timestamp, tz::TimeZone};
use serde_json::Value;

use super::store::{self, DAY, MOST_IN_A_FILE};
use super::{GROUPS, Mode, Operation, Outcome, Renderer, Wait, WindowKind};

pub const DAYS: i64 = 7;
pub const MOST_DAYS: i64 = store::KEEP / DAY;
/// Stalls in this time after the start count as part of it.
const STARTING_MS: u64 = 5000;
/// A sample of less time says little about the load.
const WHOLE_SAMPLE_MS: u64 = 30_000;

#[derive(Default)]
struct Session {
    mode: String,
    version: String,
    boot: Option<String>,
    first: i64,
    last: i64,
    /// Its process still runs.
    is_open: bool,
    /// It was seen in the time asked for.
    counts: bool,
    end: Option<Value>,
    signal: Option<i64>,
    /// A stall that began and didn't end.
    stalling: bool,
}

#[derive(Default)]
struct Waits {
    groups: [u64; GROUPS.len() + 1],
    longest: u64,
    failed: u64,
    left: u64,
}

#[derive(Default)]
struct Total {
    sessions: BTreeMap<(i64, u32), Session>,
    files: usize,
    bytes: u64,
    unreadable: u64,
    awake_ms: u64,
    asleep_ms: u64,
    busy_ms: u64,
    cpu_ms: u64,
    cpu_unknown: u64,
    idle_load: Vec<f64>,
    busy_load: Vec<f64>,
    memory: Vec<u64>,
    memory_unknown: u64,
    swap: Vec<u64>,
    opened: BTreeMap<String, u64>,
    /// Milliseconds of window time.
    renderers: BTreeMap<String, u64>,
    changes: BTreeMap<(String, String, String), u64>,
    problems: BTreeMap<(String, String), u64>,
    stalls: u64,
    stalled_ms: u64,
    longest_stall: u64,
    starting_stalls: u64,
    phases: BTreeMap<String, u64>,
    waits: BTreeMap<String, Waits>,
    operations: BTreeMap<String, BTreeMap<String, u64>>,
    panics: u64,
    more: u64,
    lost: u64,
}

/// The word if it is one of these. A file someone edited puts nothing else on the screen.
fn known(value: &Value, words: impl IntoIterator<Item = &'static str>) -> Option<String> {
    let value = value.as_str()?;
    words.into_iter().find(|word| *word == value).map(str::to_owned)
}

/// A name that Rune gave.
fn code(value: &Value) -> String {
    let text = value.as_str().unwrap_or_default();
    let is_plain =
        !text.is_empty() && text.len() <= 60 && text.bytes().all(|b| b.is_ascii_lowercase() || b"_-0123456789".contains(&b));
    if is_plain { text.into() } else { "unknown".into() }
}

impl Total {
    fn add(&mut self, id: (i64, u32), record: &Value, since: i64) {
        let Some(kind) = record["e"].as_str() else {
            self.unreadable += 1;
            return;
        };
        let Some(time) = record["t"].as_i64() else {
            self.unreadable += 1;
            return;
        };
        let number = |value: &Value| value.as_u64().unwrap_or(0);
        let session = self.sessions.entry(id).or_default();
        if kind == "session" {
            session.mode = known(&record["mode"], Mode::ALL.iter().map(|m| m.word())).unwrap_or_default();
            session.version =
                record["version"].as_str().unwrap_or("unknown").chars().filter(|c| !c.is_control()).take(60).collect();
            session.boot = record["boot"].as_str().map(str::to_owned);
            session.first = time;
            return;
        }
        session.last = session.last.max(time);
        match kind {
            "end" => session.end = Some(record.clone()),
            "signal" => session.signal = record["n"].as_i64(),
            "stalling" => session.stalling = true,
            "stall" => session.stalling = false,
            _ => {}
        }
        if time < since {
            return;
        }
        session.counts = true;
        match kind {
            "minute" => self.minute(record),
            "stall" => {
                self.starting_stalls += u64::from(record["up_ms"].as_u64().is_some_and(|up| up < STARTING_MS));
                *self.phases.entry(code(&record["phase"])).or_default() += 1;
            }
            "renderer" => {
                let renderer = |value| known(value, Renderer::ALL.iter().map(|r| r.word())).unwrap_or_default();
                let window = known(&record["window"], WindowKind::ALL.iter().map(|k| k.word())).unwrap_or_default();
                *self.changes.entry((window, renderer(&record["from"]), renderer(&record["to"]))).or_default() += 1;
            }
            "drawing" => *self.problems.entry((code(&record["severity"]), code(&record["code"]))).or_default() += 1,
            "panic" => self.panics += 1,
            "lost" => self.lost += number(&record["n"]),
            _ => {}
        }
    }

    fn minute(&mut self, record: &Value) {
        let number = |value: &Value| value.as_u64().unwrap_or(0);
        let awake = number(&record["awake_ms"]);
        let is_busy = number(&record["frames"]) > 0;
        self.awake_ms += awake;
        self.asleep_ms += number(&record["asleep_ms"]);
        self.busy_ms += if is_busy { awake } else { 0 };
        match record["cpu_ms"].as_u64() {
            Some(cpu) => {
                self.cpu_ms += cpu;
                if awake >= WHOLE_SAMPLE_MS {
                    let load = 100.0 * cpu as f64 / awake as f64;
                    if is_busy { &mut self.busy_load } else { &mut self.idle_load }.push(load);
                }
            }
            None => self.cpu_unknown += 1,
        }
        match record["rss_kib"].as_u64() {
            Some(memory) => self.memory.push(memory),
            None => self.memory_unknown += 1,
        }
        self.swap.extend(record["swap_kib"].as_u64());
        let entries = |value: &Value| value.as_object().cloned().unwrap_or_default();
        for (renderer, ms) in entries(&record["drawn_ms"]) {
            if let Some(renderer) = known(&renderer.into(), Renderer::ALL.iter().map(|r| r.word())) {
                *self.renderers.entry(renderer).or_default() += number(&ms);
            }
        }
        for (kind, n) in entries(&record["opened"]) {
            if let Some(kind) = known(&kind.into(), WindowKind::ALL.iter().map(|k| k.word())) {
                *self.opened.entry(kind).or_default() += number(&n);
            }
        }
        for (what, outcomes) in entries(&record["ops"]) {
            let Some(what) = known(&what.into(), Operation::ALL.iter().map(|o| o.word())) else { continue };
            for (outcome, n) in entries(&outcomes) {
                let Some(outcome) = known(&outcome.into(), Outcome::ALL.iter().map(|o| o.word())) else { continue };
                *self.operations.entry(what.clone()).or_default().entry(outcome).or_default() += number(&n);
            }
        }
        for (what, new) in entries(&record["waits"]) {
            let Some(what) = known(&what.into(), Wait::ALL.iter().map(|w| w.word())) else { continue };
            let waits = self.waits.entry(what).or_default();
            for (group, n) in waits.groups.iter_mut().zip(new["groups"].as_array().into_iter().flatten()) {
                *group += number(n);
            }
            waits.longest = waits.longest.max(number(&new["max"]));
            waits.failed += number(&new["failed"]);
            waits.left += number(&new["left"]);
        }
        let stalls = &record["stalls"];
        self.stalls += number(&stalls["n"]);
        self.stalled_ms += number(&stalls["ms"]);
        self.longest_stall = self.longest_stall.max(number(&stalls["max"]));
        self.more += number(&record["more"]);
    }
}

fn read(folder: &Path, since: i64) -> std::io::Result<Total> {
    let mut total = Total::default();
    let folder = store::open_folder(folder)?;
    for (name, size) in store::files(folder.as_fd())? {
        // Removed meanwhile, as too old.
        let Ok((file, is_written)) = store::open(folder.as_fd(), name) else { continue };
        total.files += 1;
        total.bytes += size;
        let mut bytes = Vec::new();
        // A little more than a file gets, as its last line may go past the end.
        File::from(file).take(MOST_IN_A_FILE * 2).read_to_end(&mut bytes)?;
        for line in bytes.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
            match serde_json::from_slice::<Value>(line) {
                Ok(record) => total.add(name.session, &record, since),
                // What is written right now may be there only in part.
                Err(_) => total.unreadable += 1,
            }
        }
        total.sessions.entry(name.session).or_default().is_open |= is_written;
    }
    Ok(total)
}

fn time(epoch: i64, zone: &TimeZone) -> String {
    let Ok(time) = Timestamp::from_second(epoch) else { return "?".into() };
    time.to_zoned(zone.clone()).strftime("%Y-%m-%d %H:%M").to_string()
}

fn span(ms: u64) -> String {
    match (ms / 3_600_000, ms / 60_000 % 60, ms / 1000) {
        (0, 0, seconds) => format!("{seconds} s"),
        (0, minutes, _) => format!("{minutes} min"),
        (hours, minutes, _) => format!("{hours} h {minutes} min"),
    }
}

/// The value that `share` of them don't exceed.
fn quantile<T: PartialOrd + Copy>(values: &[T], share: f64) -> Option<T> {
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let last = sorted.len().checked_sub(1)?;
    sorted.get((share * sorted.len() as f64).ceil() as usize - 1).or(sorted.get(last)).copied()
}

fn load(name: &str, values: &[f64]) -> String {
    match (quantile(values, 0.5), quantile(values, 0.95), quantile(values, 1.0)) {
        (Some(half), Some(most), Some(all)) => {
            format!(
                "  {name}: {half:.2}% of a core (median of {} samples), 95% up to {most:.2}%, at most {all:.2}%\n",
                values.len()
            )
        }
        _ => format!("  {name}: no whole minute recorded\n"),
    }
}

fn sizes(name: &str, values: &[u64]) -> String {
    let mib = |kib: u64| kib as f64 / 1024.0;
    match (quantile(values, 0.5), quantile(values, 1.0)) {
        (Some(half), Some(most)) => format!("  {name}: {:.0} MiB (median), at most {:.0} MiB\n", mib(half), mib(most)),
        _ => format!("  {name}: unknown\n"),
    }
}

/// "95% within 100 ms", as far as the groups tell.
fn within(waits: &Waits, share: f64) -> String {
    let all: u64 = waits.groups.iter().sum();
    let wanted = (share * all as f64).ceil() as u64;
    let mut sum = 0;
    for (most, n) in GROUPS.iter().zip(&waits.groups) {
        sum += n;
        if sum >= wanted {
            return format!("{:.0}% within {} ms", share * 100.0, waits.longest.min(*most));
        }
    }
    format!("{:.0}% within {} ms", share * 100.0, waits.longest)
}

/// How a session ended, as far as its records tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Ending {
    Normal,
    Failed,
    Runs,
    AskedTo,
    Crashed,
    Early,
    /// Without a word, while the computer went on.
    Vanished,
    /// Without a word, and the computer may have stopped too.
    Lost,
}

fn ending(session: &Session, boots_after: &BTreeMap<String, i64>, this_boot: Option<&str>) -> Ending {
    const ASKED: [i64; 3] = [libc::SIGTERM as i64, libc::SIGHUP as i64, libc::SIGINT as i64];
    match (&session.end, session.signal) {
        (_, Some(signal)) if ASKED.contains(&signal) => Ending::AskedTo,
        (_, Some(_)) => Ending::Crashed,
        (Some(end), _) if end["early"] == true => Ending::Early,
        (Some(end), _) if end["status"] == 0 => Ending::Normal,
        (Some(_), _) => Ending::Failed,
        (None, None) if session.is_open => Ending::Runs,
        (None, None) => {
            let boot = session.boot.as_deref();
            // Another session of the same start of the computer was there later.
            let went_on = boot.and_then(|boot| boots_after.get(boot)).is_some_and(|last| *last > session.last);
            if boot.is_some() && (boot == this_boot || went_on) { Ending::Vanished } else { Ending::Lost }
        }
    }
}

fn signal_name(signal: i64) -> String {
    let names = [
        (libc::SIGSEGV, "SIGSEGV"),
        (libc::SIGABRT, "SIGABRT"),
        (libc::SIGBUS, "SIGBUS"),
        (libc::SIGFPE, "SIGFPE"),
        (libc::SIGILL, "SIGILL"),
    ];
    names.iter().find(|(n, _)| i64::from(*n) == signal).map_or_else(|| format!("signal {signal}"), |(_, name)| (*name).into())
}

/// The last `days` days. `shown` is the folder as the user knows it.
pub fn summary(folder: &Path, shown: &str, days: i64, now: i64, zone: &TimeZone) -> String {
    let since = now - days * DAY;
    let mut out = format!("scout diagnostics, {} to {}\n", time(since, zone), time(now, zone));
    let total = match read(folder, since) {
        Ok(total) => total,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let _ = writeln!(out, "nothing recorded in {shown}\nTurn it on with this line in scout.conf: set diagnostics true");
            return out;
        }
        Err(e) => {
            let _ = writeln!(out, "can't read {shown}: {}", crate::os_message(&e));
            return out;
        }
    };
    total.print(&mut out, shown, zone);
    out
}

impl Total {
    fn print(&self, out: &mut String, shown: &str, zone: &TimeZone) {
        let _ = writeln!(out, "from {} files in {shown}, {} KiB", self.files, self.bytes.div_ceil(1024));
        let sessions: Vec<&Session> = self.sessions.values().filter(|s| s.counts).collect();
        if sessions.is_empty() {
            out.push_str("nothing recorded in this time\n");
            return;
        }
        self.print_sessions(out, &sessions, zone);
        self.print_load(out);
        self.print_drawing(out);
        self.print_waits(out);
        self.print_operations(out);
        self.print_gaps(out);
    }

    fn print_sessions(&self, out: &mut String, sessions: &[&Session], zone: &TimeZone) {
        let mut builds: BTreeMap<&str, usize> = BTreeMap::new();
        for session in sessions {
            *builds.entry(&session.version).or_default() += 1;
        }
        out.push_str("\nSessions\n");
        for (build, n) in builds {
            let _ = writeln!(out, "  scout {build}: {n}");
        }
        let of = |mode: Mode| sessions.iter().filter(|s| s.mode == mode.word()).count();
        let opened = |kind: WindowKind| self.opened.get(kind.word()).copied().unwrap_or(0);
        let _ = writeln!(
            out,
            "  {} of windows, {} of the service; {} file windows and {} dialogs opened",
            of(Mode::Window),
            of(Mode::Service),
            opened(WindowKind::Files),
            opened(WindowKind::Dialog)
        );
        let _ = writeln!(
            out,
            "  ran for {} in all, {} of that in minutes with something drawn; {} more asleep",
            span(self.awake_ms),
            span(self.busy_ms),
            span(self.asleep_ms)
        );

        let mut boots_after: BTreeMap<String, i64> = BTreeMap::new();
        for session in self.sessions.values() {
            if let Some(boot) = &session.boot {
                let last = boots_after.entry(boot.clone()).or_insert(i64::MIN);
                *last = (*last).max(session.last);
            }
        }
        let boot = store::boot();
        let mut endings: BTreeMap<Ending, Vec<&Session>> = BTreeMap::new();
        for session in sessions {
            endings.entry(ending(session, &boots_after, boot.as_deref())).or_default().push(session);
        }
        out.push_str("\nHow they ended\n");
        for (ending, sessions) in &endings {
            let words = match ending {
                Ending::Normal => "normally",
                Ending::Failed => "with an error status",
                Ending::Runs => "still running",
                Ending::AskedTo => "asked to end by the system or the user (SIGTERM, SIGHUP, SIGINT)",
                Ending::Crashed => "crashed; scout.log has the backtrace",
                Ending::Early => "called exit() before scout was done; scout.log may say why",
                Ending::Vanished => "broke off while the computer went on: killed, out of memory, or the display went away",
                Ending::Lost => "broke off, perhaps with the computer: power loss, a restart, or any of the above",
            };
            let _ = writeln!(out, "  {}: {words}", sessions.len());
            if matches!(ending, Ending::Normal | Ending::Runs | Ending::AskedTo) {
                continue;
            }
            for session in sessions.iter().rev().take(10) {
                let signal = session.signal.map(|s| format!(", {}", signal_name(s))).unwrap_or_default();
                let stalling = if session.stalling { ", while the window was stalled" } else { "" };
                let _ = writeln!(out, "     {} ({}{signal}{stalling})", time(session.last, zone), session.mode);
            }
        }
        if self.panics > 0 {
            let _ = writeln!(out, "  {} internal errors (panics) recorded; see scout.log", self.panics);
        }
    }

    fn print_load(&self, out: &mut String) {
        out.push_str("\nProcessor and memory, for each process\n");
        out.push_str(&load("minutes with something drawn", &self.busy_load));
        out.push_str(&load("minutes without", &self.idle_load));
        if self.cpu_unknown == 0 {
            let _ = writeln!(out, "  processor time in all: {}", span(self.cpu_ms));
        } else {
            let _ =
                writeln!(out, "  processor time in all: at least {} ({} samples unknown)", span(self.cpu_ms), self.cpu_unknown);
        }
        out.push_str(&sizes("memory in use", &self.memory));
        out.push_str(&sizes("swapped out", &self.swap));
        if self.memory_unknown > 0 {
            let _ = writeln!(out, "  memory unknown in {} samples", self.memory_unknown);
        }
    }

    fn print_drawing(&self, out: &mut String) {
        out.push_str("\nDrawing\n");
        let all: u64 = self.renderers.values().sum();
        for (renderer, ms) in &self.renderers {
            let words = match renderer.as_str() {
                "gpu" => "by the graphics card",
                "software-gpu" => "by a graphics driver without a card",
                "processor" => "by the processor",
                _ => "not known, as nothing was drawn yet",
            };
            let _ = writeln!(out, "  {words}: {:.1}% of the time windows were open", 100.0 * *ms as f64 / all.max(1) as f64);
        }
        for ((window, from, to), n) in self.changes.iter().filter(|((_, from, _), _)| from != Renderer::Unknown.word()) {
            let falls_back = to != Renderer::Gpu.word();
            let _ = writeln!(out, "  {n} times from {from} to {to} ({window}){}", if falls_back { ", a fallback" } else { "" });
        }
        if self.problems.is_empty() {
            out.push_str("  no problem reported by Rune\n");
        }
        for ((severity, code), n) in &self.problems {
            let _ = writeln!(out, "  {severity}: {code}, at least {n} times");
        }

        out.push_str("\nStalls: the window didn't react for over 100 ms\n");
        if self.stalls == 0 {
            out.push_str("  none\n");
            return;
        }
        let _ = writeln!(
            out,
            "  {} ({} in the first 5 s of a session), {} in all, the longest {} ms",
            self.stalls,
            self.starting_stalls,
            span(self.stalled_ms),
            self.longest_stall
        );
        let phases: Vec<String> = self.phases.iter().map(|(phase, n)| format!("{phase} {n}")).collect();
        let _ = writeln!(out, "  busy with: {}", phases.join(", "));
    }

    fn print_waits(&self, out: &mut String) {
        out.push_str("\nWaiting, until what was asked for could be drawn\n");
        if self.waits.is_empty() {
            out.push_str("  nothing was asked for\n");
        }
        for (what, waits) in &self.waits {
            let n: u64 = waits.groups.iter().sum();
            let name = what.strip_prefix("preview-").map_or_else(|| what.clone(), |kind| format!("preview of {kind}"));
            let times = if n == 0 {
                "none finished".into()
            } else {
                format!("{}, {}, the longest {} ms", within(waits, 0.5), within(waits, 0.95), waits.longest)
            };
            let _ = writeln!(
                out,
                "  {name}: {n} done ({times}), {} failed, {} left before they were there",
                waits.failed, waits.left
            );
        }
    }

    fn print_operations(&self, out: &mut String) {
        out.push_str("\nOperations\n");
        if self.operations.is_empty() {
            out.push_str("  none\n");
        }
        for (what, outcomes) in &self.operations {
            let counts: Vec<String> = outcomes.iter().map(|(outcome, n)| format!("{n} {outcome}")).collect();
            let _ = writeln!(out, "  {what}: {}", counts.join(", "));
        }
    }

    fn print_gaps(&self, out: &mut String) {
        let gaps: BTreeSet<String> = [
            (self.lost, "records couldn't be written"),
            (self.unreadable, "lines couldn't be read"),
            (self.more, "single events were only counted, as too many came at once"),
        ]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, words)| format!("  {n} {words}\n"))
        .collect();
        if !gaps.is_empty() {
            out.push_str("\nMissing\n");
            out.extend(gaps);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;

    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn write(folder: &Path, session: (i64, u32), records: &[Value]) {
        let text: String = records.iter().map(|r| format!("{r}\n")).collect();
        fs::write(folder.join(format!("{}-{}-{}.jsonl", session.0, session.0, session.1)), text).unwrap();
    }

    fn header(time: i64, mode: &str, boot: Option<&str>) -> Value {
        json!({ "e": "session", "t": time, "version": "0.7.0 (abc1234)", "mode": mode, "boot": boot })
    }

    fn text(folder: &Path, days: i64) -> String {
        summary(folder, "~/d", days, NOW, &TimeZone::UTC)
    }

    fn has(text: &str, words: &str) {
        assert!(text.contains(words), "no {words:?} in:\n{text}");
    }

    #[test]
    fn a_week_is_summed_up() {
        let root = tempfile::tempdir().unwrap();
        let minute = |time: i64, cpu: u64, frames: u64| {
            json!({
                "e": "minute", "t": time, "awake_ms": 60_000, "asleep_ms": 1000, "cpu_ms": cpu, "rss_kib": 102_400,
                "swap_kib": 0, "frames": frames, "windows": { "gpu": 1 }, "drawn_ms": { "gpu": 45_000, "processor": 15_000 },
                "waits": { "preview-image": { "groups": [18, 0, 0, 1, 0, 0, 0, 1], "max": 3100, "failed": 2, "left": 5 } },
                "ops": { "copy": { "done": 3, "failed": 1 } }, "opened": { "files": 1 },
                "stalls": { "n": 2, "ms": 600, "max": 400 },
            })
        };
        let at = NOW - 3 * DAY;
        write(
            root.path(),
            (at, 10),
            &[
                header(at, "window", Some("one")),
                json!({ "e": "renderer", "t": at, "window": "files", "from": "unknown", "to": "processor" }),
                json!({ "e": "renderer", "t": at, "window": "files", "from": "gpu", "to": "processor" }),
                json!({ "e": "drawing", "t": at, "code": "gpu_device_lost", "severity": "error" }),
                json!({ "e": "stall", "t": at, "phase": "layout", "ms": 200, "up_ms": 900 }),
                json!({ "e": "stall", "t": at, "phase": "present", "ms": 400, "up_ms": 90_000 }),
                minute(at + 60, 600, 20),
                minute(at + 120, 6, 0),
                json!({ "e": "end", "t": at + 130, "status": 0 }),
            ],
        );
        let text = text(root.path(), 7);
        for words in [
            "scout diagnostics, 2027-01-08 08:00 to 2027-01-15 08:00\nfrom 1 files in ~/d",
            "scout 0.7.0 (abc1234): 1\n  1 of windows, 0 of the service; 2 file windows and 0 dialogs opened",
            "ran for 2 min in all, 1 min of that in minutes with something drawn; 2 s more asleep",
            "  1: normally",
            "with something drawn: 1.00% of a core",
            "minutes without: 0.01% of a core",
            "memory in use: 100 MiB (median)",
            "swapped out: 0 MiB",
            "by the graphics card: 75.0% of the time windows were open",
            "1 times from gpu to processor (files), a fallback",
            "error: gpu_device_lost, at least 1 times",
            "4 (1 in the first 5 s of a session), 1 s in all, the longest 400 ms",
            "busy with: layout 1, present 1",
            "preview of image: 40 done (50% within 16 ms, 95% within 250 ms, the longest 3100 ms), 4 failed, 10 left",
            "copy: 6 done, 2 failed",
        ] {
            has(&text, words);
        }
        assert!(!text.contains("unknown") && !text.contains("Missing"), "{text}");
    }

    #[test]
    fn unknown_is_not_zero() {
        let root = tempfile::tempdir().unwrap();
        let minute = json!({ "e": "minute", "t": NOW - 60, "awake_ms": 60_000, "cpu_ms": null, "rss_kib": null, "swap_kib": null,
            "frames": 1, "windows": { "unknown": 1 }, "drawn_ms": { "unknown": 60_000 } });
        write(root.path(), (NOW - 120, 1), &[header(NOW - 120, "window", None), minute]);
        let text = text(root.path(), 7);
        has(&text, "at least 0 s (1 samples unknown)");
        has(&text, "memory in use: unknown");
        has(&text, "not known, as nothing was drawn yet: 100.0%");
        has(&text, "no whole minute recorded");
    }

    #[test]
    fn each_way_to_end_is_told_apart() {
        let root = tempfile::tempdir().unwrap();
        let this_boot = store::boot();
        let session = |pid: u32, boot: Option<&str>, last: &[Value]| {
            let at = NOW - DAY + i64::from(pid);
            let begin = json!({ "e": "begin", "t": at });
            write(root.path(), (at, pid), &[&[header(at, "window", boot), begin], last].concat());
        };
        let at = NOW - DAY + 500;
        session(1, Some("one"), &[json!({ "e": "end", "t": at, "status": 1 })]);
        session(2, Some("one"), &[json!({ "e": "end", "t": at, "early": true })]);
        session(3, Some("one"), &[json!({ "e": "signal", "t": at, "n": 11 })]);
        session(4, Some("one"), &[json!({ "e": "signal", "t": at, "n": 15 })]);
        // Others of the same start of the computer came after it.
        session(5, Some("one"), &[json!({ "e": "stalling", "t": at - 100, "phase": "poll" })]);
        session(6, Some("two"), &[]);
        session(7, None, &[]);
        session(8, this_boot.as_deref(), &[]);
        let text = text(root.path(), 7);
        for words in [
            "  1: with an error status",
            "  1: called exit() before scout was done",
            "  1: crashed; scout.log has the backtrace\n     2027-01-14 08:08 (window, SIGSEGV)",
            "  1: asked to end",
            "  2: broke off while the computer went on",
            "(window, while the window was stalled)",
            "  2: broke off, perhaps with the computer",
        ] {
            has(&text, words);
        }
    }

    #[test]
    fn older_records_and_other_words_stay_out() {
        let root = tempfile::tempdir().unwrap();
        let op = |time: i64, what: &str| json!({ "e": "minute", "t": time, "awake_ms": 1, "ops": { what: { "done": 1 } } });
        let at = NOW - 3 * DAY;
        write(
            root.path(),
            (at, 1),
            &[header(at, "window", None), op(at, "copy"), op(NOW - 60, "move"), op(NOW - 60, "/home/you/secret")],
        );
        fs::write(root.path().join("1-2-3.jsonl"), "{\"cut\n[]\n{\"e\":\"minute\"}\n\u{1b}[2J\n").unwrap();
        let text = text(root.path(), 1);
        has(&text, "  move: 1 done");
        has(&text, "4 lines couldn't be read");
        assert!(!text.contains("copy") && !text.contains("secret") && !text.contains('\u{1b}'), "{text}");
    }

    #[test]
    fn nothing_recorded_says_how_to_begin() {
        let root = tempfile::tempdir().unwrap();
        has(&text(&root.path().join("none"), 7), "nothing recorded in ~/d\nTurn it on");
        has(&text(root.path(), 7), "nothing recorded in this time");
    }
}
