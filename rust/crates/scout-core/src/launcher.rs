//! Every program scout starts goes through here, so tests can watch without starting any.
//! Qt source: launcher.cpp.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, PoisonError, RwLock, mpsc};

use rustix::fs::{Access, Mode, OFlags, access};
use rustix::io::Errno;
use rustix::process::{Resource, Rlimit, getrlimit};

use crate::clipboard::file_url;

const OUTPUT_LIMIT: u64 = 1024 * 1024;

/// Starts a program that outlives scout. It keeps scout's output, so its messages end up in the same
/// terminal or journal. `activation_token` is for that program only, and lets its window take the focus.
pub fn start_detached(
    program: &OsString,
    arguments: &[OsString],
    folder: &Path,
    activation_token: Option<&str>,
) -> io::Result<()> {
    let launch = Launch {
        program: program.clone(),
        arguments: arguments.to_vec(),
        folder: folder.to_owned(),
        activation_token: activation_token.map(str::to_owned),
        awaited: false,
    };
    if allowed(&launch) { spawn_detached(&launch) } else { Ok(()) }
}

/// Hands a file to the desktop's default handler. The filter sees the program "open-url" with the URL.
pub fn open_url(path: &Path, activation_token: Option<&str>) -> io::Result<()> {
    let mut launch = Launch {
        program: "open-url".into(),
        arguments: vec![file_url(path).into()],
        folder: PathBuf::new(),
        activation_token: activation_token.map(str::to_owned),
        awaited: false,
    };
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
    // Any other entry depends on the folder being browsed, whose programs nobody asked for.
    folders.filter(|folder| folder.is_absolute()).map(|folder| folder.join(program)).find(runs)
}

enum StartError {
    NotOnPath,
    Folder(io::Error),
    Program(io::Error),
}

impl From<StartError> for io::Error {
    fn from(error: StartError) -> Self {
        match error {
            StartError::NotOnPath => Errno::NOENT.into(),
            StartError::Folder(error) | StartError::Program(error) => error,
        }
    }
}

fn program_file(launch: &Launch) -> Result<PathBuf, StartError> {
    if launch.program.as_bytes().contains(&b'/') {
        return Ok(PathBuf::from(&launch.program));
    }
    find_executable(&launch.program, std::env::var_os("PATH").as_deref()).ok_or(StartError::NotOnPath)
}

/// Starts `program` after `prepare` has set up its output and what else is special about it.
fn spawn(program: PathBuf, launch: &Launch, prepare: impl FnOnce(&mut Command)) -> Result<Child, StartError> {
    let mut command = Command::new(&program);
    command.args(&launch.arguments).stdin(Stdio::null());
    if !launch.folder.as_os_str().is_empty() {
        // Tells a bad folder from a bad program, which a failed start alone doesn't.
        let folder = launch.folder.join(".");
        rustix::fs::open(&folder, OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())
            .map_err(|e| StartError::Folder(e.into()))?;
        command.current_dir(&launch.folder);
    }
    if let Some(token) = &launch.activation_token {
        command.env("XDG_ACTIVATION_TOKEN", token);
    }
    prepare(&mut command);
    child::never_guess_a_shell(&mut command, &program);
    command.spawn().map_err(StartError::Program)
}

fn spawn_detached(launch: &Launch) -> io::Result<()> {
    let mut between = spawn(program_file(launch)?, launch, child::leave_scout_for_good)?;
    // The child in between ends at once. With SIGCHLD ignored the kernel has already reaped it.
    match between.wait() {
        Err(error) if error.raw_os_error() != Some(Errno::CHILD.raw_os_error()) => Err(error),
        _ => Ok(()),
    }
}

static FILE_LIMIT: OnceLock<Rlimit> = OnceLock::new();

/// For `main` to call before anything else: while there is one thread, before it raises the limit on
/// open files, and before anything handles SIGCHLD or starts a program.
///
/// Records that limit, so programs start with the one scout got: some break with a high one, those
/// that use select() for example. And undoes an ignored SIGCHLD, which whoever started scout may have
/// left: the kernel would throw exit statuses away, and waiting for any program would fail.
pub fn prepare_process() -> io::Result<()> {
    FILE_LIMIT.get_or_init(|| getrlimit(Resource::Nofile));
    child::keep_exit_statuses()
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

/// Counts a program as running until it is dropped, by a panic too.
struct Running;

impl Running {
    fn start() -> Self {
        RUNNING.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Runs a program with no shell, in a session of its own and writing to files, so it carries on when
/// scout quits. `done` is called from another thread, and never if scout quits first.
pub fn run(program: &OsString, arguments: &[OsString], folder: &Path, done: impl FnOnce(RunResult) + Send + 'static) {
    let launch = Launch {
        program: program.clone(),
        arguments: arguments.to_vec(),
        folder: folder.to_owned(),
        activation_token: None,
        awaited: true,
    };
    if !allowed(&launch) {
        return;
    }
    let running = Running::start();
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
        drop(running);
        done(result);
    };
    if let Err(mpsc::SendError(work)) = work.send(Box::new(finish)) {
        work();
    }
}

fn run_to_the_end(launch: &Launch) -> Result<RunResult, String> {
    let no_file = |_| "could not create a temporary file for the output".to_owned();
    let explain = |error: StartError| match error {
        StartError::NotOnPath => format!("{} isn't on scout's PATH", crate::display_name(&launch.program)),
        StartError::Folder(error) => format!("Child process set up failed: chdir: {}", crate::os_message(&error)),
        StartError::Program(error) => format!("Child process set up failed: execve: {}", crate::os_message(&error)),
    };
    let program = program_file(launch).map_err(explain)?;
    let out = tempfile::tempfile().map_err(no_file)?;
    let err = tempfile::tempfile().map_err(no_file)?;
    let (its_out, its_err) = (out.try_clone().map_err(no_file)?, err.try_clone().map_err(no_file)?);
    let mut process = spawn(program, launch, |command| {
        child::start_a_session(command.stdout(its_out).stderr(its_err));
    })
    .map_err(explain)?;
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
    let filled = fill(&mut bytes, |rest, filled| file.read_at(rest, start + filled as u64))?;
    bytes.truncate(filled);
    Ok((bytes, start > 0))
}

/// Reads until the buffer is full or nothing is left, and says how much there was.
/// `read` gets what is still empty and how much is filled.
fn fill(bytes: &mut [u8], mut read: impl FnMut(&mut [u8], usize) -> io::Result<usize>) -> io::Result<usize> {
    let mut filled = 0;
    while filled < bytes.len() {
        match read(&mut bytes[filled..], filled) {
            Ok(0) => break,
            Ok(more) => filled += more,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

pub fn running_count() -> usize {
    RUNNING.load(Ordering::SeqCst)
}

/// What a new process does between fork and exec. Another thread may have held any lock at the
/// moment of the fork, the allocator's included, and here nobody is left to release it. So these
/// functions make system calls and nothing else.
#[allow(unsafe_code)]
mod child {
    use std::collections::BTreeMap;
    use std::ffi::{CString, OsString};
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::Command;

    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

    /// The highest signal Linux has.
    const LAST_SIGNAL: libc::c_int = 64;

    /// Keeps the program clear of scout's terminal, of files scout has open, and of what scout
    /// changed for itself: ignored and blocked signals and the limit on open files.
    pub fn start_a_session(command: &mut Command) {
        let limit = super::FILE_LIMIT.get().copied();
        // SAFETY: `become_a_program` and what it calls allocate nothing and take no locks.
        unsafe { command.pre_exec(move || become_a_program(limit)) };
    }

    /// Also makes it a grandchild, which init adopts and reaps.
    pub fn leave_scout_for_good(command: &mut Command) {
        let limit = super::FILE_LIMIT.get().copied();
        // SAFETY: as above, and `fork_again` is a system call or two.
        unsafe { command.pre_exec(move || become_a_program(limit).and_then(|()| fork_again())) };
    }

    /// The C library's exec, which `Command` uses, hands a file the kernel can't run to /bin/sh. The kernel's
    /// own call says so instead. Call it last, since nothing added later would run.
    pub fn never_guess_a_shell(command: &mut Command, program: &Path) {
        let words = std::iter::once(program.as_os_str()).chain(command.get_args());
        // With a NUL inside, `Command` refuses to start it anyway.
        let Ok(words) = words.map(|word| CString::new(word.as_bytes())).collect::<Result<Vec<_>, _>>() else { return };
        let changed = command.get_envs().next().is_some();
        let environment = changed.then(|| {
            let mut all: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
            for (name, value) in command.get_envs() {
                match value {
                    Some(value) => all.insert(name.to_owned(), value.to_owned()),
                    None => all.remove(name),
                };
            }
            let entries = all.into_iter().map(|(name, value)| [name.as_bytes(), b"=", value.as_bytes()].concat());
            Strings::new(entries.filter_map(|entry| CString::new(entry).ok()).collect())
        });
        let words = Strings::new(words);
        let exec = move || {
            // SAFETY: both lists end with a null and live as long as this closure, and `environ` is the C
            // library's own list. execve is a system call, and returns only if it failed.
            unsafe {
                let environment = environment.as_ref().map_or(libc::environ.cast_const().cast(), Strings::list);
                libc::execve(*words.list(), words.list(), environment);
            }
            Err(io::Error::last_os_error())
        };
        // SAFETY: `exec` allocates nothing and takes no locks.
        unsafe { command.pre_exec(exec) };
    }

    /// Strings as C wants a list of them.
    struct Strings {
        pointers: Vec<*const libc::c_char>,
        _owned: Vec<CString>,
    }

    impl Strings {
        fn new(owned: Vec<CString>) -> Self {
            let pointers = owned.iter().map(|s| s.as_ptr()).chain([std::ptr::null()]).collect();
            Self { pointers, _owned: owned }
        }

        fn list(&self) -> *const *const libc::c_char {
            self.pointers.as_ptr()
        }
    }

    // SAFETY: the pointers lead into `_owned`, which nobody changes.
    unsafe impl Send for Strings {}
    // SAFETY: as above.
    unsafe impl Sync for Strings {}

    pub fn keep_exit_statuses() -> io::Result<()> {
        // SAFETY: all zeros stands for the default action with no flags, so without SA_NOCLDWAIT too,
        // and the structure outlives the call.
        let failed = unsafe {
            let default: libc::sigaction = std::mem::zeroed();
            libc::sigaction(libc::SIGCHLD, &default, std::ptr::null_mut()) != 0
        };
        if failed { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    fn become_a_program(limit: Option<Rlimit>) -> io::Result<()> {
        rustix::process::setsid()?;
        reset_signals()?;
        if let Some(limit) = limit {
            let now = getrlimit(Resource::Nofile);
            // Only a hard limit above the present one would be refused.
            let current = limit.current.map_or(now.maximum, |soft| Some(now.maximum.map_or(soft, |hard| soft.min(hard))));
            setrlimit(Resource::Nofile, Rlimit { current, maximum: now.maximum })?;
        }
        // SAFETY: close_range takes no pointers. With this flag files stay open until exec, so
        // the pipe that reports a failed exec keeps working.
        let closed = unsafe { libc::syscall(libc::SYS_close_range, 3, libc::c_uint::MAX, libc::CLOSE_RANGE_CLOEXEC) };
        if closed == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    fn reset_signals() -> io::Result<()> {
        // SAFETY: both structures may be all zeros, which stands for the default action and an empty
        // set, and they outlive the calls. sigaction and sigprocmask are async-signal-safe.
        unsafe {
            let default: libc::sigaction = std::mem::zeroed();
            for signal in 1..=LAST_SIGNAL {
                // Refused for SIGKILL, SIGSTOP and the two the C library keeps, which nobody can change.
                libc::sigaction(signal, &default, std::ptr::null_mut());
            }
            let none: libc::sigset_t = std::mem::zeroed();
            if libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    /// fork() without the C library, which would run every library's atfork handlers and take the
    /// allocator's locks, and those may be held for ever here.
    fn fork_again() -> io::Result<()> {
        let nothing: libc::c_long = 0;
        // SAFETY: with SIGCHLD alone and no stack this is a plain fork: the new process has its own
        // copy of all memory. It returns into exec, and in between needs nothing the C library
        // would have updated. The old process leaves without running any of scout's exit handlers.
        match unsafe { libc::syscall(libc::SYS_clone, libc::c_long::from(libc::SIGCHLD), nothing, nothing, nothing, nothing) } {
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
    /// XDG_ACTIVATION_TOKEN for this program. Never set for `run`.
    pub activation_token: Option<String>,
    /// [`run`] started it, and waits for it to end.
    pub awaited: bool,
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

/// How many lines a card holds.
const CARD_LINES: usize = 6;

/// The end of a failed program's output, fit for a card: no escape codes or control characters, the last
/// six lines that say something, long ones cut. Never empty. Qt source: FailureCard in overlays.cpp.
pub fn readable_tail(output: &[u8]) -> Vec<String> {
    let text = without_escapes(&String::from_utf8_lossy(output));
    let mut lines: Vec<String> = readable(text.rsplit(['\r', '\n'])).map(|(line, _)| line).take(CARD_LINES).collect();
    lines.reverse();
    if lines.is_empty() {
        lines.push("It printed no error message.".into());
    }
    lines
}

/// The start of a list, made fit for a card in the same way, and whether anything of it was left out.
pub fn readable_start(list: &[&str]) -> (Vec<String>, bool) {
    let list: Vec<String> = list.iter().map(|line| without_escapes(line)).collect();
    let mut lines: Vec<_> = readable(list.iter().flat_map(|line| line.split(['\r', '\n']))).collect();
    let cut = lines.len() > CARD_LINES || lines.iter().any(|(_, cut)| *cut);
    lines.truncate(CARD_LINES);
    (lines.into_iter().map(|(line, _)| line).collect(), cut)
}

/// All of a list, with nothing left out or shortened.
pub fn readable_whole(list: &[&str]) -> Vec<String> {
    let list = list.iter().map(|line| without_escapes(line).replace(|c: char| c.is_ascii_control(), " "));
    list.collect()
}

/// The lines that say something, and whether each was cut.
fn readable<'a>(lines: impl Iterator<Item = &'a str>) -> impl Iterator<Item = (String, bool)> {
    lines.filter_map(|line| {
        let line = line.replace(|c: char| c.is_ascii_control(), " ");
        let short = cut_start(line.trim());
        let cut = short.len() != line.trim().len();
        (!short.is_empty()).then_some((short, cut))
    })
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
        // Cargo runs tests in the crate's folder, which an empty or relative entry would search.
        for name in ["dir", "Cargo.toml", "", "missing"] {
            assert_eq!(find(name), None, "{name}");
        }
    }

    #[test]
    fn relative_entries_in_the_path_are_ignored() {
        use std::os::unix::fs::PermissionsExt;
        // Under the folder the tests run in, so a relative entry can lead there.
        let here = tempfile::tempdir_in(".").unwrap();
        let tool = here.path().join("tool");
        std::fs::write(&tool, "").unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        let folder = PathBuf::from(here.path().file_name().unwrap());
        assert!(folder.join("tool").exists());
        for entry in [folder.clone(), Path::new(".").join(&folder), Path::new("src/..").join(&folder)] {
            assert_eq!(find_executable("tool".as_ref(), Some(entry.as_os_str())), None, "{entry:?}");
        }
        let absolute = folder.canonicalize().unwrap();
        assert_eq!(find_executable("tool".as_ref(), Some(absolute.as_os_str())), Some(absolute.join("tool")));
    }

    /// The standard library empties the mask as well, but before this and not as a promise.
    #[test]
    #[allow(unsafe_code)]
    fn a_new_program_has_no_blocked_or_ignored_signals() {
        use std::os::unix::process::CommandExt;
        // Without a shell in between, since some ignore signals themselves.
        let mut command = Command::new("grep");
        command.args(["^Sig[BI]", "/proc/self/status"]);
        // SAFETY: these calls are async-signal-safe, and the set outlives them.
        unsafe {
            command.pre_exec(|| {
                // Whoever started the tests may have ignored or blocked some, as a script does for what it runs in the
                // background. SIGKILL and SIGSTOP refuse this.
                for signal in 1..=libc::SIGRTMAX() {
                    libc::signal(signal, libc::SIG_DFL);
                }
                let mut set: libc::sigset_t = std::mem::zeroed();
                libc::sigprocmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
                libc::sigaddset(&mut set, libc::SIGUSR1);
                libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
                libc::signal(libc::SIGUSR2, libc::SIG_IGN);
                Ok(())
            });
        }
        let ask = |command: &mut Command| String::from_utf8(command.output().unwrap().stdout).unwrap();
        assert_eq!(ask(&mut command), "SigBlk:\t0000000000000200\nSigIgn:\t0000000000000800\n");
        child::start_a_session(&mut command);
        assert_eq!(ask(&mut command), "SigBlk:\t0000000000000000\nSigIgn:\t0000000000000000\n");
    }

    #[test]
    fn a_panic_ends_the_count() {
        let panics = std::thread::spawn(|| {
            let _running = Running::start();
            assert_eq!(running_count(), 1);
            panic!("expected by this test");
        });
        assert!(panics.join().is_err());
        assert_eq!(running_count(), 0);
    }

    #[test]
    fn interrupted_reads_are_tried_again() {
        let mut answers = vec![Ok(2), Err(io::ErrorKind::Interrupted), Ok(1), Ok(0)].into_iter();
        let mut asked = Vec::new();
        let filled = fill(&mut [0; 5], |rest, filled| {
            asked.push((rest.len(), filled));
            answers.next().unwrap().map_err(io::Error::from)
        });
        assert_eq!((filled.unwrap(), asked), (3, vec![(5, 0), (3, 2), (3, 2), (2, 3)]));
        assert!(fill(&mut [0; 5], |_, _| Err(io::ErrorKind::PermissionDenied.into())).is_err());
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
