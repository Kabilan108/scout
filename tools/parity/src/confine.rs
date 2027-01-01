//! `parity confine`: a program that may only change files below given folders.
//!
//! The kernel enforces it (Landlock), for the program and everything it starts. It may execute only
//! what is named, so no key press can open a real application. Landlock doesn't cover changing modes
//! and times or connecting to a socket, so run.rs puts a file system around this that has nothing else
//! in it; `--absent` checks that it is there.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::FileExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use landlock::{ABI, AccessFs, CompatLevel, Compatible, PathBeneath, PathFd, Ruleset, RulesetAttr, RulesetCreatedAttr, Scope};

use crate::Result;

/// Only returns if the program could not be started.
pub fn run(arguments: Vec<OsString>) -> Box<dyn std::error::Error> {
    match start(arguments) {
        Ok(never) => match never {},
        Err(e) => e,
    }
}

fn start(arguments: Vec<OsString>) -> Result<std::convert::Infallible> {
    let (mut write, mut execute, mut below, mut absent) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut arguments = arguments.into_iter();
    loop {
        let option = arguments.next().ok_or("confine: no program")?;
        let list = match option.to_str() {
            Some("--write") => &mut write,
            Some("--exec") => &mut execute,
            Some("--exec-below") => &mut below,
            Some("--absent") => &mut absent,
            Some("--") => break,
            _ => return Err(format!("confine: unknown option {}", option.display()).into()),
        };
        list.push(PathBuf::from(arguments.next().ok_or("confine: an option needs a value")?));
    }
    let program = find(&arguments.next().ok_or("confine: no program")?)?;
    execute.push(program.clone());
    if let Some(path) = absent.iter().find(|p| p.symlink_metadata().is_ok()) {
        return Err(format!("confine: {} is within reach", path.display()).into());
    }
    let mut allowed = below;
    for file in execute {
        allowed.extend(needed_to_execute(&find(file.as_os_str())?)?);
    }
    restrict(&write, &allowed)?;
    for folder in &write {
        probe(folder)?;
    }
    Err(format!("can't start {}: {}", program.display(), Command::new(&program).args(arguments).exec()).into())
}

fn restrict(write: &[PathBuf], execute: &[PathBuf]) -> Result<()> {
    // Truncation is covered from ABI 3 on. A kernel without it can't confine a file manager.
    let writing = AccessFs::from_write(ABI::V3);
    let mut rules = Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(writing | AccessFs::Execute)?
        .set_compatibility(CompatLevel::BestEffort)
        .scope(Scope::Signal | Scope::AbstractUnixSocket)?
        .set_compatibility(CompatLevel::HardRequirement)
        .create()?;
    for folder in write {
        rules = rules.add_rule(PathBeneath::new(PathFd::new(folder)?, writing))?;
    }
    rules = rules.add_rule(PathBeneath::new(PathFd::new("/dev/null")?, AccessFs::WriteFile | AccessFs::Truncate))?;
    for file in execute {
        rules = rules.add_rule(PathBeneath::new(PathFd::new(file)?, AccessFs::Execute))?;
    }
    rules.restrict_self()?;
    Ok(())
}

/// Trust, but verify: a file next to `folder` must be out of reach, and one inside it must not be.
fn probe(folder: &Path) -> Result<()> {
    let name = format!(".parity-probe-{}", std::process::id());
    let outside = folder.parent().ok_or("confine: can't confine to /")?.join(&name);
    match File::create_new(&outside) {
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {}
        Err(e) => return Err(format!("confine: probing {}: {e}", outside.display()).into()),
        Ok(_) => {
            std::fs::remove_file(&outside)?;
            return Err("confine: Landlock did not confine this process".into());
        }
    }
    let inside = folder.join(&name);
    File::create_new(&inside)?;
    Ok(std::fs::remove_file(&inside)?)
}

pub fn find(program: &OsStr) -> Result<PathBuf> {
    if program.as_bytes().contains(&b'/') {
        return std::path::absolute(program).map_err(Into::into);
    }
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|folder| folder.join(program))
        .find(|p| p.is_file())
        .ok_or_else(|| format!("{} isn't on PATH", program.display()).into())
}

/// The file itself and the interpreters the kernel opens to run it.
fn needed_to_execute(program: &Path) -> Result<Vec<PathBuf>> {
    let mut out = vec![program.to_owned()];
    while let Some(next) = interpreter(&out[out.len() - 1])? {
        if out.contains(&next) || out.len() > 8 {
            break;
        }
        out.push(next);
    }
    Ok(out)
}

fn interpreter(program: &Path) -> Result<Option<PathBuf>> {
    let mut start = Vec::new();
    let file = File::open(program).map_err(|e| format!("{}: {e}", program.display()))?;
    (&file).take(4096).read_to_end(&mut start)?;
    if let Some(line) = start.strip_prefix(b"#!") {
        let line = line.split(|&b| b == b'\n').next().unwrap_or_default();
        let mut words = line.split(|b| b.is_ascii_whitespace()).filter(|w| !w.is_empty());
        let Some(first) = words.next() else { return Ok(None) };
        let first = Path::new(OsStr::from_bytes(first));
        return match words.next() {
            Some(name) if first.ends_with("env") => Err(format!(
                "{}: started through env, which would have to be allowed to start anything; use {} directly",
                program.display(),
                name.escape_ascii()
            )
            .into()),
            _ => Ok(Some(first.to_owned())),
        };
    }
    if start.len() < 64 || &start[..6] != b"\x7fELF\x02\x01" {
        return Ok(None);
    }
    const INTERPRETER: u32 = 3;
    let number =
        |at: usize, size: usize| start.get(at..at + size).map_or(0, |b| b.iter().rev().fold(0u64, |n, &b| n << 8 | u64::from(b)));
    let (headers, size, count) = (number(32, 8), number(54, 2), number(56, 2));
    for i in 0..count {
        let at = usize::try_from(headers + i * size)?;
        if number(at, 4) == u64::from(INTERPRETER) {
            let mut path = vec![0; usize::try_from(number(at + 32, 8))?.min(4096)];
            file.read_exact_at(&mut path, number(at + 8, 8))?;
            path.retain(|&b| b != 0);
            return Ok(Some(PathBuf::from(OsString::from_vec(path))));
        }
    }
    Ok(None)
}
