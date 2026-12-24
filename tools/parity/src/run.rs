//! One comparison: the same files made twice at the same path, and each program run on them.
//!
//! Both programs work at the same path, one after the other, so that paths in messages, trash info
//! files and states are equal without translation.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::tree::{Side, Tree, unlock};
use crate::{Options, Result};

const LIMIT: Duration = Duration::from_secs(120);

/// A command line in one argument: "path/to/scout --key-script".
pub struct Program(Vec<OsString>);

impl Program {
    pub fn parse(text: &OsStr) -> Result<Self> {
        let words: Vec<OsString> = match text.to_str() {
            Some(text) => text.split_whitespace().map(Into::into).collect(),
            None => vec![text.to_owned()],
        };
        let mut words = words.into_iter();
        let program = crate::confine::find(&words.next().ok_or("an empty program")?)?;
        Ok(Program(std::iter::once(program.into()).chain(words).collect()))
    }
}

pub struct Workspace {
    folder: tempfile::TempDir,
    /// On another file system, for moves that can't be renames.
    other: Option<tempfile::TempDir>,
}

/// What a run left behind.
pub struct Finished {
    pub output: String,
    /// When the program started, in nanoseconds since the epoch.
    pub since: i128,
}

impl Workspace {
    pub fn new() -> Result<Self> {
        let folder = tempfile::Builder::new().prefix("parity-").tempdir()?;
        let memory = Path::new("/dev/shm");
        let is_other = memory.metadata().is_ok_and(|m| folder.path().metadata().is_ok_and(|f| f.dev() != m.dev()));
        let other = if is_other { tempfile::Builder::new().prefix("parity-").tempdir_in(memory).ok() } else { None };
        Ok(Workspace { folder, other })
    }

    /// Where the programs work. Everything they may change is here or in [`Workspace::other`].
    pub fn work(&self) -> PathBuf {
        self.folder.path().join("work")
    }
    pub fn home(&self) -> PathBuf {
        self.work().join("home")
    }
    pub fn trash(&self) -> PathBuf {
        self.home().join(".local/share/Trash")
    }
    pub fn temporary(&self) -> PathBuf {
        self.work().join("tmp")
    }
    pub fn other(&self) -> Option<PathBuf> {
        self.other.as_ref().map(|o| o.path().join("work"))
    }

    pub fn prepare(&self) -> Result<()> {
        // Qt can't create a trash in a data folder that doesn't exist, and every real home has one.
        for folder in [self.home().join(".local/share"), self.temporary()].into_iter().chain(self.other()) {
            fs::create_dir_all(folder)?;
        }
        // scout looks for a terminal and an editor on PATH. These are never run.
        fs::create_dir(self.work().join("bin"))?;
        for name in ["foot", "nvim"] {
            let program = self.work().join("bin").join(name);
            fs::write(&program, "#!/bin/sh\n")?;
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755))?;
        }
        Ok(())
    }

    /// Runs `program` with `arguments` in a scrubbed environment, allowed to write below the workspace only.
    pub fn run(&self, options: &Options, program: &Program, arguments: &[OsString]) -> Result<Finished> {
        let mut command = Command::new(std::env::current_exe()?);
        command.arg("confine");
        for folder in std::iter::once(self.work()).chain(self.other()) {
            command.arg("--write").arg(folder);
        }
        for file in &options.allow_exec {
            command.arg("--exec").arg(file);
        }
        command.arg("--").args(&program.0).args(arguments);

        command.env_clear();
        // No display, session bus or runtime folder: nothing outside can be reached through a socket.
        for name in ["QT_PLUGIN_PATH", "LD_LIBRARY_PATH", "FONTCONFIG_FILE", "LOCALE_ARCHIVE"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        let home = self.home();
        let mut data = OsString::from(self.work().join("share"));
        if let Some(mime) = std::env::var_os("SCOUT_MIME_DIR") {
            data.push(":");
            data.push(mime);
        }
        command
            .env("PATH", self.work().join("bin"))
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("XDG_CACHE_HOME", self.work().join("cache"))
            .env("XDG_DATA_DIRS", data)
            .env("TMPDIR", self.temporary())
            .env("SCOUT_PARITY_ROOT", self.work())
            .envs([
                ("LC_ALL", "C.UTF-8"),
                ("TZ", "UTC"),
                ("TERMINAL", "foot"),
                ("EDITOR", "nvim"),
                ("QT_QPA_PLATFORM", "offscreen"),
            ])
            // Qt orders hash tables differently in every process otherwise.
            .env("QT_HASH_SEED", "0");
        let (output, errors) = (self.folder.path().join("stdout"), self.folder.path().join("stderr"));
        command.current_dir(&home).stdin(Stdio::null()).stdout(fs::File::create(&output)?).stderr(fs::File::create(&errors)?);

        // A file's time may lag behind the clock by a tick.
        let since = SystemTime::now().duration_since(UNIX_EPOCH)? - Duration::from_secs(1);
        let start = Instant::now();
        let mut child = command.spawn()?;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if start.elapsed() > LIMIT {
                child.kill()?;
                child.wait()?;
                return Err(format!("{} didn't finish in {} s", program.0[0].display(), LIMIT.as_secs()).into());
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        if !status.success() {
            let errors = String::from_utf8_lossy(&fs::read(&errors)?).into_owned();
            let end: Vec<&str> = errors.lines().rev().take(5).collect();
            let how = status.signal().map_or_else(|| status.to_string(), |s| format!("signal {s}"));
            let end: Vec<&str> = end.into_iter().rev().collect();
            return Err(format!("{} failed ({how}): {}", program.0[0].display(), end.join(" | ")).into());
        }
        let output = String::from_utf8(fs::read(&output)?).map_err(|_| "the program printed something other than UTF-8")?;
        Ok(Finished { output, since: i128::try_from(since.as_nanos())? })
    }

    /// Moves what the last run left out of the way, so the next one starts at the same path.
    pub fn set_aside(&self, name: &str) -> Result<()> {
        for work in std::iter::once(self.work()).chain(self.other()) {
            fs::rename(&work, work.with_file_name(name))?;
        }
        Ok(())
    }

    /// The differences between the folders `below` two runs that were set aside.
    pub fn differences(&self, (a, since_a): (&str, i128), (b, since_b): (&str, i128), below: &str) -> Result<Vec<String>> {
        let side = |root: PathBuf, since: i128| -> Result<Side> {
            let modes = unlock(&root)?;
            Ok(Side { tree: Tree::read(&root)?.with_modes(&modes), since: Some(since) })
        };
        let mut out = Vec::new();
        for (label, work) in [("", Some(self.work().join(below))), ("on the other file system, ", self.other())] {
            let Some(work) = work else { continue };
            let rebase = |name: &str| -> PathBuf {
                if label.is_empty() { self.folder.path().join(name).join(below) } else { work.with_file_name(name) }
            };
            for name in [a, b] {
                crate::trash::number_names(&rebase(name).join(".local/share/Trash"))?;
            }
            let found = crate::tree::compare(&side(rebase(a), since_a)?, &side(rebase(b), since_b)?);
            out.extend(found.into_iter().map(|d| format!("{label}{d}")));
        }
        Ok(out)
    }

    /// Leaves both folders in place and says where they are.
    pub fn keep(&mut self) {
        for folder in std::iter::once(&mut self.folder).chain(&mut self.other) {
            folder.disable_cleanup(true);
            println!("  kept: {}", folder.path().display());
        }
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        // A folder without permissions can't be emptied.
        for folder in std::iter::once(&self.folder).chain(&self.other) {
            if let Err(e) = unlock(folder.path()) {
                eprintln!("parity: {} may be left behind: {e}", folder.path().display());
            }
        }
    }
}

pub struct Report {
    /// What the comparison covered, so that one in which nothing happened can be told from a match.
    pub covered: String,
    /// Program A's answers, one per line, if asked for.
    pub answers: Vec<String>,
    pub differences: Vec<String>,
}

/// Runs `check` on every input, several at a time, and prints the reports in order.
pub fn all<T: Sync>(inputs: &[(String, T)], check: impl Fn(&T) -> Result<Report> + Sync) -> Result<bool> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let reports: Vec<_> = inputs.iter().map(|_| std::sync::OnceLock::new()).collect();
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get() / 2).clamp(1, 8);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                while let Some(i) = Some(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)).filter(|&i| i < inputs.len()) {
                    let _ = reports[i].set(check(&inputs[i].1).map_err(|e| e.to_string()));
                }
            });
        }
    });
    let (mut same, mut broken) = (0, 0);
    for ((name, _), report) in inputs.iter().zip(&reports) {
        if let Some(Ok(report)) = report.get() {
            for answer in &report.answers {
                println!("  {answer}");
            }
        }
        match report.get() {
            Some(Ok(report)) if report.differences.is_empty() => {
                println!("same: {name} ({})", report.covered);
                same += 1;
            }
            Some(Ok(report)) => println!("DIFFERENT: {name}\n  {}", report.differences.join("\n  ")),
            Some(Err(e)) => {
                println!("BROKEN: {name}: {e}");
                broken += 1;
            }
            None => return Err("a worker died".into()),
        }
    }
    println!("{same} of {} the same", inputs.len());
    if inputs.is_empty() || broken > 0 { Err(format!("{broken} could not be compared").into()) } else { Ok(same == inputs.len()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_workspace_with_locked_folders_is_removed() {
        let workspace = Workspace::new().unwrap();
        workspace.prepare().unwrap();
        let locked = workspace.work().join("locked");
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("file"), "x").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();
        let folder = workspace.folder.path().to_owned();
        drop(workspace);
        assert!(!folder.exists());
    }
}
