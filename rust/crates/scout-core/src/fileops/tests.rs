/// Says what a test left out. Past the test runner, which shows nothing of a test that passes.
macro_rules! skipped {
    ($($why:tt)*) => {{
        use std::io::Write;
        let test = std::thread::current().name().unwrap_or("?").to_owned();
        let _ = writeln!(std::io::stderr(), "skipped in {test}: {}", format_args!($($why)*));
    }};
}

mod across;
mod busy;
mod faults;
mod other_jobs;
mod random;
mod trashing;
mod undoing;

use std::fs;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

use rustix::fs::{CWD, Mode, OFlags};
use rustix::io::Errno;
use tempfile::TempDir;

use super::rename::{rename_by_reservation, rename_over, rename_with};
use super::run::Step;
use super::*;

fn write(path: impl AsRef<Path>, content: &str) {
    fs::create_dir_all(path.as_ref().parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn read(path: impl AsRef<Path>) -> String {
    String::from_utf8(fs::read(path.as_ref()).unwrap_or_else(|e| panic!("{}: {e}", path.as_ref().display()))).unwrap()
}

/// Every name in a folder, hidden ones too.
fn names(folder: impl AsRef<Path>) -> Vec<String> {
    let mut names: Vec<String> =
        fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

fn exists(path: impl AsRef<Path>) -> bool {
    path.as_ref().symlink_metadata().is_ok()
}

fn chmod(path: impl AsRef<Path>, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// Without setuid and setgid, which the Nix sandbox refuses, if need be. Says so, and returns false then.
fn chmod_special(path: impl AsRef<Path>, mode: u32) -> bool {
    let path = path.as_ref();
    let Err(error) = fs::set_permissions(path, fs::Permissions::from_mode(mode)) else { return true };
    skipped!("no setuid and setgid bits here: {error}");
    chmod(path, mode & 0o777);
    false
}

fn mode(path: impl AsRef<Path>) -> u32 {
    path.as_ref().symlink_metadata().unwrap().mode() & 0o7777
}

fn tree() -> TempDir {
    let base = tempfile::Builder::new().prefix("scout-test-").tempdir().unwrap();
    write(base.path().join("alpha/inner/deep.txt"), "hello\n");
    write(base.path().join("alpha/one.md"), "# One\n");
    write(base.path().join("file10.txt"), "ten\n");
    write(base.path().join("file2.txt"), "two\n");
    write(base.path().join("notes.md"), "# Notes\n");
    fs::create_dir(base.path().join("beta")).unwrap();
    base
}

/// A folder on another file system, or `None` after saying why there is none.
fn other_device(base: &TempDir) -> Option<TempDir> {
    let shm = Path::new("/dev/shm");
    let other = tempfile::Builder::new().prefix("scout-test-").tempdir_in(shm);
    let Ok(other) = other else {
        skipped!("/dev/shm isn't writable");
        return None;
    };
    if other.path().metadata().unwrap().dev() == base.path().metadata().unwrap().dev() {
        skipped!("/dev/shm is on the same file system as {}", base.path().display());
        return None;
    }
    Some(other)
}

fn is_root() -> bool {
    let root = rustix::process::geteuid().is_root();
    if root {
        skipped!("root ignores file permissions");
    }
    root
}

/// Only for tests that would never end. A busy computer can take a long time over anything.
const LIMIT: Duration = Duration::from_secs(300);

/// Without a trash for other mounts, which could be a real one, and without waiting for a disk that others use too.
fn host(step: impl Fn(Step, &Path, &Cancel) + Send + 'static) -> Host {
    Host { mount_top: Box::new(|_| None), step: Box::new(step), sync: Box::new(|_| Ok(())), ..Host::default() }
}

fn run(job: Job) -> Progress {
    run_with(job, |_, _, _| {})
}

/// Runs a job while `step` plays the other program.
fn run_with(job: Job, step: impl Fn(Step, &Path, &Cancel) + Send + 'static) -> Progress {
    run_on(host(step), job)
}

fn run_on(host: Host, job: Job) -> Progress {
    Task::start_on(host, job, || {}).wait(LIMIT).expect("the task ends")
}

/// Runs a job here and now, whatever others are running. `changed` gets the progress at each change.
fn run_unqueued(host: Host, job: Job, changed: impl Fn(&Progress)) -> Progress {
    let (cancel, progress) = (Cancel::default(), Mutex::new(Progress::default()));
    let shared = Shared {
        id: TaskId(0),
        stamps: vec![None; job.sources().len()],
        recorded: None,
        job,
        cancel,
        progress,
        ended: Condvar::new(),
    };
    Run::new(&shared, host, &|| changed(&shared.progress().clone())).job(&shared.job);
    shared.end(None);
    shared.progress().clone()
}

fn copy(sources: &[PathBuf], into: PathBuf) -> Job {
    Job::Copy { sources: sources.to_vec(), into }
}
fn move_to(sources: &[PathBuf], into: PathBuf) -> Job {
    Job::Move { sources: sources.to_vec(), into }
}

#[test]
fn file_operations() {
    let tree = tree();
    let base = tree.path();
    let dest = base.join("beta");
    let copied = run(copy(&[base.join("alpha"), base.join("notes.md")], dest.clone()));
    assert_eq!(copied.state, TaskState::Done);
    assert_eq!(copied.created, [dest.join("alpha"), dest.join("notes.md")]);
    assert_eq!((copied.done_items, copied.total_items, copied.done_bytes), (2, 2, copied.total_bytes));
    assert!(copied.total_bytes > 0 && copied.current.is_empty());
    assert_eq!(read(dest.join("alpha/inner/deep.txt")), "hello\n");
    assert_eq!(read(dest.join("notes.md")), "# Notes\n");

    // Copying again never overwrites.
    run(copy(&[base.join("notes.md")], dest.clone()));
    assert!(exists(dest.join("notes (2).md")));

    let into_self = run(copy(&[base.join("alpha")], base.join("alpha/inner")));
    assert_eq!(into_self.state, TaskState::Failed);
    assert_eq!(into_self.errors, [format!("{}: cannot put a folder inside itself", base.join("alpha").display())]);

    let moved = run(move_to(&[base.join("file2.txt")], dest.clone()));
    assert_eq!(moved.moved, [(base.join("file2.txt"), dest.join("file2.txt"))]);
    assert!(!exists(base.join("file2.txt")));
    assert_eq!(read(dest.join("file2.txt")), "two\n");

    let trash = base.join("Trash");
    let trashed = run(Job::Trash { sources: vec![base.join("file10.txt")], trash: trash.clone() });
    assert_eq!(trashed.state, TaskState::Done);
    assert_eq!(trashed.moved, [(base.join("file10.txt"), trash.join("files/file10.txt"))]);
    assert!(!exists(base.join("file10.txt")));

    assert_eq!(run(Job::Delete { sources: vec![dest.join("alpha")] }).state, TaskState::Done);
    assert!(!exists(dest.join("alpha")));
}

#[test]
fn delete_never_follows_symlinks() {
    let tree = tree();
    let base = tree.path();
    write(base.join("victim/keep.txt"), "keep\n");
    fs::create_dir(base.join("doomed")).unwrap();
    symlink(base.join("victim"), base.join("doomed/link")).unwrap();
    symlink(base.join("victim"), base.join("alias")).unwrap();
    // The trailing slash must not turn the link into the folder behind it.
    let sources = vec![base.join("doomed"), base.join("alias/")];
    assert_eq!(run(Job::Delete { sources }).state, TaskState::Done);
    assert!(!exists(base.join("doomed")) && !exists(base.join("alias")));
    assert_eq!(read(base.join("victim/keep.txt")), "keep\n");
}

#[test]
fn symlink_alias_cannot_copy_into_itself() {
    let tree = tree();
    let base = tree.path();
    symlink(base.join("alpha"), base.join("alias")).unwrap();
    assert!(is_same_or_inside(&base.join("alias/inner"), &base.join("alpha")));
    assert!(!is_same_or_inside(&base.join("beta"), &base.join("alpha")));
    assert!(!is_same_or_inside(&base.join("alphabet"), &base.join("alpha")));
    for job in [copy(&[base.join("alpha")], base.join("alias/inner")), move_to(&[base.join("alpha")], base.join("alias/inner"))] {
        assert_eq!(run(job).state, TaskState::Failed);
    }
    assert_eq!(names(base.join("alpha/inner")), ["deep.txt"]);
}

fn reserve(from: &Path, to: &Path) -> rustix::io::Result<()> {
    rename_by_reservation(CWD, from.as_os_str(), CWD, to.as_os_str())
}

#[test]
fn renames_never_replace() {
    let tree = tree();
    let base = tree.path();
    let (a, b) = (base.join("file2.txt"), base.join("file10.txt"));
    let exists_error = |result: std::io::Result<()>| assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
    exists_error(rename_no_replace(&a, &b));
    symlink(base.join("missing"), base.join("dangling")).unwrap();
    exists_error(rename_no_replace(&a, &base.join("dangling")));
    rename_no_replace(&a, &base.join("fresh.txt")).unwrap();

    assert_eq!(reserve(&base.join("fresh.txt"), &b), Err(Errno::EXIST));
    assert_eq!(reserve(&base.join("fresh.txt"), &base.join("dangling")), Err(Errno::EXIST));
    assert_eq!(reserve(&base.join("alpha"), &base.join("beta")), Err(Errno::EXIST));
    assert!(exists(base.join("alpha/one.md")));
    assert_eq!(reserve(&base.join("alpha"), &base.join("gamma")), Ok(()));
    assert!(exists(base.join("gamma/one.md")));
    assert_eq!(reserve(&base.join("fresh.txt"), &base.join("fresh2.txt")), Ok(()));
    assert!(!exists(base.join("fresh.txt")));
    assert_eq!(read(base.join("fresh2.txt")), "two\n");
    assert_eq!(read(&b), "ten\n");

    // Moving onto an existing name keeps both files.
    write(base.join("beta/notes.md"), "original\n");
    run(move_to(&[base.join("notes.md")], base.join("beta")));
    assert_eq!(read(base.join("beta/notes.md")), "original\n");
    assert_eq!(read(base.join("beta/notes (2).md")), "# Notes\n");
}

#[test]
fn a_failed_reservation_leaves_one_name() {
    let tree = tree();
    let base = tree.path();
    // A folder can't go into itself, and the reserved name inside it has to go again.
    assert_eq!(reserve(&base.join("alpha"), &base.join("alpha/inner/alpha")), Err(Errno::INVAL));
    assert_eq!(names(base.join("alpha/inner")), ["deep.txt"]);
    if is_root() {
        return;
    }
    // The new name can be made, but the old one can't be removed.
    chmod(base.join("alpha"), 0o500);
    let result = reserve(&base.join("alpha/one.md"), &base.join("beta/one.md"));
    chmod(base.join("alpha"), 0o700);
    assert_eq!(result, Err(Errno::ACCESS));
    assert_eq!(names(base.join("alpha")), ["inner", "one.md"]);
    assert_eq!(names(base.join("beta")), [""; 0]);
}

#[test]
fn a_reservation_taken_by_someone_else_is_not_replaced() {
    let tree = tree();
    let base = tree.path();
    let to = base.join("beta/new");
    let source = base.join("notes.md");
    let reserve = || fs::File::create_new(&to).unwrap().into();
    let rename = |reserved: OwnedFd| rename_over(CWD, source.as_os_str(), CWD, to.as_os_str(), &reserved);
    // Another file of the same name, as empty as the reservation was.
    let reserved = reserve();
    fs::remove_file(&to).unwrap();
    write(&to, "");
    let theirs = to.metadata().unwrap().ino();
    assert_eq!(rename(reserved), Err(Errno::EXIST));
    assert_eq!(to.metadata().unwrap().ino(), theirs);
    fs::remove_file(&to).unwrap();
    // Somebody opened the reservation and wrote to it.
    let reserved = reserve();
    fs::write(&to, "theirs").unwrap();
    assert_eq!(rename(reserved), Err(Errno::EXIST));
    assert_eq!(read(&to), "theirs");
    fs::remove_file(&to).unwrap();

    assert_eq!(rename(reserve()), Ok(()));
    assert_eq!(read(&to), "# Notes\n");
    // A failure takes the reservation back.
    let again = base.join("beta/again");
    let reserved = fs::File::create_new(&again).unwrap().into();
    let missing = base.join("missing");
    assert_eq!(rename_over(CWD, missing.as_os_str(), CWD, again.as_os_str(), &reserved), Err(Errno::NOENT));
    assert!(!exists(again));
}

#[test]
fn no_name_is_reserved_on_another_device() {
    let tree = tree();
    let base = tree.path();
    let Some(other) = other_device(&tree) else { return };
    write(other.path().join("far"), "far");
    let before = times(&base.join("beta"));
    assert_eq!(reserve(&other.path().join("far"), &base.join("beta/far")), Err(Errno::XDEV));
    assert_eq!(times(&base.join("beta")), before);
}

#[test]
fn failed_copy_leaves_nothing_behind() {
    if is_root() {
        return;
    }
    let tree = tree();
    let base = tree.path();
    write(base.join("src/ok.txt"), "ok");
    write(base.join("src/secret.txt"), "secret");
    chmod(base.join("src/secret.txt"), 0);
    let failed = run(copy(&[base.join("src")], base.join("beta")));
    assert_eq!(failed.state, TaskState::Failed);
    assert_eq!(failed.errors, [format!("{}: Permission denied", base.join("src/secret.txt").display())]);
    assert_eq!(names(base.join("beta")), [""; 0]);
}

#[test]
fn unreadable_folder_copy_cleans_up() {
    if is_root() {
        return;
    }
    let tree = tree();
    let base = tree.path();
    write(base.join("src/ok.txt"), "ok");
    fs::create_dir(base.join("src/locked")).unwrap();
    chmod(base.join("src/locked"), 0);
    let failed = run(copy(&[base.join("src")], base.join("beta")));
    chmod(base.join("src/locked"), 0o700);
    assert_eq!(failed.state, TaskState::Failed);
    assert_eq!(names(base.join("beta")), [""; 0]);
}

#[test]
fn cleaning_up_gets_past_read_only_folders() {
    if is_root() {
        return;
    }
    let tree = tree();
    let base = tree.path();
    // Finished copies of these get their restrictive modes before the failure.
    for name in ["a", "b", "c"] {
        write(base.join("src").join(name).join("file"), "x");
    }
    write(base.join("src/z"), "secret");
    chmod(base.join("src/a"), 0o500);
    chmod(base.join("src/b"), 0o555);
    chmod(base.join("src/z"), 0);
    let failed = run(copy(&[base.join("src")], base.join("beta")));
    chmod(base.join("src/a"), 0o700);
    chmod(base.join("src/b"), 0o700);
    assert_eq!(failed.errors, [format!("{}: Permission denied", base.join("src/z").display())]);
    assert_eq!(names(base.join("beta")), [""; 0]);

    // Here the whole copy succeeds, and then its name is taken.
    let Some(other) = other_device(&tree) else { return };
    let source = other.path().join("x");
    write(source.join("file"), "x");
    chmod(&source, 0o500);
    write(base.join("beta/taken"), "theirs");
    let failed = run(Job::Restore { moves: vec![(source.clone(), base.join("beta/taken"))] });
    chmod(&source, 0o700);
    assert_eq!(failed.errors, [format!("{}: taken already exists", source.display())]);
    assert_eq!(names(base.join("beta")), ["taken"]);
    assert_eq!((read(base.join("beta/taken")), read(source.join("file"))), ("theirs".into(), "x".into()));
}

#[test]
fn cross_device_move_copies_then_removes() {
    let tree = tree();
    let base = tree.path();
    let Some(other) = other_device(&tree) else { return };
    write(other.path().join("pkg/a/one.txt"), "one\n");
    write(other.path().join("pkg/two.txt"), "two\n");
    let moved = run(move_to(&[other.path().join("pkg")], base.join("beta")));
    assert_eq!((moved.state, moved.errors), (TaskState::Done, vec![]));
    assert_eq!(moved.moved, [(other.path().join("pkg"), base.join("beta/pkg"))]);
    assert_eq!(moved.done_bytes, 8);
    assert_eq!(read(base.join("beta/pkg/a/one.txt")), "one\n");
    assert_eq!(read(base.join("beta/pkg/two.txt")), "two\n");
    assert_eq!(names(other.path()), [""; 0]);
    assert_eq!(names(base.join("beta")), ["pkg"]);
    // This way it really waits for the disk, which takes no time in memory.
    let back = Task::start(move_to(&[base.join("beta/pkg")], other.path().to_owned()), || {}).wait(LIMIT);
    assert_eq!(back.expect("the task ends").errors, [""; 0]);
    assert_eq!((names(base.join("beta")), names(other.path())), (vec![], vec!["pkg".to_owned()]));
}

#[test]
fn cross_device_move_of_a_folder_and_something_in_it() {
    let tree = tree();
    let beta = tree.path().join("beta");
    let Some(other) = other_device(&tree) else { return };
    let pkg = other.path().join("pkg");
    write(pkg.join("sub/a.txt"), "a");
    let moved = run(move_to(&[pkg.clone(), pkg.join("sub")], beta.clone()));
    assert_eq!(moved.moved, [(pkg.clone(), beta.join("pkg"))]);
    assert_eq!(read(beta.join("pkg/sub/a.txt")), "a");
    assert!(!exists(beta.join("sub")) && !exists(pkg));
}

#[test]
fn cross_device_move_judges_hard_links_by_name() {
    let tree = tree();
    let base = tree.path();
    let Some(other) = other_device(&tree) else { return };
    // Two names for one file both go, and land as two copies.
    write(other.path().join("pkg/a"), "same\n");
    fs::hard_link(other.path().join("pkg/a"), other.path().join("pkg/b")).unwrap();
    assert_eq!(run(move_to(&[other.path().join("pkg")], base.join("beta"))).state, TaskState::Done);
    assert_eq!(names(base.join("beta/pkg")), ["a", "b"]);
    assert_eq!(base.join("beta/pkg/a").metadata().unwrap().nlink(), 1);
    assert_eq!(names(other.path()), [""; 0]);
}

/// Seconds and nanoseconds of the last access and change.
fn times(path: &Path) -> [(i64, i64); 2] {
    let m = path.symlink_metadata().unwrap();
    [(m.atime(), m.atime_nsec()), (m.mtime(), m.mtime_nsec())]
}

#[test]
fn copies_keep_modes_times_and_symlinks() {
    let tree = tree();
    let base = tree.path();
    let src = base.join("src");
    write(src.join("sub/script"), "#!/bin/sh\n");
    write(src.join("private"), "x");
    symlink("sub/script", src.join("relative")).unwrap();
    symlink("/nonexistent/\u{fc}", src.join("dangling")).unwrap();
    chmod(src.join("sub/script"), 0o755);
    chmod(src.join("private"), 0o400);
    chmod_special(src.join("sub"), 0o2750);
    let old = SystemTime::UNIX_EPOCH + Duration::new(1_000_000_000, 123_456_789);
    let set = |path: &Path| {
        let times = fs::FileTimes::new().set_accessed(old + Duration::from_secs(9)).set_modified(old);
        fs::File::open(path).unwrap().set_times(times).unwrap();
    };
    let copied: Vec<PathBuf> = ["sub/script", "private", "sub", ""].iter().map(|name| src.join(name)).collect();
    copied.iter().for_each(|path| set(path));
    let before: Vec<_> = copied.iter().map(|path| (times(path), path.metadata().unwrap().mode())).collect();

    assert_eq!(run(copy(std::slice::from_ref(&src), base.join("beta"))).errors, [""; 0]);
    for (path, (times_before, mode)) in copied.iter().zip(before) {
        let copy = base.join("beta/src").join(path.strip_prefix(&src).unwrap());
        // Measuring the source reads its folders, which counts as an access.
        let from = usize::from(copy.is_dir());
        assert_eq!(times(&copy)[from..], times_before[from..], "{}", copy.display());
        assert_eq!(copy.metadata().unwrap().mode(), mode, "{}", copy.display());
    }
    assert_eq!(fs::read_link(base.join("beta/src/relative")).unwrap(), Path::new("sub/script"));
    assert_eq!(fs::read_link(base.join("beta/src/dangling")).unwrap(), Path::new("/nonexistent/\u{fc}"));
}

#[test]
fn a_trailing_slash_does_not_follow_a_symlink() {
    let tree = tree();
    let base = tree.path();
    symlink(base.join("alpha"), base.join("alias")).unwrap();
    assert_eq!(run(copy(&[base.join("alias/")], base.join("beta"))).errors, [""; 0]);
    assert_eq!(fs::read_link(base.join("beta/alias")).unwrap(), base.join("alpha"));
}

#[test]
fn files_that_report_no_size_are_copied_whole() {
    let version = Path::new("/proc/version");
    if !version.exists() {
        return skipped!("needs /proc");
    }
    assert_eq!(version.metadata().unwrap().len(), 0);
    let tree = tree();
    assert_eq!(run(copy(&[version.to_owned()], tree.path().join("beta"))).errors, [""; 0]);
    assert_eq!(read(tree.path().join("beta/version")), read(version));
}

#[test]
fn reading_waits_although_opening_does_not() {
    let tree = tree();
    let folder = sys::open_path(tree.path()).unwrap();
    let file = copy::open_file(folder.as_fd(), OsStr::new("notes.md")).unwrap();
    assert!(!rustix::fs::fcntl_getfl(file).unwrap().contains(OFlags::NONBLOCK));
}

#[test]
fn the_longest_names_can_be_copied_and_renamed() {
    let tree = tree();
    let base = tree.path();
    let longest = ["x".repeat(255), "\u{fc}".repeat(127), format!("a{}", "\u{1f600}".repeat(63))];
    for name in &longest {
        write(base.join("long").join(name), name);
        // Some file systems refuse half a character.
        assert!(sys::hidden_name(OsStr::new(name), "partial").to_str().is_some_and(|hidden| hidden.len() <= 255));
    }
    assert_eq!(sys::hidden_name(&OsString::from_vec(vec![0x80; 255]), "partial").len(), 252);
    let sources: Vec<PathBuf> = longest.iter().map(|name| base.join("long").join(name)).collect();
    assert_eq!(run(copy(&sources, base.join("beta"))).errors, [""; 0]);
    let swap = [(sources[0].clone(), sources[1].clone()), (sources[1].clone(), sources[0].clone())];
    assert_eq!(rename_all(&swap).1, [""; 0]);
    assert_eq!(read(&sources[0]), longest[1]);
    if let Some(other) = other_device(&tree) {
        assert_eq!(run(move_to(&sources, other.path().to_owned())).errors, [""; 0]);
        assert_eq!(names(other.path()).len(), 3);
    }
}

fn fifo(path: &Path) {
    rustix::fs::mkfifoat(CWD, path, Mode::from_raw_mode(0o600)).unwrap();
}

#[test]
fn special_files_move_but_are_not_copied() {
    let tree = tree();
    let base = tree.path();
    fifo(&base.join("alpha/pipe"));
    let failed = run(copy(&[base.join("alpha")], base.join("beta")));
    assert_eq!(failed.errors, [format!("{}: unsupported file type", base.join("alpha/pipe").display())]);
    assert_eq!(names(base.join("beta")), [""; 0]);

    assert_eq!(run(move_to(&[base.join("alpha")], base.join("beta"))).state, TaskState::Done);
    let Some(other) = other_device(&tree) else { return };
    let failed = run(move_to(&[base.join("beta/alpha")], other.path().to_owned()));
    assert_eq!(failed.errors, [format!("{}: unsupported file type", base.join("beta/alpha/pipe").display())]);
    assert_eq!(names(other.path()), [""; 0]);
    assert_eq!(names(base.join("beta/alpha")), ["inner", "one.md", "pipe"]);
}

#[test]
fn links_point_at_the_source() {
    let tree = tree();
    let base = tree.path();
    write(base.join("beta/notes.md"), "original\n");
    let linked = run(Job::Link { sources: vec![base.join("notes.md"), base.join("alpha")], into: base.join("beta") });
    assert_eq!(linked.created, [base.join("beta/notes (2).md"), base.join("beta/alpha")]);
    assert_eq!(linked.moved, []);
    assert_eq!(fs::read_link(base.join("beta/notes (2).md")).unwrap(), base.join("notes.md"));
    let nameless = run(Job::Link { sources: vec!["/".into()], into: base.join("beta") });
    assert_eq!((nameless.created, nameless.errors), (vec![], vec!["/: Invalid argument".to_owned()]));
}

/// The sources are there. It is the folder that isn't.
#[test]
fn a_missing_destination_is_named() {
    let tree = tree();
    let base = tree.path();
    let before = names(base);
    symlink("nowhere", base.join("dangling")).unwrap();
    for into in ["missing", "missing/", "notes.md", "dangling"].map(|name| base.join(name)) {
        let sources = vec![base.join("file2.txt"), base.join("gone")];
        let shown = into.components().collect::<PathBuf>();
        let expected = sources.iter().map(|source| format!("{}: no such folder: {}", source.display(), shown.display()));
        let expected: Vec<_> = expected.collect();
        for job in [copy(&sources, into.clone()), move_to(&sources, into.clone()), Job::Link { sources: sources.clone(), into }] {
            let p = run(job);
            assert_eq!((p.errors, p.created), (expected.clone(), vec![]));
        }
    }
    fs::remove_file(base.join("dangling")).unwrap();
    assert_eq!(names(base), before);
}

/// The hidden name a copy has until it is done would mean nothing to anybody.
#[test]
fn errors_name_files_as_the_user_knows_them() {
    let root = tempfile::tempdir().unwrap();
    let (source, target) = (root.path().join("a.txt"), root.path().join("target"));
    fs::write(&source, "a").unwrap();
    symlink("a.txt", root.path().join("link")).unwrap();
    for name in ["a.txt", "link"] {
        fs::create_dir(&target).unwrap();
        // It goes away when the copy is about to be made.
        let step = {
            let target = target.clone();
            move |step: Step, _: &Path, _: &Cancel| {
                if step == Step::Copy {
                    fs::remove_dir(&target).unwrap();
                }
            }
        };
        let error = "No such file or directory";
        let failed = run_with(Job::Copy { sources: vec![root.path().join(name)], into: target.clone() }, step);
        assert_eq!(failed.errors, [format!("{}: {error}", target.join(name).display())]);
    }
    let staged = |name: &str| staging::final_path(Path::new(name)).display().to_string();
    assert_eq!(staged("/x/.a.tar.gz.scout-partial-0123abcd/in/b"), "/x/a.tar.gz/in/b");
    assert_eq!(staged("/x/.scout-partial-0123abcd/.b"), "/x/.scout-partial-0123abcd/.b");
}

#[test]
fn moving_within_a_folder_does_nothing() {
    let tree = tree();
    let base = tree.path();
    let before = names(base);
    let moved = run(move_to(&[base.join("notes.md")], base.join("")));
    assert_eq!((moved.state, moved.moved, moved.done_items), (TaskState::Done, vec![], 1));
    assert_eq!(names(base), before);
}

#[test]
fn rename_all_handles_swaps_and_refuses_collisions() {
    let tree = tree();
    let base = tree.path();
    write(base.join("a"), "A");
    write(base.join("b"), "B");
    let pair = |from: &str, to: &str| (base.join(from), base.join(to));
    let swap = [pair("a", "b"), pair("b", "a")];
    assert_eq!(rename_all(&swap), (swap.to_vec(), vec![]));
    assert_eq!((read(base.join("a")), read(base.join("b"))), ("B".into(), "A".into()));

    let refused = |renames: &[(PathBuf, PathBuf)], error: &str| {
        let before = names(base);
        assert_eq!(rename_all(renames), (vec![], vec![error.to_owned()]));
        assert_eq!(names(base), before);
    };
    // A target that exists and isn't being renamed away stops everything.
    refused(&[pair("a", "c"), pair("b", "notes.md")], "notes.md already exists");
    refused(&[pair("a", "same"), pair("b", "same")], "two entries would be named same");
    refused(&[pair("a", "c"), pair("gone", "d")], "gone: No such file or directory");
    // A name staged inside a folder that is renamed as well would be lost under its hidden name.
    refused(&[pair("alpha/one.md", "alpha/1.md"), pair("alpha", "omega")], "one.md is inside alpha, which is being renamed too");
    refused(&[pair("alpha", "omega"), pair("alpha/one.md", "alpha/1.md")], "one.md is inside alpha, which is being renamed too");
    // The same through a symlink to that folder, or to one inside it.
    symlink(base.join("alpha"), base.join("alias")).unwrap();
    symlink(base.join("alpha/inner"), base.join("inner")).unwrap();
    let inside = |name: &str| format!("{name} is inside alpha, which is being renamed too");
    refused(&[pair("alias/one.md", "alias/1.md"), pair("alpha", "omega")], &inside("one.md"));
    refused(&[pair("inner/deep.txt", "inner/d"), pair("alpha", "omega")], &inside("deep.txt"));
    // Neither way would the paths still lead there.
    refused(&[pair("alpha", "omega"), pair("a", "alpha/a")], &inside("a"));
    // A file has one new name.
    refused(&[pair("a", "x"), pair("a", "y"), pair("b", "a")], "a is listed twice");
    refused(&[pair("alpha/one.md", "x"), pair("alias/one.md", "y")], "one.md is listed twice");
    // Renaming the symlink itself moves nothing else.
    let swap = [pair("alpha/one.md", "alpha/inner"), pair("alias/inner", "alias/one.md")];
    assert_eq!(rename_all(&swap), (swap.to_vec(), vec![]));
    let back = [pair("alias/one.md", "alias/inner"), pair("alpha/inner", "alpha/one.md")];
    assert_eq!(rename_all(&back), (back.to_vec(), vec![]));
    // Through a symlink that is renamed too. Undo and the marks would follow it to another file.
    fs::create_dir(base.join("omega")).unwrap();
    symlink(base.join("omega"), base.join("other")).unwrap();
    symlink("./alias", base.join("far")).unwrap();
    let through = |name: &str| format!("one.md is inside {name}, which is being renamed too");
    refused(&[pair("alias", "old"), pair("other", "alias"), pair("alias/one.md", "alias/1.md")], &through("alias"));
    refused(&[pair("far/one.md", "far/1.md"), pair("alias", "old")], &through("alias"));
    refused(&[pair("alpha/one.md", "far/1.md"), pair("alias", "old")], &through("alias"));
    let beside = [pair("far/one.md", "far/1.md"), pair("other", "old")];
    assert_eq!(rename_all(&beside), (beside.to_vec(), vec![]));
    assert_eq!(rename_all(&[pair("alpha/1.md", "alpha/one.md")]).1, [""; 0]);
    // Another way to say the same name.
    assert_eq!(rename_all(&[pair("alpha/one.md", "alias/one.md")]), (vec![], vec![]));
    let both = [pair("alpha/one.md", "alpha/1.md"), pair("alias", "alias2")];
    assert_eq!(rename_all(&both), (both.to_vec(), vec![]));
    assert_eq!(rename_all(&[pair("alpha", "alpha"), pair("alpha/1.md", "alpha/one.md")]).1, [""; 0]);
}

#[test]
fn failed_renames_are_put_back() {
    let tree = tree();
    let base = tree.path();
    let pair = |from: &str, to: &str| (base.join(from), base.join(to));
    let before = ["alpha", "beta", "file10.txt", "file2.txt", "notes.md"];
    let too_long = "x".repeat(300);
    // By the time the last one fails, file2.txt has taken the name that file10.txt gave up.
    let all = [pair("file2.txt", "file10.txt"), pair("file10.txt", "new"), pair("beta", "gamma"), pair("notes.md", &too_long)];
    let (done, errors) = rename_all(&all);
    assert_eq!((done, errors), (vec![], vec![format!("notes.md → {too_long}: File name too long")]));
    let intact = || {
        assert_eq!(names(base), before);
        assert_eq!((read(base.join("file2.txt")), read(base.join("file10.txt"))), ("two\n".into(), "ten\n".into()));
    };
    intact();
    if is_root() {
        return;
    }
    chmod(base.join("alpha"), 0o500);
    let one = rename_all(&[pair("notes.md", "2"), pair("alpha/one.md", "alpha/1")]);
    // Here two names have been swapped before, with the help of a hidden one.
    let swaps = [
        ("file2.txt", "file10.txt"),
        ("file10.txt", "file2.txt"),
        ("alpha/one.md", "alpha/inner"),
        ("alpha/inner", "alpha/one.md"),
    ];
    let swapped = rename_all(&swaps.map(|(from, to)| pair(from, to)));
    chmod(base.join("alpha"), 0o700);
    assert_eq!(one, (vec![], vec!["one.md → 1: Permission denied".to_owned()]));
    assert_eq!(swapped, (vec![], vec!["one.md: Permission denied".to_owned()]));
    intact();
}

/// Renames like the real thing, except where `fault` says how it fails.
fn faulty<'a>(fault: impl Fn(&Path, &Path) -> Option<Errno> + 'a) -> impl FnMut(&Path, &Path) -> std::io::Result<()> + 'a {
    move |from, to| fault(from, to).map_or_else(|| rename_no_replace(from, to), |error| Err(error.into()))
}

fn is_hidden(path: &Path) -> bool {
    base_name(path).contains(".scout-rename-")
}

fn now_at(from: &Path, to: &Path) -> String {
    format!("recovery needed: {} is now at {}", from.display(), to.display())
}

#[test]
fn what_cannot_be_put_back_is_named_and_followed() {
    let tree = tree();
    let folder = tree.path().join("beta");
    let pair = |from: &str, to: &str| (folder.join(from), folder.join(to));
    let fill = |files: &[&str]| files.iter().for_each(|name| write(folder.join(name), name));
    let contents = |names: &[&str]| names.iter().map(|name| read(folder.join(name))).collect::<Vec<_>>();
    let denied = "z → fail: Permission denied".to_owned();
    // While the last rename fails, somebody takes the name that a had. Then b can't go back either, since a still has its
    // name.
    fill(&["a", "b", "z"]);
    let chain = [pair("a", "b"), pair("b", "c"), pair("z", "fail")];
    let mut take_a = faulty(|_, to| {
        to.ends_with("fail").then(|| write(folder.join("a"), "theirs"))?;
        Some(Errno::ACCESS)
    });
    let (done, errors) = rename_with(&mut take_a, &chain, None);
    let left: Vec<_> = chain[..2].iter().map(|(from, to)| now_at(from, to)).collect();
    assert_eq!((done, errors), (chain[..2].to_vec(), [vec![denied.clone()], left].concat()));
    assert_eq!(contents(&["a", "b", "c", "z"]), ["theirs", "a", "b", "z"]);

    // Somebody puts another file where b is by then. It isn't b, so nothing must follow it there.
    ["a", "b", "c"].iter().for_each(|name| fs::remove_file(folder.join(name)).unwrap());
    fill(&["a", "b"]);
    let mut replace_c = faulty(|_, to| {
        to.ends_with("fail").then(|| fs::rename(folder.join("c"), folder.join("elsewhere")).unwrap())?;
        write(folder.join("c"), "theirs");
        Some(Errno::ACCESS)
    });
    let (done, errors) = rename_with(&mut replace_c, &chain, None);
    let (b, c) = &chain[1];
    let changed = format!("recovery needed: {} was moved to {} and has changed there since", b.display(), c.display());
    assert_eq!((done, errors), (vec![], vec![denied, changed]));
    assert_eq!(contents(&["a", "c", "elsewhere", "z"]), ["a", "theirs", "b", "z"]);
    assert!(!exists(b));

    // A swap that gets halfway: a can't leave its hidden name again, in either direction. By a symlink, as given.
    symlink(&folder, tree.path().join("link")).unwrap();
    fill(&["a", "b"]);
    let by_link = |name: &str| tree.path().join("link").join(name);
    let swap = [(by_link("a"), by_link("b")), (by_link("b"), by_link("a"))];
    let (done, errors) = rename_with(&mut faulty(|from, _| is_hidden(from).then_some(Errno::ACCESS)), &swap, None);
    let hidden = done[0].1.clone();
    assert!(is_hidden(&hidden) && hidden.parent() == Some(&tree.path().join("link")), "{hidden:?}");
    assert_eq!(done, [(by_link("a"), hidden.clone())]);
    assert_eq!(errors, ["a → b: Permission denied".to_owned(), now_at(&by_link("a"), &hidden)]);
    assert_eq!((read(&hidden), read(folder.join("b")), exists(folder.join("a"))), ("a".into(), "b".into(), false));
    // From where undo takes it back.
    assert_eq!(rename_all(&[(hidden, by_link("a"))]).1, [""; 0]);
    assert_eq!(contents(&["a", "b"]), ["a", "b"]);
}

/// The question can be open for hours.
#[test]
fn renames_stop_at_an_entry_that_has_changed() {
    let tree = tree();
    let folder = tree.path().join("beta");
    let pair = |from: &str, to: &str| (folder.join(from), folder.join(to));
    let replace = |name: &str| {
        write(folder.join("theirs"), "theirs");
        fs::rename(folder.join(name), folder.join("kept")).unwrap();
        fs::rename(folder.join("theirs"), folder.join(name)).unwrap();
    };
    ["one", "two"].iter().for_each(|name| write(folder.join(name), name));
    let renames = [pair("one", "two"), pair("two", "five")];
    let stamps = check_renames(&renames).unwrap();
    assert_eq!(stamps, [FileStamp::of(&renames[0].0).unwrap(), FileStamp::of(&renames[1].0).unwrap()]);
    // Before the first rename.
    replace("one");
    let changed = (vec![], vec!["one has changed since".to_owned()]);
    assert_eq!(rename_unchanged(&renames, &stamps), changed);
    assert_eq!(names(&folder), ["kept", "one", "two"]);
    assert_eq!(rename_unchanged(&renames, &stamps[..0]), changed);
    fs::rename(folder.join("kept"), folder.join("one")).unwrap();

    // While two is being renamed. Their file is left alone, and two goes back.
    let mut in_between = faulty(|_, to| {
        to.ends_with("five").then(|| replace("one"));
        None
    });
    assert_eq!(rename_with(&mut in_between, &renames, None), changed);
    let contents = ["one", "kept", "two"].map(|name| read(folder.join(name)));
    assert_eq!((contents, names(&folder).len()), (["theirs", "one", "two"].map(String::from), 3));
    fs::rename(folder.join("kept"), folder.join("one")).unwrap();
    assert_eq!(rename_unchanged(&renames, &stamps), (renames.to_vec(), vec![]));
}

#[test]
fn renames_are_checked_before_anything_changes() {
    let tree = tree();
    let base = tree.path();
    let pair = |from: &str, to: &str| (base.join(from), base.join(to));
    let refused = |renames: &[(PathBuf, PathBuf)], error: &str| {
        let before = (names(base), names(base.join("alpha")));
        assert_eq!(check_renames(renames), Err(error.to_owned()));
        assert_eq!(rename_all(renames), (vec![], vec![error.to_owned()]));
        assert_eq!((names(base), names(base.join("alpha"))), before);
    };
    fs::hard_link(base.join("alpha/one.md"), base.join("hard.md")).unwrap();
    refused(&[pair("alpha/one.md", "alpha/1.md"), pair("hard.md", "h.md")], "hard.md is the same file as one.md");
    // One of them alone is a file like any other, and so is a symlink beside what it leads to.
    symlink("hard.md", base.join("soft.md")).unwrap();
    let fine = [pair("hard.md", "h.md"), pair("soft.md", "s.md")];
    assert_eq!(rename_all(&fine), (fine.to_vec(), vec![]));

    let notes = base.join("notes.md");
    refused(&[(notes.clone(), base.join(".."))], ".. is not a usable name");
    refused(&[(notes.clone(), base.join("."))], ". is not a usable name");
    refused(&[(notes.clone(), "/".into())], " is not a usable name");
    refused(&[(notes.clone(), base.join("n\0c"))], "n?c is not a usable name");
    refused(&[(notes.clone(), ":a".into())], ":a is not a usable path");
    refused(&[(notes.clone(), base.join("x/"))], &format!("{}/ is not a usable path", base.join("x").display()));
    let colon = [pair("notes.md", ":bar")];
    assert_eq!(rename_all(&colon), (colon.to_vec(), vec![]));
}

#[test]
fn a_way_has_one_spelling() {
    let tree = tree();
    let base = tree.path().canonicalize().unwrap();
    symlink("./alpha/./inner/../inner", base.join("link")).unwrap();
    let way = sys::way_to(&base.join("./link"));
    // As text: paths with and without a "." are equal.
    assert_eq!(way.real.as_os_str(), base.join("alpha/inner").as_os_str());
    let passed: Vec<_> =
        way.passed.iter().map(|(path, _)| path.as_os_str()).filter(|path| path.len() > base.as_os_str().len()).collect();
    assert_eq!(passed, [base.join("link"), base.join("alpha"), base.join("alpha/inner"), base.join("alpha/inner")]);
}

/// There a rename changes the only time that tells one file from the next.
#[test]
fn renames_in_a_circle_work_without_birth_times() {
    if let Some(root) = faults::child_root() {
        let bare = root.join("bare");
        let names = ["a", "b", "c"].map(|name| bare.join(name));
        names.iter().for_each(|path| write(path, &base_name(path)));
        assert!(names[0].metadata().unwrap().created().is_err(), "it has birth times");
        let circle: Vec<_> = (0..3).map(|i| (names[i].clone(), names[(i + 1) % 3].clone())).collect();
        let stamps = check_renames(&circle).unwrap();
        // Slowly enough for the clock to go on between two of them.
        let mut slowly = faulty(|_, _| {
            random::let_a_tick_pass();
            None
        });
        assert_eq!(rename_with(&mut slowly, &circle, Some(&stamps)), (circle.clone(), vec![]));
        assert_eq!(names.each_ref().map(read), ["c", "a", "b"].map(String::from));
        // And back again after a failure.
        let mut failing = faulty(|from, _| {
            random::let_a_tick_pass();
            (is_hidden(from) && read(from) == "c").then_some(Errno::ACCESS)
        });
        let done = rename_with(&mut failing, &circle, None).0;
        return assert_eq!(done.len(), 1, "only the hidden one is stuck");
    }
    let tree = tree();
    let bare = tree.path().join("bare");
    fs::create_dir(&bare).unwrap();
    faults::with_mounts("renames_in_a_circle_work_without_birth_times", tree.path(), &[(faults::Mount::Bare, &bare)]);
}

/// By the path alone, `mnt` has nothing to do with alpha.
#[test]
fn renames_see_through_other_mounts() {
    if let Some(root) = faults::child_root() {
        let pair = |from: &str, to: &str| (root.join(from), root.join(to));
        let refused = |renames: &[(PathBuf, PathBuf)], error: &str| {
            assert_eq!(rename_all(renames), (vec![], vec![error.to_owned()]));
            assert_eq!((names(root.join("mnt")).len(), exists(root.join("alpha/one.md"))), (2, true));
        };
        let inside = "deep.txt is inside inner, which is being renamed too";
        refused(&[pair("mnt/inner/deep.txt", "mnt/inner/d"), pair("alpha/inner", "alpha/outer")], inside);
        return refused(&[pair("mnt/one.md", "mnt/1"), pair("alpha/one.md", "alpha/2")], "one.md is the same file as one.md");
    }
    let tree = tree();
    let base = tree.path();
    fs::create_dir(base.join("mnt")).unwrap();
    let mounts = [(faults::Mount::Again(&base.join("alpha")), &*base.join("mnt"))];
    faults::with_mounts("renames_see_through_other_mounts", base, &mounts);
}

#[test]
fn renaming_hides_one_name_at_a_time_at_most() {
    let tree = tree();
    let folder = tree.path().join("beta");
    let path = |i: usize| folder.join(format!("{i:02}"));
    (0..30).for_each(|i| write(path(i), &i.to_string()));
    // The most names hidden at once.
    let run = |renames: &[(PathBuf, PathBuf)]| {
        let (now, most) = (std::cell::Cell::new(0), std::cell::Cell::new(0));
        let mut count = faulty(|from, to| {
            now.set(now.get() + i32::from(is_hidden(to)) - i32::from(is_hidden(from)));
            most.set(most.get().max(now.get()));
            None
        });
        assert_eq!(rename_with(&mut count, renames, None), (renames.to_vec(), vec![]));
        most.get()
    };
    // Everything moves up by one: a free name is always found at the end.
    let up: Vec<_> = (0..30).map(|i| (path(i), path(i + 1))).collect();
    assert_eq!(run(&up), 0);
    assert_eq!((read(path(1)), read(path(30))), ("0".into(), "29".into()));
    // One long circle, and many short ones.
    let round: Vec<_> = (1..=30).map(|i| (path(i), path(i % 30 + 1))).collect();
    assert_eq!(run(&round), 1);
    assert_eq!((read(path(1)), read(path(2))), ("29".into(), "0".into()));
    let pairs: Vec<_> = (1..=30).map(|i| (path(i), path(((i - 1) ^ 1) + 1))).collect();
    assert_eq!(run(&pairs), 1);
    assert_eq!((read(path(1)), read(path(2)), names(&folder).len()), ("0".into(), "29".into(), 30));

    // The longest names fit a hidden name too, without half a character.
    let longest = ["x".repeat(255), "ü".repeat(127), format!("a{}", "😀".repeat(63))].map(|name| folder.join(name));
    longest.iter().enumerate().for_each(|(i, path)| fs::write(path, i.to_string()).unwrap());
    let [x, u, s] = longest;
    assert_eq!(run(&[(x.clone(), u.clone()), (u.clone(), s.clone()), (s.clone(), x.clone())]), 1);
    assert_eq!([x, u, s].map(read), ["2", "0", "1"].map(String::from));
}

#[test]
fn creating_never_replaces() {
    let tree = tree();
    let base = tree.path();
    create(&base.join("new/deeper/file"), false).unwrap();
    create(&base.join("new/folder"), true).unwrap();
    assert_eq!(names(base.join("new")), ["deeper", "folder"]);
    symlink(base.join("missing"), base.join("dangling")).unwrap();
    for (name, folder) in [("notes.md", false), ("alpha", true), ("dangling", false), ("dangling", true)] {
        assert_eq!(create(&base.join(name), folder).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
    }
    assert_eq!(read(base.join("notes.md")), "# Notes\n");
    // The name is too long, which only shows once its parents exist.
    assert!(create(&base.join("made/for").join("x".repeat(300)), false).is_err());
    assert!(!exists(base.join("made")));
    assert!(create(&base.join("notes.md/below"), true).is_err());
}

#[test]
fn titles_and_summaries() {
    let tree = tree();
    let base = tree.path();
    let task = Task::start(copy(&[base.join("alpha"), base.join("notes.md")], base.join("beta/")), || {});
    assert_eq!(task.title(), "Copying 2 items to beta");
    task.wait(LIMIT);
    assert_eq!(task.summary(), "copied 2 items");
    assert_eq!(task.fraction(), 1.0);
    let task = Task::start(Job::Delete { sources: vec![base.join("notes.md")] }, || {});
    assert_eq!(task.title(), "Deleting notes.md");
    task.wait(LIMIT);
    assert_eq!(task.summary(), "deleted 1 item");
    let sources = vec![base.join("x"), base.join("y"), base.join("z")];
    let task = Task::start(Job::Move { sources, into: base.join("beta") }, || {});
    task.wait(LIMIT);
    let first = base.join("x");
    assert_eq!(task.summary(), format!("moving failed: {}: No such file or directory (+2 more, see tasks: w)", first.display()));
}

/// For tests whose tasks stand still in their turn until another task has had its own. Two of these at once could
/// take one place each and wait forever for the second.
fn hold_up_the_queue() -> MutexGuard<'static, ()> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Stops tasks until it opens. That also happens when a test fails, or its tasks would keep their places in the queue
/// and every other test would fail with it.
struct Gate(Arc<(Mutex<bool>, Condvar)>);

impl Gate {
    fn closed() -> Self {
        Self(Arc::new((Mutex::new(false), Condvar::new())))
    }
    fn wait(&self) -> impl Fn() + Send + 'static {
        let gate = Arc::clone(&self.0);
        move || drop(gate.1.wait_while(gate.0.lock().unwrap(), |open| !*open).unwrap())
    }
    fn open(&self) {
        *self.0.0.lock().unwrap() = true;
        self.0.1.notify_all();
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        self.open();
    }
}

#[test]
fn two_tasks_run_at_once_in_order() {
    let _alone = hold_up_the_queue();
    let tree = tree();
    let (sender, started) = std::sync::mpsc::channel();
    let calls = Arc::new(AtomicU64::new(0));
    let start = |name: &'static str| {
        let source = tree.path().join(name);
        write(&source, name);
        let gate = Gate::closed();
        let (sender, wait) = (sender.clone(), gate.wait());
        let calls = Arc::clone(&calls);
        let step = move |step: Step, _: &Path, _: &Cancel| {
            if step == Step::Copy {
                sender.send(name).unwrap();
                wait();
            }
        };
        let changed = move || {
            calls.fetch_add(u64::from(name == "4"), Ordering::SeqCst);
        };
        (gate, Task::start_on(host(step), copy(&[source], tree.path().join("beta")), changed))
    };
    let tasks = ["1", "2", "3", "4", "5"].map(start);
    let next = || started.recv_timeout(LIMIT).unwrap();
    let nothing_more = || assert!(started.recv_timeout(Duration::from_millis(100)).is_err());
    let mut first = [next(), next()];
    first.sort();
    assert_eq!(first, ["1", "2"]);
    nothing_more();
    // A waiting task ends as soon as it is cancelled.
    tasks[3].1.cancel();
    let cancelled = tasks[3].1.wait(LIMIT).expect("it ends without its turn");
    let nothing = Progress { state: TaskState::Cancelled, total_items: 1, ..Progress::default() };
    assert_eq!(cancelled, nothing);
    // One place becomes free after the other.
    tasks[0].0.open();
    assert_eq!(next(), "3");
    nothing_more();
    tasks[2].0.open();
    assert_eq!(next(), "5");
    for (i, (gate, task)) in tasks.iter().enumerate() {
        gate.open();
        let state = task.wait(LIMIT).unwrap().state;
        assert_eq!(state, if i == 3 { TaskState::Cancelled } else { TaskState::Done });
    }
    assert_eq!(names(tree.path().join("beta")), ["1", "2", "3", "5"]);
    // Only the call that says it has ended.
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn changes_are_reported_but_not_too_often() {
    let tree = tree();
    let base = tree.path();
    for i in 0..500 {
        write(base.join(format!("many/{i}")), "x");
    }
    let calls = Arc::new(Mutex::new(Vec::new()));
    let task = {
        let calls = Arc::clone(&calls);
        Task::start(copy(&[base.join("many")], base.join("beta")), move || {
            calls.lock().unwrap().push(std::time::Instant::now());
        })
    };
    let started = std::time::Instant::now();
    task.wait(LIMIT).unwrap();
    let took = started.elapsed();
    let deadline = std::time::Instant::now() + LIMIT;
    // The last call comes right after the task has ended.
    while calls.lock().unwrap().len() < 2 && std::time::Instant::now() < deadline {
        std::thread::yield_now();
    }
    std::thread::sleep(Duration::from_millis(20));
    let calls = calls.lock().unwrap();
    assert!(calls.len() >= 2 && calls.len() as u128 <= took.as_millis() / 100 + 3, "{} calls in {took:?}", calls.len());
    let running = &calls[..calls.len() - 1];
    assert!(running.windows(2).all(|pair| pair[1] - pair[0] >= Duration::from_millis(100)));
}

#[test]
fn a_panic_fails_the_task() {
    let tree = tree();
    let ended = run_with(copy(&[tree.path().join("notes.md")], tree.path().join("beta")), |_, _, _| panic!("made up by a test"));
    assert_eq!((ended.state, ended.errors.len()), (TaskState::Failed, 1));
}
