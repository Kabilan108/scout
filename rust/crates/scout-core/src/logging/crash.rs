//! Signal handlers. The only unsafe code in logging.
#![allow(unsafe_code)]
//!
//! What runs inside a handler is async-signal-safe: system calls, reads of atomics, and formatting
//! into static buffers. It never allocates, takes no lock, and does its arithmetic wrapping, since an
//! overflow would panic. Three calls go beyond POSIX's list:
//!
//! - `backtrace` is only unsafe the first time, when it loads libgcc, so [`install`] calls it once.
//!   After that it finds unwind tables with `_dl_find_object`.
//! - `_dl_find_object` is documented as async-signal-safe by glibc 2.35 and later.
//! - `getcontext`, `makecontext` and `swapcontext` are too. They move the work to a stack of its own,
//!   because std gives each thread a signal stack of only about 8 KB, too small for finding names.
//!
//! The accepted risk is the unwinder reading a stack the crash has corrupted. That can fault again.
//! The signal line is written before unwinding starts, and a second fault ends the process at once,
//! so the worst case is a missing backtrace.

use std::cell::UnsafeCell;
use std::ffi::{CStr, CString, c_int, c_void};
use std::fmt::Write;
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, IntoRawFd, OwnedFd, RawFd};
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicI32, AtomicI64, AtomicPtr, Ordering};

use rustix::fs::{Mode, OFlags};

use super::stamp::{Line, Stamp, signal_line};
use super::symbols;

const CRASHES: [(c_int, &str); 5] = [
    (libc::SIGSEGV, "SIGSEGV"),
    (libc::SIGABRT, "SIGABRT"),
    (libc::SIGBUS, "SIGBUS"),
    (libc::SIGFPE, "SIGFPE"),
    (libc::SIGILL, "SIGILL"),
];
const ENDINGS: [(c_int, &str); 3] = [(libc::SIGTERM, "SIGTERM"), (libc::SIGHUP, "SIGHUP"), (libc::SIGINT, "SIGINT")];

const FRAMES: usize = 64;
const STACK: usize = 128 * 1024;

/// The log as the handler sees it: outside the mutex, which the crashed thread may hold. The handler
/// opens the path itself. This descriptor is for when it can't, for example because none are free.
/// Its number never changes and is never closed, so no other file can turn up behind it.
static LOG_FD: AtomicI32 = AtomicI32::new(-1);
/// The same for diagnostics, where a signal adds one line.
static DIAGNOSTICS_FD: AtomicI32 = AtomicI32::new(-1);
static LOG_PATH: AtomicPtr<libc::c_char> = AtomicPtr::new(ptr::null_mut());
static UTC_OFFSET: AtomicI64 = AtomicI64::new(0);
/// The thread writing a backtrace, which owns `WORKSPACE`. 0 before any crash.
static CRASHING: AtomicI32 = AtomicI32::new(0);
static PROGRAM: OnceLock<CString> = OnceLock::new();

#[repr(align(16))]
struct Workspace {
    stack: [u8; STACK],
    handler: MaybeUninit<libc::ucontext_t>,
    writer: MaybeUninit<libc::ucontext_t>,
    log: RawFd,
    crashed_at: Option<usize>,
    count: usize,
    frames: [*mut c_void; FRAMES],
    line: [u8; 4096],
    symbols: symbols::Scratch,
}

struct Shared(UnsafeCell<Workspace>);
// SAFETY: only the thread that wins `CRASHING` touches it, once per process.
unsafe impl Sync for Shared {}

static WORKSPACE: Shared = Shared(UnsafeCell::new(Workspace {
    stack: [0; STACK],
    handler: MaybeUninit::uninit(),
    writer: MaybeUninit::uninit(),
    log: 0,
    crashed_at: None,
    count: 0,
    frames: [ptr::null_mut(); FRAMES],
    line: [0; 4096],
    symbols: symbols::Scratch::new(),
}));

/// glibc's `struct dl_find_object`, from <dlfcn.h>. The reserve covers what other architectures append.
#[repr(C)]
struct FoundObject {
    flags: u64,
    map_start: *mut c_void,
    map_end: *mut c_void,
    link_map: *const LinkMap,
    rest: [u64; 10],
}

/// The public start of glibc's `struct link_map`, from <link.h>.
#[repr(C)]
struct LinkMap {
    load_bias: usize,
    name: *const libc::c_char,
}

unsafe extern "C" {
    fn _dl_find_object(address: *mut c_void, result: *mut FoundObject) -> c_int;
}

/// Tells the handler where the log is. Without a path it writes to stderr only.
pub fn publish(file: Option<BorrowedFd>, path: Option<&CStr>) {
    let old = LOG_PATH.load(Ordering::Acquire);
    // SAFETY: LOG_PATH only ever holds null or a leaked CString.
    let unchanged = !old.is_null() && path.is_some_and(|p| unsafe { CStr::from_ptr(old) } == p);
    if !unchanged {
        // The old one is leaked, since a handler may be reading it. The path changes once per open().
        LOG_PATH.store(path.map_or(ptr::null_mut(), |p| p.to_owned().into_raw()), Ordering::Release);
    }
    // Lets go of a closed log without giving up the number.
    let nothing =
        if file.is_none() { rustix::fs::open(c"/dev/null", OFlags::WRONLY | OFlags::CLOEXEC, Mode::empty()).ok() } else { None };
    let Some(file) = file.or(nothing.as_ref().map(AsFd::as_fd)) else { return };
    reserve(&LOG_FD, file);
}

/// Tells the handler which diagnostics file is written to. There is none unless they are on.
pub fn publish_diagnostics(file: BorrowedFd) {
    reserve(&DIAGNOSTICS_FD, file);
}

/// Puts `file` behind the number in `slot`, which stays the same from then on.
fn reserve(slot: &AtomicI32, file: BorrowedFd) {
    let reserved = slot.load(Ordering::Acquire);
    if reserved >= 0 {
        // SAFETY: the number is ours for good, and dup3 swaps what is behind it in one step.
        unsafe { libc::dup3(file.as_raw_fd(), reserved, libc::O_CLOEXEC) };
    } else if let Ok(copy) = rustix::io::fcntl_dupfd_cloexec(file, 0) {
        slot.store(copy.into_raw_fd(), Ordering::Release);
    }
}

/// Seconds east of UTC at `epoch`, which the handler then reuses.
pub fn local_offset(epoch: i64) -> i64 {
    // SAFETY: `tm` is plain data, and localtime_r fills it or returns null.
    let offset = unsafe {
        let mut parts: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&epoch, &mut parts).is_null() { 0 } else { parts.tm_gmtoff }
    };
    UTC_OFFSET.store(offset, Ordering::Relaxed);
    offset
}

/// Runs `then` when the process exits, however often this is called.
pub fn at_exit(then: fn()) {
    static THEN: OnceLock<fn()> = OnceLock::new();
    extern "C" fn run() {
        if let Some(then) = THEN.get() {
            then();
        }
    }
    if THEN.set(then).is_ok() {
        // SAFETY: `run` is a plain function that doesn't unwind: writing a line can't panic.
        unsafe { libc::atexit(run) };
    }
}

pub fn install() {
    PROGRAM.get_or_init(|| {
        let program = std::env::current_exe().unwrap_or_default();
        CString::new(program.into_os_string().into_encoded_bytes()).unwrap_or_default()
    });
    // A stack overflow leaves no stack to run the handler on. std gives every thread a small one.
    let stack: &'static mut [u8] = Box::leak(vec![0; STACK].into_boxed_slice());
    // SAFETY: the stack lives forever and belongs to this thread alone. `on_signal` has the signature
    // SA_SIGINFO asks for, and the zeroed structs are valid with an empty mask.
    unsafe {
        let mut warm_up = [ptr::null_mut(); 1];
        libc::backtrace(warm_up.as_mut_ptr(), 1);
        let alternate = libc::stack_t { ss_sp: stack.as_mut_ptr().cast(), ss_flags: 0, ss_size: stack.len() };
        libc::sigaltstack(&alternate, ptr::null_mut());
        let mut action: libc::sigaction = std::mem::zeroed();
        let handler: extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void) = on_signal;
        action.sa_sigaction = handler as usize;
        action.sa_flags = libc::SA_ONSTACK | libc::SA_SIGINFO;
        // A backtrace isn't cut short by a request to end. `on_signal` holds up those that reach other threads.
        for (signal, _) in &ENDINGS {
            libc::sigaddset(&mut action.sa_mask, *signal);
        }
        for (signal, _) in CRASHES.iter().chain(&ENDINGS) {
            libc::sigaction(*signal, &action, ptr::null_mut());
        }
    }
}

extern "C" fn on_signal(signal: c_int, _: *mut libc::siginfo_t, context: *mut c_void) {
    // SAFETY: errno belongs to this thread.
    let errno = unsafe { *libc::__errno_location() };
    let crash = CRASHES.iter().find(|(s, _)| *s == signal);
    if crash.is_some() {
        if !claim_workspace() {
            end_with(signal, errno);
            return;
        }
        report(signal, true, context);
    } else {
        wait_for_crash();
        report(signal, false, context);
    }
    end_with(signal, errno);
}

fn end_with(signal: c_int, errno: c_int) {
    // SAFETY: both are async-signal-safe. The signal is blocked until the handler returns, and then
    // arrives with the default action: a core dump for a crash, taken where it happened.
    unsafe {
        *libc::__errno_location() = errno;
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
}

/// False if this thread crashed while reporting a crash. Another thread's crash waits here: the first
/// one is about to end the process.
fn claim_workspace() -> bool {
    let me = rustix::thread::gettid().as_raw_nonzero().get();
    match CRASHING.compare_exchange(0, me, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => true,
        Err(owner) if owner == me => false,
        Err(_) => {
            wait_for_crash();
            false
        }
    }
}

/// Never returns if another thread is writing a backtrace, which ends the process.
fn wait_for_crash() {
    let owner = CRASHING.load(Ordering::Acquire);
    while owner != 0 && owner != rustix::thread::gettid().as_raw_nonzero().get() {
        // SAFETY: async-signal-safe.
        unsafe { libc::pause() };
    }
}

fn report(signal: c_int, crash: bool, context: *mut c_void) {
    let name = CRASHES.iter().chain(&ENDINGS).find(|(s, _)| *s == signal).map_or("signal", |(_, name)| name);
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Realtime);
    let stamp =
        Stamp { epoch_ms: now.tv_sec * 1000 + now.tv_nsec / 1_000_000, utc_offset_seconds: UTC_OFFSET.load(Ordering::Relaxed) };
    let mut buffer = [0; 160];
    let mut line = Line::new(&mut buffer);
    signal_line(&mut line, signal, name, crash, rustix::process::getpid().as_raw_nonzero().get().cast_unsigned(), &stamp);

    // Opened afresh: another process may have rotated the file away, and another thread may be about to.
    let path = LOG_PATH.load(Ordering::Acquire);
    // SAFETY: a published path is never freed.
    let opened = if path.is_null() { None } else { super::open_file(unsafe { CStr::from_ptr(path) }).ok() };
    let reserved = if path.is_null() { -1 } else { LOG_FD.load(Ordering::Acquire) };
    let log = opened.as_ref().map_or(reserved, OwnedFd::as_raw_fd);
    put(log, line.bytes());
    let diagnostics = DIAGNOSTICS_FD.load(Ordering::Acquire);
    if diagnostics >= 0 {
        let mut buffer = [0; 80];
        let mut line = Line::new(&mut buffer);
        crate::diagnostics::signal_record(&mut line, signal, now.tv_sec);
        // SAFETY: a number in DIAGNOSTICS_FD is never closed.
        super::write_all(unsafe { BorrowedFd::borrow_raw(diagnostics) }, line.bytes());
    }
    if crash {
        // SAFETY: claim_workspace() made this thread the only user, and `write_on_own_stack` runs while
        // this function waits. `frames` holds FRAMES pointers, and install() made the first backtrace().
        unsafe {
            let workspace = WORKSPACE.0.get();
            (*workspace).log = log;
            (*workspace).crashed_at = crashed_at(context);
            let count = libc::backtrace((&raw mut (*workspace).frames).cast(), FRAMES as c_int);
            (*workspace).count = usize::try_from(count).unwrap_or(0).min(FRAMES);
            let handler: *mut libc::ucontext_t = (&raw mut (*workspace).handler).cast();
            let writer: *mut libc::ucontext_t = (&raw mut (*workspace).writer).cast();
            if libc::getcontext(writer) == 0 {
                (*writer).uc_stack.ss_sp = (&raw mut (*workspace).stack).cast();
                (*writer).uc_stack.ss_size = STACK;
                (*writer).uc_link = handler;
                libc::makecontext(writer, write_on_own_stack, 0);
                libc::swapcontext(handler, writer);
            }
        }
    }
}

fn put(log: RawFd, bytes: &[u8]) {
    super::write_all(rustix::stdio::stderr(), bytes);
    if log >= 0 {
        // SAFETY: report() keeps the file open while this runs, and LOG_FD is never closed.
        super::write_all(unsafe { BorrowedFd::borrow_raw(log) }, bytes);
    }
}

extern "C" fn write_on_own_stack() {
    // SAFETY: the thread that owns the workspace got here through swapcontext and holds no reference
    // into it. `stack`, which this runs on, isn't borrowed.
    let (frames, crashed_at, log, buffer, symbols) = unsafe {
        let w = WORKSPACE.0.get();
        (&(&(*w).frames)[..(*w).count], (*w).crashed_at, (*w).log, &mut (*w).line, &mut (*w).symbols)
    };
    #[cfg(test)]
    tests::disturb();
    // The handler's own frames come first.
    let first = crashed_at.and_then(|at| frames.iter().position(|f| f.addr() == at)).unwrap_or(0);
    for &frame in &frames[first..] {
        let address = frame.addr();
        let mut line = Line::new(buffer);
        // Every other frame is a return address, which may already belong to the next function.
        let back = usize::from(crashed_at != Some(address) && address > 0);
        describe(frame, back, &mut line, symbols);
        line.leave_room(32);
        let _ = writeln!(line, ") [{address:#x}]");
        put(log, line.bytes());
    }
}

/// "/path/to/scout(function+0x1a", the way glibc's `backtrace_symbols` starts a line.
fn describe(frame: *mut c_void, back: usize, line: &mut Line, scratch: &mut symbols::Scratch) {
    let mut found =
        FoundObject { flags: 0, map_start: ptr::null_mut(), map_end: ptr::null_mut(), link_map: ptr::null(), rest: [0; 10] };
    // SAFETY: `found` is at least as large as glibc's struct, and link maps live as long as their code is loaded.
    let object = unsafe {
        if _dl_find_object(frame.wrapping_byte_sub(back), &mut found) != 0 || found.link_map.is_null() {
            line.push(b"?(");
            return;
        }
        &*found.link_map
    };
    // SAFETY: glibc keeps a C string there, empty for the program itself.
    let name = if object.name.is_null() { c"" } else { unsafe { CStr::from_ptr(object.name) } };
    let (shown, file) = if name.is_empty() { (PROGRAM.get().map_or(c"", |p| p), c"/proc/self/exe") } else { (name, name) };
    line.push(shown.to_bytes());
    line.push(b"(");

    let offset = frame.addr().wrapping_sub(back).wrapping_sub(object.load_bias) as u64;
    let opened = rustix::fs::open(file, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty());
    let symbol = opened.as_ref().ok().and_then(|f| symbols::find(std::os::fd::AsFd::as_fd(f), offset, scratch));
    let into = match symbol {
        Some((name, into)) => {
            line.leave_room(128);
            match std::str::from_utf8(name).ok().and_then(|n| rustc_demangle::try_demangle(n).ok()) {
                Some(readable) => {
                    let _ = write!(line, "{readable:#}");
                }
                None => line.push(name),
            }
            line.leave_room(64);
            into
        }
        None => offset,
    };
    let _ = write!(line, "+{:#x}", into.wrapping_add(back as u64));
}

/// The instruction that was running when the signal arrived.
fn crashed_at(context: *mut c_void) -> Option<usize> {
    // SAFETY: the kernel hands an SA_SIGINFO handler a ucontext_t.
    let context = unsafe { context.cast::<libc::ucontext_t>().as_ref()? };
    #[cfg(target_arch = "x86_64")]
    let at = context.uc_mcontext.gregs[libc::REG_RIP as usize].cast_unsigned();
    #[cfg(target_arch = "aarch64")]
    let at = context.uc_mcontext.pc;
    usize::try_from(at).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Command, Stdio};

    static DISTURBANCE: AtomicI32 = AtomicI32::new(0);
    const FAULT: i32 = 1;
    const WAIT: i32 = 2;

    /// Runs in the middle of writing a backtrace.
    pub fn disturb() {
        match DISTURBANCE.load(Ordering::Relaxed) {
            // SAFETY: async-signal-safe.
            FAULT => unsafe {
                libc::raise(libc::SIGBUS);
            },
            WAIT => std::thread::sleep(std::time::Duration::from_millis(400)),
            _ => {}
        }
    }

    /// Only ever started by the tests below.
    #[test]
    #[ignore = "crashes on purpose; the other tests start it"]
    fn child() {
        let Ok(what) = std::env::var("C7_CHILD") else { return };
        // SAFETY: plain system calls. No core dumps from a test.
        unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };
        let path = std::path::PathBuf::from(std::env::var_os("C7_LOG").unwrap());
        crate::logging::open(&path, crate::logging::MAX_BYTES).unwrap();
        install();
        DISTURBANCE.store(if what == "fault" { FAULT } else { WAIT }, Ordering::Relaxed);
        std::thread::spawn(|| std::process::abort());
        std::thread::sleep(std::time::Duration::from_millis(150));
        // Reaches this thread, since the crashed one blocks it.
        rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::TERM).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(20));
    }

    fn run(what: &str) -> (Option<i32>, String) {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("scout.log");
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "logging::crash::tests::child"])
            .env("C7_CHILD", what)
            .env("C7_LOG", &log)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        (status.signal(), std::fs::read_to_string(&log).unwrap())
    }

    #[test]
    fn a_crash_while_writing_a_backtrace_ends_the_process() {
        let (signal, log) = run("fault");
        assert_eq!(signal, Some(libc::SIGBUS));
        assert_eq!(log.matches("F crash: signal 6 (SIGABRT), backtrace follows\n").count(), 1, "{log}");
        assert_eq!(log.lines().count(), 1, "{log}");
    }

    #[test]
    fn a_request_to_end_waits_for_the_backtrace() {
        let (signal, log) = run("wait");
        assert_eq!(signal, Some(libc::SIGABRT), "{log}");
        assert!(!log.contains("SIGTERM") && log.contains("logging::crash::tests::child"), "{log}");
    }

    #[test]
    fn the_reserved_descriptor_keeps_its_number() {
        let dir = tempfile::tempdir().unwrap();
        let (one, two) = (dir.path().join("one"), dir.path().join("two"));
        let (first, second) = (std::fs::File::create(&one).unwrap(), std::fs::File::create(&two).unwrap());
        publish(Some(first.as_fd()), None);
        let number = LOG_FD.load(Ordering::Acquire);
        publish(Some(second.as_fd()), None);
        drop((first, second));
        assert_eq!(LOG_FD.load(Ordering::Acquire), number);
        put(number, b"to the second\n");
        publish(None, None);
        assert_eq!(LOG_FD.load(Ordering::Acquire), number);
        put(number, b"to nothing\n");
        assert_eq!((std::fs::read(&one).unwrap(), std::fs::read(&two).unwrap()), (b"".to_vec(), b"to the second\n".to_vec()));
    }
}
