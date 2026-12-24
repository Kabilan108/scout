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
    let text = std::fs::read_to_string(manifest).expect("the workspace manifest");
    let revision = text
        .lines()
        .find(|line| line.starts_with("rune = "))
        .and_then(|line| line.split_once("rev = \"")?.1.split_once('"'))
        .expect("Cargo.toml pins rune to a rev")
        .0;
    println!("cargo::rustc-env=SCOUT_RUNE_REVISION={revision}");
}

fn from_git() -> Option<String> {
    // Committing or switching branches changes one of these.
    let branch = git(&["symbolic-ref", "--quiet", "HEAD"]).unwrap_or_else(|| "HEAD".to_owned());
    for name in ["HEAD", &branch, "packed-refs"] {
        if let Some(path) = git(&["rev-parse", "--git-path", name]).filter(|p| Path::new(p).exists()) {
            println!("cargo::rerun-if-changed={path}");
        }
    }
    git(&["describe", "--always", "--dirty", "--abbrev=7", "--exclude=*"])
}

fn git(arguments: &[&str]) -> Option<String> {
    let output = Command::new("git").args(arguments).output().ok().filter(|o| o.status.success())?;
    Some(String::from_utf8(output.stdout).ok()?.trim().to_owned()).filter(|s| !s.is_empty())
}
