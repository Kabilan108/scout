use std::ffi::{OsStr, OsString};
use std::io;
use std::mem::MaybeUninit;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rustix::event::{EventfdFlags, PollFd, PollFlags, Timespec};
use rustix::fd::OwnedFd;
use rustix::fs::FileType;
use rustix::fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags};
use rustix::io::Errno;

/// A folder is reported once it has been quiet this long.
const DEBOUNCE: Duration = Duration::from_millis(120);
/// How soon folders inotify can't watch are looked at, and how rarely once nothing happens there.
const FIRST_CHECK: Duration = Duration::from_secs(1);
const SLOWEST_CHECK: Duration = Duration::from_secs(8);
/// As many symlinks as the kernel follows in one path.
const MAX_LINKS: usize = 40;

const EVENTS: WatchFlags = WatchFlags::ATTRIB
    .union(WatchFlags::CREATE)
    .union(WatchFlags::DELETE)
    .union(WatchFlags::MOVE)
    .union(WatchFlags::DELETE_SELF)
    .union(WatchFlags::MOVE_SELF)
    .union(WatchFlags::ONLYDIR);

/// Watches a changing set of folders and calls back, debounced, with the ones that changed.
///
/// Every folder added to the set is also reported once, without delay, when watching it starts.
/// Changes from then on are reported, earlier ones are not. So list a folder when it is reported:
/// listing it before that as well shows it sooner, but may miss a change.
///
/// It is the path that is watched. When a symlink or a folder on the way is replaced, the folder
/// now at the path is reported and watched. A folder that is gone, unreadable or beyond the
/// inotify limit is checked every few seconds instead. Checking sees files come, go and get
/// renamed, but not their permissions or times change.
///
/// The callback runs on the watcher's thread and may call [`FolderWatcher::watch`]. One that is
/// running when the watcher is dropped finishes; no other follows.
pub struct FolderWatcher {
    shared: Arc<Shared>,
}

struct Shared {
    slot: Mutex<Slot>,
    wake: OwnedFd,
}

#[derive(Default)]
struct Slot {
    /// The newest set asked for, until the thread takes it.
    wanted: Option<Vec<PathBuf>>,
    stopped: bool,
}

type OpenInotify = Box<dyn FnMut() -> rustix::io::Result<OwnedFd> + Send>;

impl FolderWatcher {
    pub fn new(changed: impl Fn(Vec<PathBuf>) + Send + 'static) -> io::Result<Self> {
        let mut worker = Worker::new(Box::new(open_inotify))?;
        let shared = Arc::clone(&worker.shared);
        // Not joined: a dead network mount can hold the thread for minutes.
        std::thread::Builder::new().name("folder-watcher".into()).spawn(move || worker.run(&changed))?;
        Ok(Self { shared })
    }

    /// Replaces the watched set. Never waits, so it is safe on the UI thread. Of several sets
    /// given while the watcher is busy, only the last is looked at.
    pub fn watch(&self, folders: &[PathBuf]) {
        self.shared.tell(|slot| slot.wanted = Some(folders.to_vec()));
    }
}

impl Drop for FolderWatcher {
    fn drop(&mut self) {
        self.shared.tell(|slot| slot.stopped = true);
    }
}

fn open_inotify() -> rustix::io::Result<OwnedFd> {
    inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)
}

impl Shared {
    fn slot(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn tell(&self, change: impl FnOnce(&mut Slot)) {
        change(&mut self.slot());
        // Only a full counter can fail this, and then the thread is about to wake anyway.
        let _ = rustix::io::write(&self.wake, &1u64.to_ne_bytes());
    }

    fn has_news(&self) -> bool {
        let slot = self.slot();
        slot.stopped || slot.wanted.is_some()
    }
}

struct Worker {
    shared: Arc<Shared>,
    open_inotify: OpenInotify,
    inotify: Option<OwnedFd>,
    folders: Vec<Folder>,
    #[cfg(test)]
    times_watched: usize,
}

struct Folder {
    path: PathBuf,
    /// Folders reached by several paths share a watch.
    watch: Option<i32>,
    route: Vec<Step>,
    stamp: Option<Stamp>,
    /// When to report it.
    due: Option<Instant>,
    check: Option<Check>,
}

/// A name the path leads through, symlinks included, and the watch on the folder holding it.
struct Step {
    watch: i32,
    name: OsString,
}

struct Check {
    at: Instant,
    every: Duration,
}

/// What a check compares: where the path leads, and the times a change to the entries moves.
#[derive(Clone, PartialEq, Eq)]
struct Stamp {
    target: PathBuf,
    device: u64,
    inode: u64,
    times: [i64; 4],
}

impl Stamp {
    fn of(target: PathBuf) -> Option<Self> {
        let stat = rustix::fs::stat(&target).ok()?;
        let times = [stat.st_mtime, stat.st_mtime_nsec as i64, stat.st_ctime, stat.st_ctime_nsec as i64];
        let is_folder = FileType::from_raw_mode(stat.st_mode).is_dir();
        is_folder.then_some(Self { target, device: stat.st_dev, inode: stat.st_ino, times })
    }
}

impl Folder {
    fn watches(&self) -> impl Iterator<Item = i32> {
        self.watch.into_iter().chain(self.route.iter().map(|step| step.watch))
    }

    fn concerns(&self, watch: i32, name: Option<&OsStr>) -> bool {
        self.watch == Some(watch) || self.route.iter().any(|s| s.watch == watch && name.is_none_or(|name| s.name == name))
    }
}

impl Worker {
    fn new(open_inotify: OpenInotify) -> io::Result<Self> {
        let wake = rustix::event::eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)?;
        Ok(Self {
            shared: Arc::new(Shared { slot: Mutex::default(), wake }),
            open_inotify,
            inotify: None,
            folders: Vec::new(),
            #[cfg(test)]
            times_watched: 0,
        })
    }

    fn run(&mut self, changed: &dyn Fn(Vec<PathBuf>)) {
        loop {
            self.wait();
            let Some(ready) = self.pass(Instant::now()) else { return };
            if !ready.is_empty() {
                changed(ready);
            }
        }
    }

    fn wait(&self) {
        let until = self.folders.iter().flat_map(|f| [f.due, f.check.as_ref().map(|c| c.at)]).flatten().min();
        let timeout = until.map(|at| at.saturating_duration_since(Instant::now()));
        let timeout = timeout.map(|t| Timespec { tv_sec: t.as_secs().cast_signed(), tv_nsec: t.subsec_nanos().into() });
        let mut sources = vec![PollFd::new(&self.shared.wake, PollFlags::IN)];
        sources.extend(self.inotify.as_ref().map(|i| PollFd::new(i, PollFlags::IN)));
        match rustix::event::poll(&mut sources, timeout.as_ref()) {
            Ok(_) | Err(Errno::INTR) => {}
            // Out of memory, most likely. Don't spin.
            Err(_) => std::thread::sleep(DEBOUNCE),
        }
        let _ = rustix::io::read(&self.shared.wake, &mut [0; 8]);
    }

    /// Returns the folders to report, or `None` once the watcher is dropped. Any step here can
    /// hang on a dead mount, so it gives up as soon as another set is wanted.
    fn pass(&mut self, now: Instant) -> Option<Vec<PathBuf>> {
        if !self.take_request(now) {
            return None;
        }
        self.read_events(now);
        let mut tried_inotify = false;
        for index in 0..self.folders.len() {
            let folder = &self.folders[index];
            let is_check = folder.check.as_ref().is_some_and(|c| c.at <= now);
            if !is_check && folder.due.is_none_or(|due| due > now) {
                continue;
            }
            if self.shared.has_news() {
                return Some(Vec::new());
            }
            if self.inotify.is_none() && !tried_inotify {
                tried_inotify = true;
                self.inotify = (self.open_inotify)().ok();
            }
            // Watching again before reporting: whoever lists the folder now misses nothing later.
            let changed = self.watch_folder(index, now);
            if is_check && changed {
                self.folders[index].due.get_or_insert(now);
            }
        }
        if self.shared.has_news() {
            return Some(Vec::new());
        }
        let ready = self.folders.iter_mut().filter(|f| f.due.is_some_and(|due| due <= now));
        Some(ready.map(|f| (f.due = None, f.path.clone()).1).collect())
    }

    fn take_request(&mut self, now: Instant) -> bool {
        let wanted = {
            let mut slot = self.shared.slot();
            if slot.stopped {
                return false;
            }
            slot.wanted.take()
        };
        let Some(wanted) = wanted else { return true };
        let mut old = std::mem::take(&mut self.folders);
        for path in wanted {
            if self.folders.iter().any(|f| f.path == path) {
                continue;
            }
            self.folders.push(match old.iter().position(|f| f.path == path) {
                Some(at) => old.swap_remove(at),
                None => Folder { path, watch: None, route: Vec::new(), stamp: None, due: Some(now), check: None },
            });
        }
        self.release(old.iter().flat_map(Folder::watches));
        true
    }

    /// Watches what is at the folder's path now, which may not be what was there before. Returns
    /// whether it changed since the last time.
    fn watch_folder(&mut self, index: usize, now: Instant) -> bool {
        #[cfg(test)]
        {
            self.times_watched += 1;
        }
        let path = self.folders[index].path.clone();
        let (route, target, sees_links) = self.follow(&path);
        let watch = self.add_watch(&path);
        let stamp = Stamp::of(target);

        let folder = &mut self.folders[index];
        let changed = folder.stamp != stamp;
        folder.stamp = stamp;
        let every = match &folder.check {
            Some(check) if !changed => (check.every * 2).min(SLOWEST_CHECK),
            _ => FIRST_CHECK,
        };
        folder.check = (watch.is_none() || !sees_links).then_some(Check { at: now + every, every });
        let old_watch = std::mem::replace(&mut folder.watch, watch);
        let old_route = std::mem::replace(&mut folder.route, route);
        self.release(old_watch.into_iter().chain(old_route.into_iter().map(|step| step.watch)));
        changed
    }

    /// Watches every folder the path leads through, then reads what is there, so that no
    /// replacement goes unseen. Returns where the path leads, and whether all links are watched.
    fn follow(&self, path: &Path) -> (Vec<Step>, PathBuf, bool) {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
        let names = |path: &Path| path.components().rev().map(|c| c.as_os_str().to_owned()).collect::<Vec<_>>();
        let mut ahead = names(&path);
        let mut at = PathBuf::new();
        let mut route = Vec::new();
        let mut links = 0;
        let mut sees_links = true;
        while let Some(name) = ahead.pop() {
            match name.as_bytes() {
                b"/" => at = PathBuf::from("/"),
                b"." => {}
                b".." => _ = at.pop(),
                _ => {
                    let watch = self.add_watch(&at);
                    at.push(&name);
                    route.extend(watch.map(|watch| Step { watch, name }));
                    if links < MAX_LINKS
                        && let Ok(target) = rustix::fs::readlink(&at, Vec::new())
                    {
                        links += 1;
                        sees_links &= watch.is_some();
                        at.pop();
                        ahead.extend(names(Path::new(&OsString::from_vec(target.into_bytes()))));
                    }
                }
            }
        }
        (route, at, sees_links)
    }

    fn add_watch(&self, folder: &Path) -> Option<i32> {
        inotify::add_watch(self.inotify.as_ref()?, folder, EVENTS).ok()
    }

    fn release(&self, watches: impl Iterator<Item = i32>) {
        let Some(inotify) = &self.inotify else { return };
        for watch in watches {
            if !self.folders.iter().any(|f| f.watches().any(|w| w == watch)) {
                // Fails when the folder is gone, which removed the watch already.
                let _ = inotify::remove_watch(inotify, watch);
            }
        }
    }

    fn read_events(&mut self, now: Instant) {
        let Some(inotify) = &self.inotify else { return };
        let due = Some(now + DEBOUNCE);
        let mut buffer = [MaybeUninit::uninit(); 16 * 1024];
        let mut reader = inotify::Reader::new(inotify, &mut buffer);
        loop {
            let event = match reader.next() {
                Ok(event) => event,
                Err(Errno::AGAIN | Errno::INTR) => return,
                Err(_) => break,
            };
            let lost_some = event.events().contains(ReadFlags::QUEUE_OVERFLOW);
            let name = event.file_name().map(|name| OsStr::from_bytes(name.to_bytes()));
            for folder in self.folders.iter_mut().filter(|f| lost_some || f.concerns(event.wd(), name)) {
                folder.due = due;
            }
            if reader.is_buffer_empty() {
                return;
            }
        }
        // Reading an inotify should never fail. Start over with a new one.
        self.inotify = None;
        for folder in &mut self.folders {
            folder.watch = None;
            folder.route.clear();
            folder.due = due;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{RecvTimeoutError, channel};

    const SOON: Duration = Duration::from_secs(5);
    const QUIET: Duration = Duration::from_millis(400);

    /// A worker without its thread, on a clock the test moves. The kernel queues inotify events
    /// before the call that caused them returns, so nothing here waits.
    struct Stepped {
        worker: Worker,
        now: Instant,
    }

    impl Stepped {
        fn new(folders: &[&Path]) -> Self {
            Self::with(folders, Box::new(open_inotify))
        }
        fn with(folders: &[&Path], open_inotify: OpenInotify) -> Self {
            let mut stepped = Self { worker: Worker::new(open_inotify).unwrap(), now: Instant::now() };
            assert_eq!(stepped.watch(folders), folders, "every folder is reported when watching starts");
            stepped
        }
        fn watch(&mut self, folders: &[&Path]) -> Vec<PathBuf> {
            self.worker.shared.tell(|slot| slot.wanted = Some(folders.iter().map(|f| f.to_path_buf()).collect()));
            self.after(Duration::ZERO)
        }
        fn after(&mut self, time: Duration) -> Vec<PathBuf> {
            self.now += time;
            self.worker.pass(self.now).unwrap()
        }
        /// What is reported for everything that happened up to now.
        fn reported(&mut self) -> Vec<PathBuf> {
            while self.worker.inotify.as_ref().is_some_and(|i| {
                rustix::event::poll(&mut [PollFd::new(i, PollFlags::IN)], Some(&Timespec::default())).unwrap() > 0
            }) {
                assert!(self.after(Duration::ZERO).is_empty(), "reported before it was quiet");
            }
            self.after(DEBOUNCE)
        }
    }

    fn no_inotify() -> OpenInotify {
        Box::new(|| Err(Errno::MFILE))
    }

    fn touch(folder: &Path) {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        fs::write(folder.join(format!("new{}", COUNT.fetch_add(1, Ordering::Relaxed))), "").unwrap();
    }

    fn folders<const N: usize>(root: &Path, names: [&str; N]) -> [PathBuf; N] {
        names.map(|name| {
            fs::create_dir_all(root.join(name)).unwrap();
            root.join(name)
        })
    }

    const NOTHING: [PathBuf; 0] = [];

    #[test]
    fn reports_a_burst_of_changes_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut watched = Stepped::new(&[dir.path()]);
        assert_eq!(watched.reported(), NOTHING);
        (0..50).for_each(|_| touch(dir.path()));
        assert_eq!(watched.reported(), [dir.path()]);
        assert_eq!(watched.reported(), NOTHING);
        fs::write(dir.path().join("a"), "").unwrap();
        assert_eq!(watched.reported(), [dir.path()]);
        fs::set_permissions(dir.path().join("a"), PermissionsExt::from_mode(0o600)).unwrap();
        assert_eq!(watched.reported(), [dir.path()]);
        fs::rename(dir.path().join("a"), dir.path().join("b")).unwrap();
        assert_eq!(watched.reported(), [dir.path()]);
        fs::remove_file(dir.path().join("b")).unwrap();
        assert_eq!(watched.reported(), [dir.path()]);
    }

    #[test]
    fn replacing_the_set_forgets_the_old_folders() {
        let dir = tempfile::tempdir().unwrap();
        let [a, b, c] = folders(dir.path(), ["a", "b", "c"]);
        let mut watched = Stepped::new(&[&a, &b]);
        assert_eq!(watched.watch(&[&b, &c, &b]), std::slice::from_ref(&c));
        touch(&a);
        assert_eq!(watched.reported(), NOTHING);
        touch(&b);
        assert_eq!(watched.reported(), [b]);
        touch(&c);
        assert_eq!(watched.reported(), [c]);
    }

    #[test]
    fn follows_the_path_when_the_folder_is_deleted_and_recreated() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(OsStr::from_bytes(b"caf\xe9"));
        fs::create_dir(&folder).unwrap();
        let mut watched = Stepped::new(&[&folder]);
        fs::remove_dir(&folder).unwrap();
        assert_eq!(watched.reported(), [folder.as_path()]);
        fs::create_dir(&folder).unwrap();
        assert_eq!(watched.reported(), [folder.as_path()]);
        touch(&folder);
        assert_eq!(watched.reported(), [folder.as_path()]);
    }

    #[test]
    fn follows_the_path_when_a_folder_on_the_way_is_renamed() {
        let dir = tempfile::tempdir().unwrap();
        let [below] = folders(dir.path(), ["a/b"]);
        let away = dir.path().join("away");
        let mut watched = Stepped::new(&[&below]);
        fs::rename(dir.path().join("a"), &away).unwrap();
        assert_eq!(watched.reported(), [below.as_path()]);
        touch(&away.join("b"));
        assert_eq!(watched.reported(), NOTHING);
        fs::create_dir_all(&below).unwrap();
        assert_eq!(watched.reported(), [below.as_path()]);
        touch(&below);
        assert_eq!(watched.reported(), [below]);
    }

    #[test]
    fn notices_a_deleted_folder_something_still_holds_open() {
        let dir = tempfile::tempdir().unwrap();
        let [folder] = folders(dir.path(), ["a"]);
        let held = fs::File::open(&folder).unwrap();
        let mut watched = Stepped::new(&[&folder]);
        fs::remove_dir(&folder).unwrap();
        fs::create_dir(&folder).unwrap();
        assert_eq!(watched.reported(), [folder.as_path()]);
        touch(&folder);
        assert_eq!(watched.reported(), [folder]);
        drop(held);
    }

    #[test]
    fn follows_symlinks_when_they_change() {
        let dir = tempfile::tempdir().unwrap();
        let [old, new, _, _] = folders(dir.path(), ["old", "new", "old/sub", "new/sub"]);
        let relink = |to: &str, name: &str| {
            symlink(to, dir.path().join("next")).unwrap();
            fs::rename(dir.path().join("next"), dir.path().join(name)).unwrap();
        };
        relink("old", "second");
        relink("second", "first");
        let paths = [dir.path().join("first"), dir.path().join("first/sub")];
        for use_inotify in [true, false] {
            relink("old", "second");
            let open: OpenInotify = if use_inotify { Box::new(open_inotify) } else { no_inotify() };
            let mut watched = Stepped::with(&[&paths[0], &paths[1]], open);
            let next = |watched: &mut Stepped| if use_inotify { watched.reported() } else { watched.after(FIRST_CHECK) };
            relink("new", "second");
            assert_eq!(next(&mut watched), paths);
            touch(&old);
            touch(&old.join("sub"));
            assert_eq!(next(&mut watched), NOTHING);
            touch(&new);
            touch(&new.join("sub"));
            watched.now += FIRST_CHECK;
            assert_eq!(next(&mut watched), paths);
        }
    }

    #[test]
    fn follows_a_folder_replaced_by_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let [folder, target] = folders(dir.path(), ["a", "b"]);
        let mut watched = Stepped::new(&[&folder]);
        fs::rename(&folder, dir.path().join("away")).unwrap();
        symlink("b", &folder).unwrap();
        assert_eq!(watched.reported(), [folder.as_path()]);
        touch(&target);
        assert_eq!(watched.reported(), [folder]);
        touch(&dir.path().join("away"));
        assert_eq!(watched.reported(), NOTHING);
    }

    #[test]
    fn a_link_to_a_file_is_not_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (file, link) = (dir.path().join("file"), dir.path().join("link"));
        fs::write(&file, "").unwrap();
        symlink("file", &link).unwrap();
        let mut watched = Stepped::new(&[&link]);
        fs::write(&file, "longer").unwrap();
        assert_eq!(watched.after(FIRST_CHECK), NOTHING);
        fs::remove_file(&link).unwrap();
        fs::create_dir(&link).unwrap();
        assert_eq!(watched.reported(), [link]);
    }

    #[test]
    fn a_link_to_itself_ends() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("loop");
        symlink("loop", &link).unwrap();
        let mut watched = Stepped::new(&[&link]);
        fs::remove_file(&link).unwrap();
        assert_eq!(watched.reported(), [link]);
    }

    #[test]
    fn picks_up_folders_that_become_readable_or_appear() {
        let dir = tempfile::tempdir().unwrap();
        let [locked] = folders(dir.path(), ["locked"]);
        let missing = dir.path().join("not/yet");
        fs::set_permissions(&locked, PermissionsExt::from_mode(0o000)).unwrap();
        let mut watched = Stepped::new(&[&locked, &missing]);
        fs::create_dir_all(&missing).unwrap();
        assert_eq!(watched.reported(), [missing]);
        fs::set_permissions(&locked, PermissionsExt::from_mode(0o700)).unwrap();
        assert_eq!(watched.reported(), std::slice::from_ref(&locked));
        touch(&locked);
        assert_eq!(watched.reported(), [locked]);
    }

    #[test]
    fn two_paths_to_one_folder_both_report() {
        let dir = tempfile::tempdir().unwrap();
        let [folder] = folders(dir.path(), ["a"]);
        let link = dir.path().join("link");
        symlink("a", &link).unwrap();
        let mut watched = Stepped::new(&[&folder, &link]);
        touch(&folder);
        assert_eq!(watched.reported(), [folder.as_path(), link.as_path()]);
        watched.watch(&[&link]);
        touch(&folder);
        assert_eq!(watched.reported(), [link]);
    }

    #[test]
    fn checks_folders_itself_when_inotify_is_used_up() {
        let dir = tempfile::tempdir().unwrap();
        let [folder] = folders(dir.path(), ["a"]);
        let mut watched = Stepped::with(&[&folder], no_inotify());
        let mut change = |what: &dyn Fn()| {
            // Longer than a tick of the clock that stamps files, which two changes could share.
            std::thread::sleep(Duration::from_millis(20));
            what();
            assert_eq!(watched.after(FIRST_CHECK), [folder.as_path()]);
        };
        change(&|| touch(&folder));
        change(&|| fs::remove_dir_all(&folder).unwrap());
        change(&|| fs::create_dir(&folder).unwrap());
    }

    #[test]
    fn checks_less_and_less_often_until_something_happens() {
        let dir = tempfile::tempdir().unwrap();
        let [watchable, folder] = folders(dir.path(), ["a", "b"]);
        let mut watched = Stepped::with(&[&watchable], Box::new(open_inotify));
        watched.after(Duration::from_secs(3600));
        watched.watch(&[&watchable, &dir.path().join("missing")]);
        let next = |w: &Stepped| w.worker.folders.iter().find_map(|f| f.check.as_ref()).unwrap().at - w.now;
        assert_eq!(next(&watched), FIRST_CHECK, "the clock starts with the first folder that needs it");

        let mut watched = Stepped::with(&[&folder], no_inotify());
        let mut waits = Vec::new();
        for _ in 0..5 {
            waits.push(next(&watched).as_secs());
            assert_eq!(watched.after(next(&watched)), NOTHING);
        }
        assert_eq!(waits, [1, 2, 4, 8, 8]);
        touch(&folder);
        assert_eq!(watched.after(next(&watched)), [folder]);
        assert_eq!(next(&watched), FIRST_CHECK);
    }

    #[test]
    fn a_pass_watches_each_folder_and_opens_inotify_at_most_once() {
        let dir = tempfile::tempdir().unwrap();
        let [a, b, c] = folders(dir.path(), ["a", "b", "c"]);
        let opened = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&opened);
        let failing = move || {
            count.fetch_add(1, Ordering::Relaxed);
            Err(Errno::MFILE)
        };
        let mut watched = Stepped::with(&[&a, &b, &c], Box::new(failing));
        assert_eq!((opened.load(Ordering::Relaxed), watched.worker.times_watched), (1, 3));
        touch(&a);
        assert_eq!(watched.after(FIRST_CHECK), [a]);
        assert_eq!((opened.load(Ordering::Relaxed), watched.worker.times_watched), (2, 6));
    }

    #[test]
    fn reports_every_folder_when_the_kernel_drops_events() {
        let limit: usize = fs::read_to_string("/proc/sys/fs/inotify/max_queued_events").unwrap().trim().parse().unwrap();
        if limit > 1_000_000 {
            println!("skipped: this machine queues {limit} events");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let [busy, quiet] = folders(dir.path(), ["busy", "quiet"]);
        let files = ["one", "two"].map(|name| fs::File::create(busy.join(name)).unwrap());
        let mut watched = Stepped::new(&[&busy, &quiet]);
        // Two files in turn, as the kernel merges an event with an equal one before it.
        for file in files.iter().cycle().take(limit + 10) {
            rustix::fs::fchmod(file, rustix::fs::Mode::RUSR).unwrap();
        }
        touch(&quiet);
        assert_eq!(watched.reported(), [busy, quiet]);
    }

    #[test]
    fn never_waits_and_skips_superseded_sets() {
        let dir = tempfile::tempdir().unwrap();
        let [first, passing, last] = folders(dir.path(), ["first", "passing", "last"]);
        let (report, reports) = channel();
        let (release, held) = channel::<()>();
        let watcher = FolderWatcher::new(move |paths| {
            report.send(paths).unwrap();
            let _ = held.recv();
        })
        .unwrap();
        watcher.watch(std::slice::from_ref(&first));
        assert_eq!(reports.recv_timeout(SOON).unwrap(), [first]);

        let started = Instant::now();
        for _ in 0..50 {
            watcher.watch(std::slice::from_ref(&passing));
        }
        watcher.watch(std::slice::from_ref(&last));
        assert!(started.elapsed() < Duration::from_secs(1), "waited for a busy thread");
        release.send(()).unwrap();
        assert_eq!(reports.recv_timeout(SOON).unwrap(), [last]);

        let started = Instant::now();
        drop(watcher);
        assert!(started.elapsed() < Duration::from_millis(250), "waited for a busy thread");
        drop(release);
        assert_eq!(reports.recv_timeout(SOON), Err(RecvTimeoutError::Disconnected));
    }

    #[test]
    fn the_callback_may_replace_the_set() {
        let dir = tempfile::tempdir().unwrap();
        let [folder] = folders(dir.path(), ["a"]);
        let own = Arc::new(OnceLock::<FolderWatcher>::new());
        let (report, reports) = channel();
        let inner = Arc::downgrade(&own);
        let set = [folder.clone()];
        let watcher = FolderWatcher::new(move |paths| {
            if let Some(own) = inner.upgrade()
                && let Some(watcher) = own.get()
            {
                watcher.watch(&set);
            }
            report.send(paths).unwrap();
        })
        .unwrap();
        assert!(own.set(watcher).is_ok());
        own.get().unwrap().watch(std::slice::from_ref(&folder));
        assert_eq!(reports.recv_timeout(SOON).unwrap(), std::slice::from_ref(&folder));
        assert_eq!(reports.recv_timeout(QUIET), Err(RecvTimeoutError::Timeout));
        touch(&folder);
        assert_eq!(reports.recv_timeout(SOON).unwrap(), [folder]);
        assert_eq!(reports.recv_timeout(QUIET), Err(RecvTimeoutError::Timeout));
    }

    #[test]
    fn dropping_it_stops_the_thread() {
        let dir = tempfile::tempdir().unwrap();
        let (report, reports) = channel();
        let watcher = FolderWatcher::new(move |paths| report.send(paths).unwrap()).unwrap();
        watcher.watch(&[dir.path().to_owned()]);
        touch(dir.path());
        drop(watcher);
        // The sender goes when the thread ends. Reports sent before that may come first.
        let deadline = Instant::now() + SOON;
        let end = loop {
            match reports.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(_) => {}
                Err(end) => break end,
            }
        };
        assert_eq!(end, RecvTimeoutError::Disconnected);
    }
}
