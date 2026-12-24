//! What `scout --version` and `scout --report` name: scout's commit and Rune's revision.

use std::path::Path;
use std::process::Command;

fn main() {
    println!("cargo::rerun-if-env-changed=SCOUT_COMMIT");
    let given = std::env::var("SCOUT_COMMIT").ok().filter(|c| !c.is_empty());
    let commit = given.or_else(from_git).unwrap_or_else(|| "unknown".to_owned());
    println!("cargo::rustc-env=SCOUT_COMMIT={commit}");

    let manifest = "../../Cargo.toml";
    println!("cargo::rerun-if-changed={manifest}");
    let text = std::fs::read_to_string(manifest).unwrap_or_default();
    let revision = text
        .lines()
        .find(|line| line.starts_with("rune = "))
        .and_then(|line| line.split_once("rev = \"")?.1.split_once('"'))
        .map_or("(unknown revision)", |(revision, _)| revision);
    println!("cargo::rustc-env=SCOUT_RUNE_REVISION={revision}");
}

/// Without "-dirty": Cargo doesn't run this again for every edit, so it would often be wrong.
fn from_git() -> Option<String> {
    // Every commit, checkout and reset adds a line to the reflog, wherever the branch itself is stored.
    let reflog = git(&["rev-parse", "--git-path", "logs/HEAD"]).filter(|p| Path::new(p).exists());
    match reflog {
        Some(path) => println!("cargo::rerun-if-changed={path}"),
        // A path that doesn't exist makes Cargo run this every time.
        None => println!("cargo::rerun-if-changed=no-reflog"),
    }
    git(&["rev-parse", "--short=7", "HEAD"])
}

fn git(arguments: &[&str]) -> Option<String> {
    let output = Command::new("git").args(arguments).output().ok().filter(|o| o.status.success())?;
    Some(String::from_utf8(output.stdout).ok()?.trim().to_owned()).filter(|s| !s.is_empty())
}
