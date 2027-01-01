//! The real program, on a home folder of its own and without a display.

use std::path::Path;
use std::process::{Command, Output};

fn scout(home: &Path, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_scout"))
        .args(arguments)
        .env_clear()
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
        .env("LD_LIBRARY_PATH", std::env::var_os("LD_LIBRARY_PATH").unwrap_or_default())
        .output()
        .unwrap()
}

fn said(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn checks_the_config_from_the_command_line() {
    let home = tempfile::tempdir().unwrap();
    let none = scout(home.path(), &["--check-config"]);
    assert_eq!((none.status.code(), said(&none).contains("no config at")), (Some(0), true), "{none:?}");

    std::fs::create_dir_all(home.path().join("config/scout")).unwrap();
    std::fs::write(home.path().join("config/scout/scout.conf"), "set hidden true\nfrobnicate\n").unwrap();
    let bad = scout(home.path(), &["--check-config"]);
    assert_eq!(bad.status.code(), Some(1));
    assert!(said(&bad).contains("line 2: unknown command frobnicate"), "{bad:?}");

    let missing = scout(home.path(), &["--check-config", "/nonexistent/x.conf"]);
    assert_eq!((missing.status.code(), said(&missing).contains("can't read")), (Some(1), true), "{missing:?}");
    assert!(!home.path().join("state/scout/scout.log").exists(), "tools stay out of the log");
}

#[test]
fn reports_without_a_display() {
    let home = tempfile::tempdir().unwrap();
    let report = scout(home.path(), &["--report"]);
    assert_eq!(report.status.code(), Some(0), "{report:?}");
    let text = said(&report);
    assert!(text.starts_with(concat!("```text\nscout ", env!("CARGO_PKG_VERSION"))) && text.ends_with("\n```\n"), "{text}");
    assert!(text.contains("\nconfig: none at ") && text.contains("\nlog: none at "), "{text}");
    assert!(!home.path().join("state").exists(), "a report leaves nothing behind");
    assert!(!said(&report).contains(home.path().to_str().unwrap()), "{report:?}");
}

/// Every diagnostics file there is, as one text.
fn recorded(home: &Path) -> String {
    let files = std::fs::read_dir(home.join("state/scout/diagnostics")).into_iter().flatten().flatten();
    files.map(|file| std::fs::read_to_string(file.path()).unwrap()).collect()
}

#[test]
fn diagnostics_are_recorded_only_when_asked_for() {
    let home = tempfile::tempdir().unwrap();
    let folder = home.path().join("state/scout/diagnostics");
    std::fs::create_dir_all(home.path().join("config/scout")).unwrap();
    let config = home.path().join("config/scout/scout.conf");

    std::fs::write(&config, "set hidden true\n").unwrap();
    scout(home.path(), &["/home/you/secret"]);
    scout(home.path(), &["--service"]);
    let none = scout(home.path(), &["--diagnostics"]);
    assert_eq!(none.status.code(), Some(0), "{none:?}");
    assert!(said(&none).contains("nothing recorded in ~/state/scout/diagnostics\nTurn it on"), "{none:?}");
    assert!(!folder.exists());

    std::fs::write(&config, "set diagnostics true\n").unwrap();
    scout(home.path(), &["--no-config"]);
    assert!(!folder.exists());
    scout(home.path(), &["/home/you/secret"]);
    scout(home.path(), &["--service"]);
    let records = recorded(home.path());
    assert!(records.contains(r#""mode":"window""#) && records.contains(r#""mode":"service""#), "{records}");
    assert_eq!(records.matches(r#""e":"end""#).count(), 2, "{records}");
    assert!(!records.contains("secret") && !records.contains(home.path().to_str().unwrap()), "{records}");

    let summary = said(&scout(home.path(), &["--diagnostics=1"]));
    assert!(summary.contains("1 of windows, 1 of the service") && summary.contains("2: with an error status"), "{summary}");

    // Off again: what there is stays until it is too old, and nothing is added.
    std::fs::write(&config, "").unwrap();
    std::fs::write(folder.join("1000-1000-1.jsonl"), "{}\n").unwrap();
    scout(home.path(), &["--diagnostics"]);
    assert_eq!(recorded(home.path()), records);
}

#[test]
fn says_what_is_wrong_and_logs_failed_starts() {
    let home = tempfile::tempdir().unwrap();
    let unknown = scout(home.path(), &["--nope"]);
    assert_eq!(
        (unknown.status.code(), String::from_utf8_lossy(&unknown.stderr).trim()),
        (Some(1), "scout: Unknown option 'nope'.")
    );

    let window = scout(home.path(), &[]);
    assert_eq!(window.status.code(), Some(1), "{window:?}");
    let log = std::fs::read_to_string(home.path().join("state/scout/scout.log")).unwrap();
    assert!(log.contains("starting: mode window, platform none"), "{log}");
    assert!(log.contains("exit status 1"), "{log}");
}
