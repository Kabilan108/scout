//! `scout --report`: a debug report safe to post in public. Owner: C7. Qt source: report.cpp.
//!
//! One fenced Markdown block that names no paths under the user's home other than scout's own
//! config and log, and no environment variables other than the two it lists.

use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::config::{self, ConfigReport};
use crate::{logging, os_message};

const TAIL_LINES: usize = 50;
/// How the log starts the lines of an entry after its first.
const CONTINUATION: &str = "    ";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Environment {
    pub platform: String,
    pub desktop: String,
    pub session_type: String,
    pub home: PathBuf,
    pub config_path: PathBuf,
    pub log_path: PathBuf,
}

impl Environment {
    pub fn current(platform: &str) -> Self {
        let variable = |name| std::env::var_os(name).unwrap_or_default().to_string_lossy().into_owned();
        Environment {
            platform: platform.to_owned(),
            desktop: variable("XDG_CURRENT_DESKTOP"),
            session_type: variable("XDG_SESSION_TYPE"),
            home: std::env::home_dir().unwrap_or_else(|| "/".into()),
            config_path: config::default_path(),
            log_path: logging::path().unwrap_or_else(logging::default_path),
        }
    }
}

/// `analyze` checks the text of the config. The Qt line becomes "Rune <revision>".
pub fn build(environment: &Environment, analyze: impl FnOnce(&str) -> ConfigReport) -> String {
    let log_path = environment.log_path.to_string_lossy();
    let mut rotated_path = environment.log_path.clone().into_os_string();
    rotated_path.push(".1");
    let rotated_name = rotated_path.to_string_lossy();
    let log = read_lines(&environment.log_path);
    let rotated = read_lines(Path::new(&rotated_path)).unwrap_or_default();
    let lines = log.as_deref().unwrap_or_default();

    let mut body =
        format!("scout {}\nRune {}\nplatform: {}", logging::version(), env!("SCOUT_RUNE_REVISION"), environment.platform);
    if let Some(last) =
        last_start_platform(lines).or_else(|| last_start_platform(&rotated)).filter(|p| *p != environment.platform)
    {
        body += &format!(", {last} at the last start in scout.log");
    }
    let or_unset = |value: &str| if value.is_empty() { "(unset)".to_owned() } else { value.to_owned() };
    body += &format!(
        "\nXDG_CURRENT_DESKTOP: {}\nXDG_SESSION_TYPE: {}\n\n{}\n",
        or_unset(&environment.desktop),
        or_unset(&environment.session_type),
        config_section(&environment.config_path, analyze)
    );

    let crash = last_crash(lines);
    let mut tail_start = 0;
    if log.is_some() {
        tail_start = lines.len().saturating_sub(TAIL_LINES);
        // Frames of the crash printed in full below would only repeat it here, without its first line.
        if let Some(crash) = crash.as_ref().filter(|c| c.signal.start < tail_start) {
            tail_start = tail_start.max(crash.signal.end);
        }
        // Half an entry could be half a file name, which nothing marks as one.
        while tail_start > 0 && tail_start < lines.len() && lines[tail_start].starts_with(CONTINUATION) {
            tail_start -= 1;
        }
        body += &format!("log: {log_path}, last {}\n", count(lines.len() - tail_start, "line"));
        for line in &lines[tail_start..] {
            body += line;
            body.push('\n');
        }
    } else if environment.log_path.exists() {
        body += &format!("log: can't read {log_path}\n");
    } else {
        body += &format!("log: none at {log_path}\n");
    }

    let older = match crash {
        Some(crash) => (crash.start < tail_start).then_some((&log_path, crash)),
        None => last_crash(&rotated).map(|crash| (&rotated_name, crash)),
    };
    if let Some((source, crash)) = older {
        body += &format!("\nmost recent crash, from {source} line {}:\n{}\n", crash.start + 1, crash.text.join("\n"));
    }

    let home = environment.home.to_string_lossy();
    let body = redact_home(&body, &home, &[&environment.config_path.to_string_lossy(), &log_path, &rotated_name]);
    let longest = body.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.saturating_add(1).max(3));
    format!("{fence}text\n{body}{fence}\n")
}

fn count(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

fn read_lines(path: &Path) -> Option<Vec<String>> {
    let bytes = std::fs::read(path).ok()?;
    let mut lines: Vec<String> = String::from_utf8_lossy(&bytes).split('\n').map(str::to_owned).collect();
    if lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    Some(lines)
}

/// What follows "2026-10-28 19:20:01.234 [4242] ", if the line starts like that.
fn after_stamp(line: &str) -> Option<&str> {
    let (stamp, rest) = line.split_at_checked(23)?;
    let shaped =
        stamp.bytes().zip(*b"0000-00-00 00:00:00.000").all(|(c, like)| if like == b'0' { c.is_ascii_digit() } else { c == like });
    let (pid, message) = rest.strip_prefix(" [")?.split_once("] ")?;
    (shaped && !pid.is_empty() && pid.bytes().all(|c| c.is_ascii_digit())).then_some(message)
}

struct Crash {
    /// Its first line.
    start: usize,
    /// The lines of the last entry that belongs to it.
    signal: Range<usize>,
    text: Vec<String>,
}

/// The last crash line and the backtrace under it, whose lines carry no timestamp.
fn last_crash(lines: &[String]) -> Option<Crash> {
    let is_panic = |line: &String| after_stamp(line).is_some_and(|m| m.starts_with("F crash: panic "));
    let is_signal = |line: &String| after_stamp(line).is_some_and(|m| m.starts_with("F crash: signal "));
    let entry = |start: usize| start..(start + 1..lines.len()).find(|&i| after_stamp(&lines[i]).is_some()).unwrap_or(lines.len());
    let mut start = lines.iter().rposition(|l| is_signal(l) || is_panic(l))?;
    let signal = entry(start);
    let mut text = lines[signal.clone()].to_vec();
    // A panic that aborts logs SIGABRT as the process's next entry, and only the panic says what went
    // wrong. A panic during a panic adds one more. Other processes may have logged in between.
    let pid = process(&lines[start]);
    let earlier = (0..start).rev().filter(|&i| after_stamp(&lines[i]).is_some() && process(&lines[i]) == pid);
    for i in earlier.take_while(|&i| is_panic(&lines[i])) {
        text.splice(0..0, lines[entry(i)].iter().cloned());
        start = i;
    }
    Some(Crash { start, signal, text })
}

fn process(line: &str) -> Option<&str> {
    line.split_once(" [")?.1.split_once(']').map(|(pid, _)| pid)
}

fn last_start_platform(lines: &[String]) -> Option<&str> {
    lines.iter().rev().find_map(|line| {
        let start = after_stamp(line)?.strip_prefix("I scout ")?;
        start.rmatch_indices(" starting: mode ").find_map(|(at, marker)| {
            let (mode, rest) = start[at + marker.len()..].split_once(", platform ")?;
            let is_word = !mode.is_empty() && mode.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_');
            rest.split_once(',').map(|(platform, _)| platform).filter(|p| is_word && !p.is_empty())
        })
    })
}

fn config_section(path: &Path, analyze: impl FnOnce(&str) -> ConfigReport) -> String {
    let shown = path.to_string_lossy();
    if !path.exists() {
        return format!("config: none at {shown}, so scout uses its defaults\n");
    }
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) => return format!("config: {shown}, can't read it: {}\n", os_message(&e)),
    };
    let report = analyze(&String::from_utf8_lossy(&bytes).replace('\r', ""));
    let mut out = format!("config: {shown}\n{}, {}\n", count(report.errors.len(), "error"), count(report.notes.len(), "note"));
    for error in &report.errors {
        out += &format!("  {error}\n");
    }
    out
}

/// Paths under `home` become `~/…`, except those in `keep`, which only get `home` shortened to `~`.
///
/// `home` may be written as `~`, or percent-encoded as in a file URL. Log lines embed paths with
/// spaces, so a path runs through the line's last slash, then to a quote, bracket, comma, ": " or
/// the end of the line. A kept path counts only with no slash after it on the line. A line break in
/// a file name continues the line: see [`line_ends`].
pub fn redact_home(text: &str, home: &str, keep: &[&str]) -> String {
    let root = clean_path(home);
    let encoded = percent_encoded(&root);
    let spellings: &[&str] = if home.is_empty() || root == "/" { &[] } else { &[&root, &encoded] };
    let kept: Vec<String> = keep
        .iter()
        .filter_map(|k| clean_path(k).strip_prefix(root.as_str()).filter(|tail| tail.starts_with('/')).map(str::to_owned))
        .collect();

    let ends = line_ends(text);
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while let Some(first) = text[i..].chars().next() {
        let (before, from) = text.split_at(i);
        let at_boundary = before.ends_with("file://") || !before.chars().next_back().is_some_and(is_path_char);
        // A match counts only if the home ends there, not "/home/you" in "/home/youth".
        let ends_home = |rest: &str| rest.starts_with('/') || !rest.chars().next().is_some_and(is_path_char);
        let is_home = |home: &&str| {
            let there = from.as_bytes().get(..home.len());
            there.is_some_and(|t| t == home.as_bytes() || (*home == encoded && t.eq_ignore_ascii_case(home.as_bytes())))
                && from.get(home.len()..).is_some_and(ends_home)
        };
        let prefix = spellings.iter().chain(&["~"]).find(|h| at_boundary && is_home(h));
        let Some(prefix) = prefix else {
            out.push(first);
            i += first.len_utf8();
            continue;
        };
        let after = &from[prefix.len()..];
        let from_here = text.len() - after.len();
        let end = ends[ends.partition_point(|&end| end < from_here)];
        let line = &text[from_here..end];
        // Kept paths are matched whole first: they are known to end where a space and more words follow.
        // A slash later on the line could mean the match was only the start of a longer path.
        let is_kept = |tail: &&String| {
            line.strip_prefix(tail.as_str()).is_some_and(|rest| {
                !rest.contains('/') && !rest.starts_with(['\r', '\n']) && !rest.chars().next().is_some_and(is_path_char)
            })
        };
        let length = match kept.iter().filter(is_kept).map(String::len).max() {
            Some(length) => {
                out.push('~');
                out += &line[..length];
                length
            }
            None => {
                let length = path_length(line);
                out += match &line[..length] {
                    "" => "~",
                    "/" => "~/",
                    _ => "~/…",
                };
                length
            }
        };
        i += prefix.len() + length;
    }
    out
}

/// Where each line ends, the end of the text included, taking the log's continuation lines as part of
/// the line before. The log indents what follows a line break in a message, and a file name may hold
/// one. The frames under a panic are indented as well, but are lines of their own.
fn line_ends(text: &str) -> Vec<usize> {
    let mut ends = Vec::new();
    let mut in_frames = false;
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let continues = line.starts_with(CONTINUATION) && !in_frames;
        if !continues && at > 0 {
            ends.push(at - 1);
        }
        if !line.starts_with(CONTINUATION) {
            in_frames = false;
        }
        in_frames |= line.trim_end().ends_with(", backtrace follows");
        at += line.len();
    }
    ends.push(if text.ends_with('\n') { at - 1 } else { at });
    ends.push(text.len());
    ends
}

/// A delimiter can sit in a folder name too, as in "~/Clients (2026)/Acme", so the path runs at
/// least to the line's last slash; only a file name's tail can show.
fn path_length(line: &str) -> usize {
    let start = if line.starts_with('/') { line.rfind('/').unwrap_or(0) } else { 0 };
    let ends = |(at, c): &(usize, char)| {
        let next = line[start + at + c.len_utf8()..].chars().next();
        match c {
            '"' | '\'' | '(' | ')' | '[' | ']' | ',' | '\t' => true,
            ':' => matches!(next, None | Some(' ')),
            ' ' => matches!(next, Some('(' | '[')),
            _ => false,
        }
    };
    line[start..].char_indices().find(ends).map_or(line.len(), |(at, _)| start + at)
}

fn is_path_char(c: char) -> bool {
    // Qt looks at UTF-16 units, so nothing past the basic plane counts as a letter.
    (c.is_alphanumeric() && c <= '\u{ffff}') || "._-+@~/".contains(c)
}

/// Without doubled slashes, "." and "..", or a slash at the end. An empty path stays empty.
fn clean_path(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/').filter(|p| !matches!(*p, "" | ".")) {
        match (part, parts.last()) {
            ("..", Some(&last)) if last != ".." => drop(parts.pop()),
            ("..", _) if absolute => {}
            _ => parts.push(part),
        }
    }
    format!("{}{}", if absolute { "/" } else { "" }, parts.join("/"))
}

/// As a file URL spells it, e.g. "/home/you%20space".
fn percent_encoded(path: &str) -> String {
    path.bytes().fold(String::new(), |mut out, b| {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            out.push(char::from(b));
        } else {
            out += &format!("%{b:02X}");
        }
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn home_paths_are_redacted() {
        let redact = |text| redact_home(text, "/home/you", &["/home/you/.config/scout/scout.conf"]);
        for (text, expected) in [
            ("window closed by q: /home/you/My Docs (2 tabs)", "window closed by q: ~/… (2 tabs)"),
            ("task failed: Copying a (/home/you/a b.txt, /home/you/c)", "task failed: Copying a (~/…)"),
            ("can't read /home/you/tax 2025.pdf: Permission denied", "can't read ~/…: Permission denied"),
            ("args [/home/you, /home/you/x]", "args [~, ~/…]"),
            ("args [/home/you/Clients (2026)/Acme/Payroll]", "args [~/…]"),
            ("args [/home/you/Tony's clients/Acme/Payroll]", "args [~/…]"),
            ("args [file:///home/you/Documents/private%20stuff/project]", "args [file://~/…]"),
            ("window for /home/you/x (1 items)\nnext /home/you/y", "window for ~/… (1 items)\nnext ~/…"),
            ("/home/you/repos/scout/build/scout(main+0x2) [0x1]", "~/…(main+0x2) [0x1]"),
            ("line 2: map gw cd ~/work, then cd ~", "line 2: map gw cd ~/…, then cd ~"),
            ("config: /home/you/.config/scout/scout.conf", "config: ~/.config/scout/scout.conf"),
            ("config: ~/.config/scout/scout.conf.bak", "config: ~/…"),
            ("/home/you/.config/scout/scout.conf (old)/Clients/Acme", "~/…"),
            ("reading /home/you/.config/scout/scout.conf with ``` inside", "reading ~/.config/scout/scout.conf with ``` inside"),
            ("reading /home/you/.config/scout/scout.conf with /home/you/a b", "reading ~/…"),
            ("/home/youth/x /nix/store/home/you/x a~/b", "/home/youth/x /nix/store/home/you/x a~/b"),
            // Line breaks in file names, as the log writes them.
            ("can't read /home/you/a\n    secret: denied", "can't read ~/…: denied"),
            ("opened /home/you/a\n    b/secret plans\n    more", "opened ~/…"),
            ("opened /home/you/a\n    secret\nnext line", "opened ~/…\nnext line"),
            ("in /home/you/.config/scout/scout.conf\n    secret", "in ~/…"),
            ("in /home/you/.config/scout/scout.conf\rsecret", "in ~/…"),
            ("opened /home/you/a\r\n    secret", "opened ~/…"),
            ("opened /home/you\n    secret", "opened ~/…"),
            ("task failed: x (/home/you/a\n    secret, /home/you/b)", "task failed: x (~/…)"),
            (
                "crash: panic at /home/you/s.rs:1:2: at /home/you/a\n    secret, backtrace follows\n       0: main\n             at /home/you/m.rs:3:4\n       1: end\nnext",
                "crash: panic at ~/…, backtrace follows\n       0: main\n             at ~/…\n       1: end\nnext",
            ),
            // Where a character boundary could be missed.
            ("é/home/you/é/ü.txt", "é/home/you/é/ü.txt"),
            ("“/home/you/é/ü.txt”: gone", "“~/…: gone"),
            ("/home/yoü", "/home/yoü"),
        ] {
            assert_eq!(redact(text), expected, "{text}");
        }
        assert_eq!(redact_home("args [file:///home/you%20space/Clients/Acme]", "/home/you space", &[]), "args [file://~/…]");
        assert_eq!(redact_home("args [file:///home/you%25/Clients/Acme]", "/home/you%", &[]), "args [file://~/…]");
        assert_eq!(redact_home("args [file:///home/m%c3%bcller/x]", "/home/müller", &[]), "args [file://~/…]");
    }

    #[test]
    fn paths_are_cleaned() {
        for (path, clean) in
            [("", ""), ("/", "/"), ("//a//b/", "/a/b"), ("/a/./b/../c", "/a/c"), ("/../a", "/a"), ("../a", "../a")]
        {
            assert_eq!(clean_path(path), clean, "{path}");
        }
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        environment: Environment,
        home: String,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().join("report-home");
            let environment = Environment {
                platform: "wayland".into(),
                desktop: "niri".into(),
                session_type: String::new(),
                config_path: home.join(".config/scout/scout.conf"),
                log_path: home.join(".local/state/scout/scout.log"),
                home: home.clone(),
            };
            Fixture { _dir: dir, environment, home: home.to_str().unwrap().to_owned() }
        }
        /// Stands in for C3's `analyze`: one error and one note.
        fn build(&self) -> String {
            let report = build(&self.environment, |text| {
                assert_eq!(text, "bogus\nunmap gr\n");
                ConfigReport {
                    lines: Vec::new(),
                    errors: vec!["line 1: unknown command bogus".into()],
                    notes: vec!["line 2: unmap gr removes the default gr".into()],
                }
            });
            assert!(!report.contains(&self.home), "{report}");
            report
        }
        fn write(path: &Path, content: impl AsRef<[u8]>) {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        fn log(&self, content: impl AsRef<[u8]>) {
            Self::write(&self.environment.log_path, content);
        }
    }

    fn line(pid: u32, text: &str) -> String {
        format!("2026-10-28 19:20:01.234 [{pid}] {text}\n")
    }

    fn lines(range: std::ops::Range<u32>, pid: u32, text: &str) -> String {
        range.map(|i| line(pid, &format!("{text} {i}"))).collect()
    }

    fn crash_with_frames(pid: u32, frames: u32) -> String {
        let frames: String = (0..frames).map(|i| format!("scout(frame{pid}_{i}+0x1) [0x1]\n")).collect();
        line(pid, "F crash: signal 11 (SIGSEGV), backtrace follows") + &frames
    }

    #[test]
    fn a_report_without_files_says_so() {
        let r = Fixture::new().build();
        assert!(r.starts_with(&format!("```text\nscout {}\nRune {}\n", logging::version(), env!("SCOUT_RUNE_REVISION"))), "{r}");
        assert!(r.ends_with("\n```\n"));
        assert!(r.contains("\nplatform: wayland\nXDG_CURRENT_DESKTOP: niri\nXDG_SESSION_TYPE: (unset)\n\n"), "{r}");
        assert!(r.contains("\nconfig: none at ~/.config/scout/scout.conf, so scout uses its defaults\n"), "{r}");
        assert!(r.contains("\nlog: none at ~/.local/state/scout/scout.log\n"), "{r}");
        assert!(!r.contains("crash"));
    }

    #[test]
    fn a_report_shows_the_config_the_tail_and_an_older_crash() {
        let f = Fixture::new();
        Fixture::write(&f.environment.config_path, "bogus\r\nunmap gr\r\n");
        let home = &f.home;
        let log = line(7, "I scout 0.3.2 (abc1234) starting: mode window, platform xcb, args []")
            + &line(7, "F crash: signal 11 (SIGSEGV), backtrace follows")
            + "/nix/store/abc-scout/bin/scout(_ZN10MainWindow4tickEv+0x1a) [0x401000]\n"
            + &format!("{home}/repos/scout/build/scout(main+0x2) [0x402000]\n")
            + &lines(0..60, 8, "I filler")
            + &line(8, &format!("E can't read {home}/Secret Plans/tax 2025.pdf: Permission denied"))
            + &line(8, &format!("I reading {home}/.config/scout/scout.conf with ``` inside"));
        f.log(&log);
        let r = f.build();
        assert!(r.starts_with("````text\n") && r.ends_with("\n````\n"), "{r}");
        assert!(r.contains("\nplatform: wayland, xcb at the last start in scout.log\n"), "{r}");
        assert!(r.contains("\nconfig: ~/.config/scout/scout.conf\n1 error, 1 note\n  line 1: unknown command bogus\n\n"), "{r}");
        assert!(r.contains("\nlog: ~/.local/state/scout/scout.log, last 50 lines\n"), "{r}");
        assert!(r.contains("] I filler 12\n") && !r.contains("] I filler 11\n"));
        assert!(r.contains("] E can't read ~/…: Permission denied\n") && !r.contains("Secret"), "{r}");
        assert!(r.contains("] I reading ~/.config/scout/scout.conf with ``` inside\n"));
        assert!(
            r.ends_with(
                "\nmost recent crash, from ~/.local/state/scout/scout.log line 2:\n\
                 2026-10-28 19:20:01.234 [7] F crash: signal 11 (SIGSEGV), backtrace follows\n\
                 /nix/store/abc-scout/bin/scout(_ZN10MainWindow4tickEv+0x1a) [0x401000]\n\
                 ~/…(main+0x2) [0x402000]\n````\n"
            ),
            "{r}"
        );

        // A crash among the last lines is shown there, once.
        let log = log + &line(9, "F crash: signal 6 (SIGABRT), backtrace follows") + "scout(+0x1) [0x1]\n" + &line(10, "I after");
        f.log(&log);
        let r = f.build();
        assert_eq!(r.matches("F crash").count(), 1);
        assert!(r.contains("] F crash: signal 6 (SIGABRT), backtrace follows\nscout(+0x1) [0x1]\n"));
        assert!(!r.contains("most recent crash"));

        // After a rotation the crash may only be in scout.log.1.
        fs::rename(&f.environment.log_path, f.environment.log_path.with_extension("log.1")).unwrap();
        f.log(line(11, "I fresh"));
        let r = f.build();
        assert!(r.contains("\nlog: ~/.local/state/scout/scout.log, last 1 line\n"), "{r}");
        assert!(
            r.contains(
                "\nmost recent crash, from ~/.local/state/scout/scout.log.1 line 67:\n\
                 2026-10-28 19:20:01.234 [9] F crash: signal 6 (SIGABRT), backtrace follows\nscout(+0x1) [0x1]\n```\n"
            ),
            "{r}"
        );
    }

    #[test]
    fn a_crash_cut_by_the_tail_is_not_repeated() {
        let f = Fixture::new();
        // When the last 50 lines start inside the crash shown below, its frames aren't repeated.
        f.log(line(12, "I start") + &crash_with_frames(12, 10) + &lines(0..45, 13, "I after"));
        let r = f.build();
        assert!(
            r.contains("\nlog: ~/.local/state/scout/scout.log, last 45 lines\n2026-10-28 19:20:01.234 [13] I after 0\n"),
            "{r}"
        );
        assert_eq!(r.matches("frame12_9").count(), 1);
        assert!(r.contains("\nmost recent crash, from ~/.local/state/scout/scout.log line 2:\n"), "{r}");

        // An older crash's frames stay: nothing else in the report shows them.
        f.log(line(14, "I start") + &crash_with_frames(14, 10) + &lines(0..44, 15, "I after") + &crash_with_frames(15, 1));
        let r = f.build();
        assert!(r.contains("\nlog: ~/.local/state/scout/scout.log, last 50 lines\nscout(frame14_6+0x1) [0x1]\n"), "{r}");
        assert!(r.contains("scout(frame15_0+0x1) [0x1]\n```\n"));
        assert!(!r.contains("most recent crash"));
    }

    #[test]
    fn a_panic_is_a_crash_and_explains_the_abort_after_it() {
        let f = Fixture::new();
        let panic =
            line(3, "F crash: panic in thread main at src/a.rs:1:2: oh no, backtrace follows") + "       0: scout::main\n";
        let filler = lines(0..60, 5, "I filler");
        f.log(panic.clone() + &filler);
        assert!(f.build().ends_with("scout.log line 1:\n2026-10-28 19:20:01.234 [3] F crash: panic in thread main at src/a.rs:1:2: oh no, backtrace follows\n       0: scout::main\n```\n"));
        f.log(panic.clone() + &crash_with_frames(3, 1) + &filler);
        let r = f.build();
        assert!(r.contains("scout.log line 1:\n") && r.contains("oh no") && r.contains("frame3_0"), "{r}");
        // Other processes may log between the two.
        f.log(panic.clone() + &line(9, "I elsewhere") + &crash_with_frames(3, 1) + &filler);
        let r = f.build();
        assert!(
            r.contains("scout.log line 1:\n") && r.contains("oh no") && r.contains("frame3_0") && !r.contains("elsewhere"),
            "{r}"
        );
        // A panic while another unwinds: both are shown, and an earlier one that was survived isn't.
        let survived =
            line(3, "F crash: panic in thread main at src/z.rs:1:2: long ago, backtrace follows") + &line(3, "I went on");
        f.log(survived + &panic + &panic.replace("oh no", "in drop") + &crash_with_frames(3, 1) + &filler);
        let r = f.build();
        assert!(
            r.contains("scout.log line 3:\n") && r.contains("oh no") && r.contains("in drop") && !r.contains("long ago"),
            "{r}"
        );
        // Another process's crash has nothing to do with it.
        f.log(panic + &crash_with_frames(4, 1) + &filler);
        let r = f.build();
        assert!(r.contains("scout.log line 3:\n") && !r.contains("oh no"), "{r}");
    }

    #[test]
    fn words_in_a_message_are_not_a_crash() {
        let f = Fixture::new();
        let log =
            line(1, "I opened /x/] F crash: signal 11") + &line(2, "I a ] I scout x starting: mode window, platform xcb, y");
        f.log(log + &lines(0..60, 5, "I filler"));
        let r = f.build();
        assert!(!r.contains("most recent crash") && r.contains("\nplatform: wayland\n"), "{r}");
    }

    #[test]
    fn the_tail_never_starts_inside_an_entry() {
        let f = Fixture::new();
        let home = f.home.clone();
        f.log(line(1, &format!("I opened {home}/a\n    b\n    secret name")) + &lines(0..49, 5, "I filler"));
        let r = f.build();
        assert!(!r.contains("secret") && r.contains("last 52 lines\n") && r.contains("] I opened ~/…\n"), "{r}");
    }

    #[test]
    fn unreadable_files_are_reported() {
        let f = Fixture::new();
        fs::create_dir_all(&f.environment.config_path).unwrap();
        fs::create_dir_all(&f.environment.log_path).unwrap();
        let r = f.build();
        assert!(r.contains("\nconfig: ~/.config/scout/scout.conf, can't read it: Is a directory\n"), "{r}");
        assert!(r.contains("\nlog: can't read ~/.local/state/scout/scout.log\n"), "{r}");
    }

    #[test]
    fn the_last_start_names_the_platform() {
        let start = |rest: &str| vec![line(1, rest).trim_end().to_owned()];
        assert_eq!(
            last_start_platform(&start("I scout 0.4.0 (x) starting: mode window, platform wayland, args []")),
            Some("wayland")
        );
        assert_eq!(last_start_platform(&start("I scout 0.4.0 (x) starting: mode , platform wayland, args []")), None);
        assert_eq!(last_start_platform(&start("I scout portal: open")), None);
        assert_eq!(last_start_platform(&["] I scout x starting: mode window, platform xcb, args []".to_owned()]), None);
    }
}
