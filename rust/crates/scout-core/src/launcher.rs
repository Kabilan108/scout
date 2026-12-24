//! Every program scout starts goes through here, so tests can watch without starting any.
//! Owner: C4. Qt source: launcher.cpp.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, PoisonError, RwLock, mpsc};

use rustix::fs::{Access, access};
use rustix::io::Errno;

use crate::clipboard::file_url;

const OUTPUT_LIMIT: u64 = 1024 * 1024;

/// Starts a program that outlives scout.
pub fn start_detached(program: &OsString, arguments: &[OsString], folder: &Path) -> io::Result<()> {
    let launch = Launch { program: program.clone(), arguments: arguments.to_vec(), folder: folder.to_owned() };
    if allowed(&launch) { spawn_detached(&launch) } else { Ok(()) }
}

/// Hands a file to the desktop's default handler. The filter sees the program "open-url" with the URL.
pub fn open_url(path: &Path) -> io::Result<()> {
    let url = OsString::from(file_url(path));
    let mut launch = Launch { program: "open-url".into(), arguments: vec![url], folder: PathBuf::new() };
    if !allowed(&launch) {
        return Ok(());
    }
    let path = std::env::var_os("PATH");
    let opener = opener(&desktop(|name| std::env::var(name).ok()), |name| find_executable(name.as_ref(), path.as_deref()));
    let Some((program, first)) = opener else {
        return Err(io::Error::new(io::ErrorKind::NotFound, "xdg-open isn't on scout's PATH"));
    };
    launch.program = program.into();
    launch.arguments.splice(0..0, first.map(OsString::from));
    spawn_detached(&launch)
}

/// The running desktop, for systems without xdg-open.
fn desktop(variable: impl Fn(&str) -> Option<String>) -> String {
    let set = |name: &str| variable(name).filter(|v| !v.is_empty());
    let session = || set("DESKTOP_SESSION").and_then(|s| s.rsplit('/').next().map(str::to_uppercase));
    set("XDG_CURRENT_DESKTOP")
        .map(|d| d.to_uppercase())
        .or_else(|| set("KDE_FULL_SESSION").map(|_| "KDE".into()))
        .or_else(|| set("GNOME_DESKTOP_SESSION_ID").map(|_| "GNOME".into()))
        .or_else(session)
        .unwrap_or_default()
}

/// The program that opens documents, and an argument that goes before the URL.
fn opener(desktop: &str, find: impl Fn(&str) -> Option<PathBuf>) -> Option<(PathBuf, Option<&'static str>)> {
    let own: &[(&str, Option<&'static str>)] = match desktop {
        "KDE" => &[("kde-open5", None), ("kfmclient", Some("exec"))],
        "GNOME" => &[("gnome-open", None)],
        _ => &[],
    };
    let browsers = ["google-chrome", "firefox", "mozilla", "opera"].map(|b| (b, None));
    let mut candidates = std::iter::once(&("xdg-open", None)).chain(own).chain(&browsers);
    candidates.find_map(|&(name, first)| Some((find(name)?, first)))
}

/// Where a program is: `path` is $PATH, and a name from the root is taken as it is.
pub fn find_executable(program: &OsStr, path: Option<&OsStr>) -> Option<PathBuf> {
    let runs = |file: &PathBuf| file.is_file() && access(file, Access::EXEC_OK).is_ok();
    if Path::new(program).is_absolute() {
        return Some(PathBuf::from(program)).filter(runs);
    }
    if program.is_empty() {
        return None;
    }
    let folders = std::env::split_paths(path.unwrap_or(OsStr::new("/bin:/usr/bin")));
    // An empty entry would mean the folder being browsed, whose programs nobody asked for.
    folders.filter(|folder| !folder.as_os_str().is_empty()).map(|folder| folder.join(program)).find(runs)
}

/// The launch as a command that shares neither files nor a terminal with scout.
fn command(launch: &Launch) -> io::Result<Command> {
    let program = if launch.program.as_bytes().contains(&b'/') {
        PathBuf::from(&launch.program)
    } else {
        find_executable(&launch.program, std::env::var_os("PATH").as_deref()).ok_or(Errno::NOENT)?
    };
    let mut command = Command::new(program);
    command.args(&launch.arguments).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if !launch.folder.as_os_str().is_empty() {
        command.current_dir(&launch.folder);
    }
    Ok(command)
}

fn spawn_detached(launch: &Launch) -> io::Result<()> {
    let mut command = command(launch)?;
    child::leave_scout_for_good(&mut command);
    // What is waited for is the child in between, which ends at once.
    command.spawn()?.wait()?;
    Ok(())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunResult {
    pub started: bool,
    pub crashed: bool,
    /// Or the signal's number, when it crashed.
    pub exit_code: i32,
    /// The last megabyte, as for `err`.
    pub out: Vec<u8>,
    pub out_truncated: bool,
    /// Or why it could not start.
    pub err: Vec<u8>,
}

static RUNNING: AtomicUsize = AtomicUsize::new(0);

/// Runs a program with no shell, in a session of its own and writing to files, so it carries on when
/// scout quits. `done` is called from another thread, and never if scout quits first.
pub fn run(program: &OsString, arguments: &[OsString], folder: &Path, done: impl FnOnce(RunResult) + Send + 'static) {
    let launch = Launch { program: program.clone(), arguments: arguments.to_vec(), folder: folder.to_owned() };
    if !allowed(&launch) {
        return;
    }
    RUNNING.fetch_add(1, Ordering::SeqCst);
    // The work is sent once the thread is there, so without one `done` can still say why.
    let (work, next) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
    let thread = std::thread::Builder::new().name("scout-run".into()).spawn(move || {
        if let Ok(work) = next.recv() {
            work();
        }
    });
    let failure = thread.err().map(|e| format!("could not start a thread: {}", crate::os_message(&e)));
    let finish = move || {
        let result = failure
            .map_or_else(|| run_to_the_end(&launch), Err)
            .unwrap_or_else(|why| RunResult { err: why.into_bytes(), ..RunResult::default() });
        RUNNING.fetch_sub(1, Ordering::SeqCst);
        done(result);
    };
    if let Err(mpsc::SendError(work)) = work.send(Box::new(finish)) {
        work();
    }
}

fn run_to_the_end(launch: &Launch) -> Result<RunResult, String> {
    let no_file = |_| "could not create a temporary file for the output".to_owned();
    let setup_failed = |error: io::Error| {
        let folder = launch.folder.as_os_str();
        let step = if folder.is_empty() || access(folder, Access::EXEC_OK).is_ok() { "execve" } else { "chdir" };
        format!("Child process set up failed: {step}: {}", crate::os_message(&error))
    };
    let mut command = command(launch).map_err(|_| format!("{} isn't on scout's PATH", crate::display_name(&launch.program)))?;
    let out = tempfile::tempfile().map_err(no_file)?;
    let err = tempfile::tempfile().map_err(no_file)?;
    command.stdout(out.try_clone().map_err(no_file)?).stderr(err.try_clone().map_err(no_file)?);
    child::start_a_session(&mut command);
    let mut process = command.spawn().map_err(setup_failed)?;
    let status = process.wait().map_err(|e| crate::os_message(&e))?;
    let (out, out_truncated) = tail(&out).map_err(|e| crate::os_message(&e))?;
    let (err, _) = tail(&err).map_err(|e| crate::os_message(&e))?;
    Ok(RunResult {
        started: true,
        crashed: status.signal().is_some(),
        exit_code: status.code().or(status.signal()).unwrap_or_default(),
        out,
        out_truncated,
        err,
    })
}

/// The last megabyte, and whether there was more. Leaves the file's position alone, because
/// programs the finished one started may still be writing there.
fn tail(file: &File) -> io::Result<(Vec<u8>, bool)> {
    let size = file.metadata()?.len();
    let start = size.saturating_sub(OUTPUT_LIMIT);
    let mut bytes = vec![0; usize::try_from(size - start).unwrap_or_default()];
    let mut filled = 0;
    while filled < bytes.len() {
        match file.read_at(&mut bytes[filled..], start + filled as u64)? {
            0 => break,
            read => filled += read,
        }
    }
    bytes.truncate(filled);
    Ok((bytes, start > 0))
}

pub fn running_count() -> usize {
    RUNNING.load(Ordering::SeqCst)
}

/// What a new process does between fork and exec, where only async-signal-safe calls are allowed:
/// another thread may have held any lock, the allocator's included, at the moment of the fork.
#[allow(unsafe_code)]
mod child {
    use std::io;
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    /// Keeps the program clear of scout's terminal and of any file scout has open.
    pub fn start_a_session(command: &mut Command) {
        // SAFETY: `become_session` makes plain system calls and neither allocates nor locks.
        unsafe { command.pre_exec(become_session) };
    }

    /// Also makes it a grandchild, which init adopts and reaps.
    pub fn leave_scout_for_good(command: &mut Command) {
        // SAFETY: as above, and the same goes for `fork_again`.
        unsafe { command.pre_exec(|| become_session().and_then(|()| fork_again())) };
    }

    fn become_session() -> io::Result<()> {
        rustix::process::setsid()?;
        // SAFETY: close_range takes no pointers. With this flag files stay open until exec, so
        // the pipe that reports a failed exec keeps working.
        let closed = unsafe { libc::syscall(libc::SYS_close_range, 3, libc::c_uint::MAX, libc::CLOSE_RANGE_CLOEXEC) };
        if closed == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    fn fork_again() -> io::Result<()> {
        // SAFETY: this process has one thread. The new one goes on to exec, the old one leaves
        // without running any of scout's exit handlers.
        match unsafe { libc::fork() } {
            -1 => Err(io::Error::last_os_error()),
            0 => Ok(()),
            _ => unsafe { libc::_exit(0) },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    pub program: OsString,
    pub arguments: Vec<OsString>,
    pub folder: PathBuf,
}

type Filter = Arc<dyn Fn(&Launch) -> bool + Send + Sync>;

static FILTER: RwLock<Option<Filter>> = RwLock::new(None);

/// Sees every launch first. Returning false keeps the program from starting: detached launches then
/// report success, and `run` never calls `done`.
/// The integration and app tests install one, so none of them opens a real program.
pub fn set_filter(filter: impl Fn(&Launch) -> bool + Send + Sync + 'static) {
    replace_filter(Some(Arc::new(filter)));
}

pub fn clear_filter() {
    replace_filter(None);
}

fn replace_filter(filter: Option<Filter>) {
    let old = std::mem::replace(&mut *FILTER.write().unwrap_or_else(PoisonError::into_inner), filter);
    // Dropped with the lock free, since a filter may own anything.
    drop(old);
}

fn allowed(launch: &Launch) -> bool {
    // Called with the lock free, so a filter may launch or replace itself.
    let filter = FILTER.read().unwrap_or_else(PoisonError::into_inner).clone();
    filter.is_none_or(|filter| filter(launch))
}

/// The end of a failed program's output, fit for a card: no escape codes or control characters, the last
/// six lines that say something, long ones cut. Never empty. Qt source: FailureCard in overlays.cpp.
pub fn readable_tail(output: &[u8]) -> Vec<String> {
    const LINES: usize = 6;
    let text = without_escapes(&String::from_utf8_lossy(output));
    let mut lines: Vec<String> = text
        .rsplit(['\r', '\n'])
        .filter_map(|line| {
            let line = line.replace(|c: char| c.is_ascii_control(), " ");
            let line = cut_start(line.trim());
            (!line.is_empty()).then_some(line)
        })
        .take(LINES)
        .collect();
    lines.reverse();
    if lines.is_empty() {
        lines.push("It printed no error message.".into());
    }
    lines
}

/// Keeps the end, which says what went wrong. Counts UTF-16 units.
fn cut_start(line: &str) -> String {
    const LENGTH: usize = 400;
    let mut length = 0;
    let start = line.char_indices().rev().find(|(_, c)| {
        length += c.len_utf16();
        length > LENGTH
    });
    match start {
        Some((at, c)) => format!("…{}", &line[at + c.len_utf8()..]),
        None => line.to_owned(),
    }
}

/// Without colors, cursor movements, titles and links. An escape that is none of these stays.
fn without_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('\x1b') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let length = escape_length(rest).unwrap_or_else(|| {
            out.push('\x1b');
            1
        });
        rest = &rest[length..];
    }
    out + rest
}

fn escape_length(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let skip = |from: usize, belongs: &dyn Fn(u8) -> bool| from + bytes[from..].iter().take_while(|&&b| belongs(b)).count();
    match bytes.get(1)? {
        b'[' => {
            let end = skip(skip(2, &|b| b.is_ascii_digit() || b";?".contains(&b)), &|b| (b' '..=b'/').contains(&b));
            bytes.get(end).filter(|b| (b'@'..=b'~').contains(b)).map(|_| end + 1)
        }
        b']' => {
            let end = skip(2, &|b| !b"\x07\x1b\r\n".contains(&b));
            let closing = if bytes[end..].starts_with(b"\x07") {
                1
            } else if bytes[end..].starts_with(b"\x1b\\") {
                2
            } else {
                0
            };
            Some(end + closing)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn documents_open_with_xdg_open_or_the_desktops_own_program() {
        let pick = |desktop: &str, installed: &[&str]| {
            let found = opener(desktop, |name| installed.contains(&name).then(|| PathBuf::from(name)));
            found.map(|(program, first)| (program.to_str().unwrap().to_owned(), first))
        };
        let all = ["firefox", "kfmclient", "gnome-open", "xdg-open"];
        assert_eq!(pick("KDE", &all), Some(("xdg-open".into(), None)));
        assert_eq!(pick("KDE", &all[..3]), Some(("kfmclient".into(), Some("exec"))));
        assert_eq!(pick("GNOME", &all[..3]), Some(("gnome-open".into(), None)));
        assert_eq!(pick("NIRI", &all[..3]), Some(("firefox".into(), None)));
        assert_eq!(pick("NIRI", &[]), None);
    }

    #[test]
    fn the_desktop_is_named_by_the_environment() {
        let ask =
            |set: &[(&str, &str)]| desktop(|name| set.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).to_owned()));
        assert_eq!(ask(&[("XDG_CURRENT_DESKTOP", "kde"), ("DESKTOP_SESSION", "gnome")]), "KDE");
        assert_eq!(ask(&[("KDE_FULL_SESSION", "true")]), "KDE");
        assert_eq!(ask(&[("GNOME_DESKTOP_SESSION_ID", "x")]), "GNOME");
        assert_eq!(ask(&[("DESKTOP_SESSION", "/usr/share/xsessions/gnome")]), "GNOME");
        assert_eq!(ask(&[]), "");
    }

    #[test]
    fn programs_are_found_on_the_path_and_never_in_the_open_folder() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        for (name, mode) in [("a/tool", 0o644), ("b/tool", 0o755), ("b/dir/x", 0o755)] {
            let file = root.path().join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, "").unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        let path = std::env::join_paths(["a", "", "b"].map(|f| if f.is_empty() { PathBuf::new() } else { root.path().join(f) }));
        let path = path.unwrap();
        let find = |name: &str| find_executable(name.as_ref(), Some(&path));
        let tool = root.path().join("b/tool");
        assert_eq!(find("tool"), Some(tool.clone()));
        assert_eq!(find(tool.to_str().unwrap()), Some(tool));
        assert_eq!(find(root.path().join("a/tool").to_str().unwrap()), None);
        // Cargo runs tests in the crate's folder, which an empty entry would search.
        for name in ["dir", "Cargo.toml", "", "missing"] {
            assert_eq!(find(name), None, "{name}");
        }
    }

    #[test]
    fn a_failure_keeps_its_last_words() {
        let output = b"unrelated\nstep 1\nstep 2\nstep 3\nstep 4\nstep 5\nstep 6\n\x1b[31mno route\x1b[0m\n";
        assert_eq!(readable_tail(output), ["step 2", "step 3", "step 4", "step 5", "step 6", "no route"]);
        let long = format!("odd \x1b]name\n{} permission denied", "x".repeat(500));
        let lines = readable_tail(long.as_bytes());
        assert_eq!(lines.len(), 2);
        assert!(lines[1].ends_with("x permission denied"));
        assert_eq!(readable_tail(b"caf\xe9\n"), ["caf\u{fffd}"]);
    }
}
