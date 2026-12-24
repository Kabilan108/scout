use std::io;
use std::mem::MaybeUninit;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, SyncSender, TryRecvError, channel, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rustix::event::{EventfdFlags, PollFd, PollFlags, Timespec};
use rustix::fd::OwnedFd;
use rustix::fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags};
use rustix::io::Errno;

/// A folder is reported once it has been quiet this long.
const DEBOUNCE: Duration = Duration::from_millis(120);
/// How often folders inotify can't watch are looked at.
const CHECK_UNWATCHED: Duration = Duration::from_secs(1);
/// A dead network mount can block the watcher's thread; its callers wait no longer than this.
const WATCH_WAIT: Duration = Duration::from_millis(100);
const STOP_WAIT: Duration = Duration::from_millis(500);

const EVENTS: WatchFlags = WatchFlags::ATTRIB
    .union(WatchFlags::CREATE)
    .union(WatchFlags::DELETE)
    .union(WatchFlags::MOVE)
    .union(WatchFlags::DELETE_SELF)
    .union(WatchFlags::MOVE_SELF)
    .union(WatchFlags::ONLYDIR);

/// Watches a changing set of folders and calls back, debounced, with the ones that changed.
/// The callback runs on the watcher's thread, and never after the watcher is dropped, unless
/// it was already running and takes long.
///
/// A folder that is gone, unreadable or beyond the inotify limit is checked every second instead,
/// and watched again as soon as possible. Checking sees files come, go and get renamed, but not
/// their permissions or times change.
pub struct FolderWatcher {
    requests: Option<Sender<Request>>,
    wake: Arc<OwnedFd>,
    finished: Receiver<()>,
    thread: Option<JoinHandle<()>>,
}

struct Request {
    folders: Vec<PathBuf>,
    watching: SyncSender<()>,
}

impl FolderWatcher {
    pub fn new(changed: impl Fn(Vec<PathBuf>) + Send + 'static) -> io::Result<Self> {
        Self::start(changed, true)
    }

    fn start(changed: impl Fn(Vec<PathBuf>) + Send + 'static, use_inotify: bool) -> io::Result<Self> {
        let wake = Arc::new(rustix::event::eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)?);
        let (requests, incoming) = channel();
        let (running, finished) = sync_channel(0);
        let mut worker = Worker {
            wake: Arc::clone(&wake),
            requests: incoming,
            use_inotify,
            inotify: None,
            folders: Vec::new(),
            next_check: Instant::now(),
        };
        let thread = std::thread::Builder::new().name("folder-watcher".into()).spawn(move || {
            let _running: SyncSender<()> = running;
            worker.run(&changed);
        })?;
        Ok(Self { requests: Some(requests), wake, finished, thread: Some(thread) })
    }

    /// Replaces the watched set. Changes made after this returns are reported.
    pub fn watch(&mut self, folders: &[PathBuf]) {
        let (watching, ready) = sync_channel(1);
        if let Some(requests) = &self.requests
            && requests.send(Request { folders: folders.to_vec(), watching }).is_ok()
        {
            self.wake();
            // On a timeout the worker reports the new folders once it does watch them.
            let _ready_or_late = ready.recv_timeout(WATCH_WAIT);
        }
    }

    fn wake(&self) {
        // Only a full counter can fail this, and then the thread is about to wake anyway.
        let _ = rustix::io::write(&*self.wake, &1u64.to_ne_bytes());
    }
}

impl Drop for FolderWatcher {
    fn drop(&mut self) {
        self.requests = None;
        self.wake();
        let Some(thread) = self.thread.take() else { return };
        if thread.thread().id() == std::thread::current().id() {
            return;
        }
        let _stopped_or_late = self.finished.recv_timeout(STOP_WAIT);
        if thread.is_finished() || matches!(self.finished.try_recv(), Err(TryRecvError::Disconnected)) {
            // A panic in the callback has already been printed.
            let _ = thread.join();
        }
    }
}

struct Worker {
    wake: Arc<OwnedFd>,
    requests: Receiver<Request>,
    use_inotify: bool,
    inotify: Option<OwnedFd>,
    folders: Vec<Folder>,
    next_check: Instant,
}

struct Folder {
    path: PathBuf,
    /// Two paths to the same folder share a watch.
    watch: Option<i32>,
    stamp: Option<Stamp>,
    /// When to report it.
    due: Option<Instant>,
}

/// Device, inode, and the times a change to the folder's entries moves.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp(u64, u64, [i64; 4]);

impl Stamp {
    fn of(path: &Path) -> Option<Self> {
        let stat = rustix::fs::stat(path).ok()?;
        let times = [stat.st_mtime, stat.st_mtime_nsec as i64, stat.st_ctime, stat.st_ctime_nsec as i64];
        Some(Self(stat.st_dev, stat.st_ino, times))
    }
}

impl Worker {
    fn run(&mut self, changed: &dyn Fn(Vec<PathBuf>)) {
        loop {
            self.wait();
            self.read_events();
            self.check_unwatched();
            let now = Instant::now();
            let is_due = |folder: &Folder| folder.due.is_some_and(|due| due <= now);
            // Watching again before reporting: whoever lists the folder now misses nothing later.
            for index in 0..self.folders.len() {
                if is_due(&self.folders[index]) {
                    self.watch_folder(index);
                }
            }
            if !self.take_requests() {
                return;
            }
            let ready: Vec<PathBuf> =
                self.folders.iter_mut().filter(|f| is_due(f)).map(|f| (f.due = None, f.path.clone()).1).collect();
            if !ready.is_empty() {
                changed(ready);
            }
        }
    }

    fn wait(&self) {
        let check = self.folders.iter().any(|f| f.watch.is_none()).then_some(self.next_check);
        let until = self.folders.iter().filter_map(|f| f.due).chain(check).min();
        let timeout = until.map(|at| at.saturating_duration_since(Instant::now()));
        let timeout = timeout.map(|t| Timespec { tv_sec: t.as_secs().cast_signed(), tv_nsec: t.subsec_nanos().into() });
        let mut sources = vec![PollFd::new(&*self.wake, PollFlags::IN)];
        sources.extend(self.inotify.as_ref().map(|i| PollFd::new(i, PollFlags::IN)));
        match rustix::event::poll(&mut sources, timeout.as_ref()) {
            Ok(_) | Err(Errno::INTR) => {}
            // Out of memory, most likely. Don't spin.
            Err(_) => std::thread::sleep(DEBOUNCE),
        }
        let _ = rustix::io::read(&*self.wake, &mut [0; 8]);
    }

    /// Returns false once the watcher is dropped.
    fn take_requests(&mut self) -> bool {
        loop {
            let request = match self.requests.try_recv() {
                Ok(request) => request,
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => return false,
            };
            let mut old = std::mem::take(&mut self.folders);
            let mut added = Vec::new();
            for path in request.folders {
                if self.folders.iter().any(|f| f.path == path) {
                    continue;
                }
                match old.iter().position(|f| f.path == path) {
                    Some(at) => self.folders.push(old.swap_remove(at)),
                    None => {
                        added.push(self.folders.len());
                        self.folders.push(Folder { path, watch: None, stamp: None, due: None });
                    }
                }
            }
            for index in &added {
                self.watch_folder(*index);
            }
            for watch in old.iter().filter_map(|f| f.watch) {
                self.release(watch);
            }
            if request.watching.send(()).is_err() {
                for index in added {
                    self.folders[index].due = Some(Instant::now());
                }
            }
        }
    }

    /// Watches what is at the folder's path now, which may not be what was there before.
    fn watch_folder(&mut self, index: usize) {
        if self.inotify.is_none() && self.use_inotify {
            self.inotify = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).ok();
        }
        let folder = &mut self.folders[index];
        let watch = self.inotify.as_ref().and_then(|i| inotify::add_watch(i, &folder.path, EVENTS).ok());
        folder.stamp = Stamp::of(&folder.path);
        let old = std::mem::replace(&mut folder.watch, watch);
        if let Some(old) = old
            && Some(old) != watch
        {
            self.release(old);
        }
    }

    fn release(&self, watch: i32) {
        if let Some(inotify) = &self.inotify
            && self.folders.iter().all(|f| f.watch != Some(watch))
        {
            // Fails when the folder is gone, which removed the watch already.
            let _ = inotify::remove_watch(inotify, watch);
        }
    }

    fn check_unwatched(&mut self) {
        let now = Instant::now();
        if now < self.next_check {
            return;
        }
        self.next_check = now + CHECK_UNWATCHED;
        for index in 0..self.folders.len() {
            let Folder { watch: None, due: None, stamp: before, .. } = self.folders[index] else { continue };
            self.watch_folder(index);
            let folder = &mut self.folders[index];
            if folder.watch.is_some() || folder.stamp != before {
                folder.due = Some(now);
            }
        }
    }

    fn read_events(&mut self) {
        let Some(inotify) = &self.inotify else { return };
        let due = Some(Instant::now() + DEBOUNCE);
        let mut buffer = [MaybeUninit::uninit(); 16 * 1024];
        let mut reader = inotify::Reader::new(inotify, &mut buffer);
        loop {
            let event = match reader.next() {
                Ok(event) => event,
                Err(Errno::AGAIN | Errno::INTR) => return,
                Err(_) => break,
            };
            let what = event.events();
            if what.contains(ReadFlags::QUEUE_OVERFLOW) {
                self.folders.iter_mut().for_each(|f| f.due = due);
            }
            // A shell sitting in a deleted folder keeps it alive and silent, and folders below a
            // renamed one hear nothing either. The folder above tells.
            let mut replaced = Vec::new();
            for folder in self.folders.iter_mut().filter(|f| f.watch == Some(event.wd())) {
                folder.due = due;
                if what.contains(ReadFlags::MOVE_SELF) {
                    replaced.push(folder.path.clone());
                } else if let Some(name) = event.file_name()
                    && what.intersects(ReadFlags::CREATE | ReadFlags::DELETE | ReadFlags::MOVED_FROM | ReadFlags::MOVED_TO)
                {
                    replaced.push(folder.path.join(std::ffi::OsStr::from_bytes(name.to_bytes())));
                }
            }
            for folder in &mut self.folders {
                if replaced.iter().any(|path| folder.path.starts_with(path)) {
                    folder.due = due;
                }
            }
            if reader.is_buffer_empty() {
                return;
            }
        }
        // Reading an inotify should never fail. Fall back to checking, which also starts a new one.
        self.inotify = None;
        self.folders.iter_mut().for_each(|f| (f.watch, f.due) = (None, due));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::mpsc::RecvTimeoutError;

    const SOON: Duration = Duration::from_secs(5);
    const QUIET: Duration = Duration::from_millis(400);

    struct Watched {
        watcher: FolderWatcher,
        reports: Receiver<Vec<PathBuf>>,
    }

    impl Watched {
        fn new(folders: &[&Path], use_inotify: bool) -> Self {
            let (send, reports) = channel();
            let mut watcher = FolderWatcher::start(move |paths| send.send(paths).unwrap(), use_inotify).unwrap();
            watcher.watch(&folders.iter().map(|f| f.to_path_buf()).collect::<Vec<_>>());
            Self { watcher, reports }
        }
        fn expect(&self, folder: &Path) {
            let deadline = Instant::now() + SOON;
            while let Ok(paths) = self.reports.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                if paths.iter().any(|p| p == folder) {
                    return;
                }
            }
            panic!("no report of {folder:?}");
        }
        fn expect_quiet(&self) {
            assert_eq!(self.reports.recv_timeout(QUIET), Err(RecvTimeoutError::Timeout));
        }
        fn settle(&self) {
            while self.reports.recv_timeout(QUIET).is_ok() {}
        }
    }

    #[test]
    fn reports_a_burst_of_changes_once() {
        let dir = tempfile::tempdir().unwrap();
        let watched = Watched::new(&[dir.path()], true);
        watched.expect_quiet();
        for i in 0..50 {
            fs::write(dir.path().join(i.to_string()), "").unwrap();
        }
        assert_eq!(watched.reports.recv_timeout(SOON).unwrap(), [dir.path()]);
        watched.expect_quiet();
        fs::rename(dir.path().join("1"), dir.path().join("one")).unwrap();
        watched.expect(dir.path());
        fs::remove_file(dir.path().join("one")).unwrap();
        watched.expect(dir.path());
        fs::set_permissions(dir.path().join("2"), PermissionsExt::from_mode(0o600)).unwrap();
        watched.expect(dir.path());
    }

    #[test]
    fn replacing_the_set_forgets_the_old_folders() {
        let dir = tempfile::tempdir().unwrap();
        let [a, b, c] = ["a", "b", "c"].map(|n| dir.path().join(n));
        for folder in [&a, &b, &c] {
            fs::create_dir(folder).unwrap();
        }
        let mut watched = Watched::new(&[&a, &b], true);
        watched.watcher.watch(&[b.clone(), c.clone(), b.clone()]);
        fs::write(a.join("x"), "").unwrap();
        watched.expect_quiet();
        fs::write(b.join("x"), "").unwrap();
        assert_eq!(watched.reports.recv_timeout(SOON).unwrap(), [b]);
        fs::write(c.join("x"), "").unwrap();
        assert_eq!(watched.reports.recv_timeout(SOON).unwrap(), [c]);
    }

    #[test]
    fn follows_the_path_when_the_folder_is_deleted_and_recreated() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(std::ffi::OsStr::from_bytes(b"caf\xe9"));
        fs::create_dir(&folder).unwrap();
        let watched = Watched::new(&[&folder], true);
        fs::remove_dir(&folder).unwrap();
        watched.expect(&folder);
        watched.expect_quiet();
        fs::create_dir(&folder).unwrap();
        watched.expect(&folder);
        watched.settle();
        fs::write(folder.join("x"), "").unwrap();
        watched.expect(&folder);
    }

    #[test]
    fn follows_the_path_when_the_folder_is_renamed() {
        let dir = tempfile::tempdir().unwrap();
        let (folder, below, away) = (dir.path().join("a"), dir.path().join("a/b"), dir.path().join("away"));
        fs::create_dir_all(&below).unwrap();
        let watched = Watched::new(&[&folder, &below], true);
        fs::rename(&folder, &away).unwrap();
        let mut reported = watched.reports.recv_timeout(SOON).unwrap();
        reported.sort();
        assert_eq!(reported, [folder.clone(), below.clone()]);
        fs::write(away.join("x"), "").unwrap();
        fs::write(away.join("b/x"), "").unwrap();
        watched.expect_quiet();
        fs::create_dir_all(&below).unwrap();
        watched.expect(&below);
        watched.settle();
        fs::write(below.join("y"), "").unwrap();
        watched.expect(&below);
    }

    #[test]
    fn notices_a_deleted_folder_something_still_holds_open() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("a");
        fs::create_dir(&folder).unwrap();
        let held = fs::File::open(&folder).unwrap();
        let watched = Watched::new(&[dir.path(), &folder], true);
        fs::remove_dir(&folder).unwrap();
        fs::create_dir(&folder).unwrap();
        watched.expect(&folder);
        watched.settle();
        fs::write(folder.join("x"), "").unwrap();
        watched.expect(&folder);
        drop(held);
    }

    #[test]
    fn picks_up_folders_that_become_readable_or_appear() {
        let dir = tempfile::tempdir().unwrap();
        let (locked, missing) = (dir.path().join("locked"), dir.path().join("missing"));
        fs::create_dir(&locked).unwrap();
        fs::set_permissions(&locked, PermissionsExt::from_mode(0o000)).unwrap();
        let watched = Watched::new(&[&locked, &missing], true);
        fs::create_dir(&missing).unwrap();
        watched.expect(&missing);
        if nix::unistd::geteuid().is_root() {
            println!("skipped the unreadable folder: root can read any");
            return;
        }
        fs::set_permissions(&locked, PermissionsExt::from_mode(0o700)).unwrap();
        watched.expect(&locked);
        watched.settle();
        fs::write(locked.join("x"), "").unwrap();
        watched.expect(&locked);
    }

    #[test]
    fn checks_folders_itself_when_inotify_is_used_up() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("a");
        fs::create_dir(&folder).unwrap();
        let watched = Watched::new(&[&folder], false);
        watched.settle();
        fs::write(folder.join("x"), "").unwrap();
        watched.expect(&folder);
        fs::remove_dir_all(&folder).unwrap();
        watched.expect(&folder);
        fs::create_dir(&folder).unwrap();
        watched.expect(&folder);
    }

    #[test]
    fn two_paths_to_one_folder_both_report() {
        let dir = tempfile::tempdir().unwrap();
        let (folder, link) = (dir.path().join("a"), dir.path().join("link"));
        fs::create_dir(&folder).unwrap();
        symlink("a", &link).unwrap();
        let mut watched = Watched::new(&[&folder, &link], true);
        fs::write(folder.join("x"), "").unwrap();
        assert_eq!(watched.reports.recv_timeout(SOON).unwrap(), [folder.clone(), link.clone()]);
        watched.watcher.watch(std::slice::from_ref(&link));
        fs::write(folder.join("y"), "").unwrap();
        assert_eq!(watched.reports.recv_timeout(SOON).unwrap(), [link]);
    }

    #[test]
    fn dropping_it_stops_the_thread() {
        let dir = tempfile::tempdir().unwrap();
        let watched = Watched::new(&[dir.path()], true);
        fs::write(dir.path().join("x"), "").unwrap();
        let Watched { watcher, reports } = watched;
        let started = Instant::now();
        drop(watcher);
        assert!(started.elapsed() < STOP_WAIT);
        // The callback, and its sender with it, went when the thread ended.
        assert_eq!(reports.try_recv(), Err(TryRecvError::Disconnected));
    }
}
