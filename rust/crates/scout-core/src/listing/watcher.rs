use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::mem::MaybeUninit;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::panic::AssertUnwindSafe;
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
/// How many paths are probed at once. Probes of a dead network mount hang, so this is also how
/// many threads those can hold. With that many hanging, no other path is probed until one returns.
const MAX_PROBES: usize = 8;
/// Events kept for a path while it is probed. Beyond that it is probed again instead.
const MAX_EARLY: usize = 256;
/// As many symlinks as the kernel follows in one path.
const MAX_LINKS: usize = 40;

/// For the folders on the way: only that they went. Busy ones cause no events.
const WENT: WatchFlags =
    WatchFlags::DELETE_SELF.union(WatchFlags::MOVE_SELF).union(WatchFlags::ONLYDIR).union(WatchFlags::MASK_ADD);
/// For folders holding a name that matters.
const NAMES: WatchFlags = WENT.union(WatchFlags::CREATE).union(WatchFlags::DELETE).union(WatchFlags::MOVE);
/// For the watched folder.
pub(super) const ENTRIES: WatchFlags = NAMES.union(WatchFlags::ATTRIB);

/// Watches a changing set of folders and calls back, debounced, with the ones that changed.
///
/// Every folder added to the set is also reported once, without delay, when watching it starts.
/// Changes from then on are reported, earlier ones are not. So list a folder when it is reported:
/// listing it before that as well shows it sooner, but may miss a change. A folder left out of one
/// set and back in the next counts as added.
///
/// It is the path that is watched. When a symlink or a folder on the way is replaced, the folder
/// now at the path is reported and watched. A folder that is gone, unreadable or beyond the
/// inotify limit is checked every few seconds instead. Checking sees files come, go and get
/// renamed, but not their permissions or times change.
///
/// All watchers share one thread, which lives as long as the process. Callbacks run there, so they
/// must be quick. They may use any watcher. Dropping a watcher drops its callback at once, or as
/// soon as it returns if it is running.
pub struct FolderWatcher {
    service: Arc<Service>,
    id: u64,
}

impl FolderWatcher {
    pub fn new(changed: impl Fn(Vec<PathBuf>) + Send + 'static) -> io::Result<Self> {
        static SERVICE: Mutex<Option<Arc<Service>>> = Mutex::new(None);
        let mut running = SERVICE.lock().unwrap_or_else(PoisonError::into_inner);
        let service = match &*running {
            Some(service) => Arc::clone(service),
            None => Arc::clone(running.insert(Service::start(Box::new(open_inotify), Arc::new(probe))?)),
        };
        drop(running);
        Ok(Self::on(service, changed))
    }

    fn on(service: Arc<Service>, changed: impl Fn(Vec<PathBuf>) + Send + 'static) -> Self {
        let mut state = service.state();
        let id = state.next_id;
        state.next_id += 1;
        let changed: Callback = Arc::new(Mutex::new(changed));
        state.clients.insert(id, Client { changed, folders: Vec::new(), owed: Vec::new() });
        drop(state);
        Self { service, id }
    }

    /// Replaces the watched set. Never waits, so it is safe on the UI thread. Of several sets
    /// given while the watcher is busy, only the last is looked at.
    pub fn watch(&self, folders: &[PathBuf]) {
        self.service.tell(|state| {
            let Some(client) = state.clients.get_mut(&self.id) else { return };
            client.owed.retain(|path| folders.contains(path));
            let old = std::mem::take(&mut client.folders);
            for path in folders {
                if client.folders.contains(path) {
                    continue;
                }
                client.folders.push(path.clone());
                if !old.contains(path) && !client.owed.contains(path) {
                    client.owed.push(path.clone());
                }
            }
        });
    }
}

impl Drop for FolderWatcher {
    fn drop(&mut self) {
        // Dropped after the lock is released, as the callback may own a watcher too.
        let _client = self.service.tell(|state| state.clients.remove(&self.id));
    }
}

type Callback = Arc<Mutex<dyn Fn(Vec<PathBuf>) + Send>>;
type OpenInotify = Box<dyn FnMut() -> rustix::io::Result<OwnedFd> + Send>;
type Probe = Arc<dyn Fn(&Path, Option<&OwnedFd>) -> Found + Send + Sync>;

/// What the watchers, the shared thread and the probes hand each other.
struct Service {
    state: Mutex<State>,
    wake: OwnedFd,
    #[cfg(test)]
    passes: std::sync::atomic::AtomicUsize,
}

#[derive(Default)]
struct State {
    clients: BTreeMap<u64, Client>,
    next_id: u64,
    found: Vec<(PathBuf, Found)>,
}

struct Client {
    changed: Callback,
    folders: Vec<PathBuf>,
    /// Added folders, until they are reported.
    owed: Vec<PathBuf>,
}

impl Service {
    fn new() -> io::Result<Arc<Self>> {
        let wake = rustix::event::eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)?;
        Ok(Arc::new(Self {
            state: Mutex::default(),
            wake,
            #[cfg(test)]
            passes: Default::default(),
        }))
    }

    fn start(open_inotify: OpenInotify, probe: Probe) -> io::Result<Arc<Self>> {
        let service = Self::new()?;
        let mut worker = Worker::new(Arc::clone(&service), open_inotify, probe);
        std::thread::Builder::new().name("folder-watcher".into()).spawn(move || worker.run())?;
        Ok(service)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn tell<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let result = change(&mut self.state());
        // Only a full counter can fail this, and then the thread is about to wake anyway.
        let _ = rustix::io::write(&self.wake, &1u64.to_ne_bytes());
        result
    }
}

pub(super) fn open_inotify() -> rustix::io::Result<OwnedFd> {
    inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)
}

/// The shared thread. Nothing it does can hang on a dead mount; probes do that part.
struct Worker {
    service: Arc<Service>,
    open_inotify: OpenInotify,
    probe: Probe,
    inotify: Option<Arc<OwnedFd>>,
    folders: BTreeMap<PathBuf, Folder>,
}

#[derive(Default)]
struct Folder {
    found: Found,
    /// The path may lead elsewhere now, so it must be probed before the folder is reported.
    stale: bool,
    /// When to report a change.
    due: Option<Instant>,
    check: Option<Check>,
    probing: bool,
    /// What happened during the probe, some of it perhaps on watches only the probe knows yet.
    early: Vec<Event>,
}

struct Check {
    at: Instant,
    every: Duration,
}

#[derive(Clone)]
struct Event {
    watch: i32,
    what: ReadFlags,
    name: Option<OsString>,
}

/// What a probe learned about a path.
#[derive(Default)]
struct Found {
    /// Paths may share a watch.
    watch: Option<i32>,
    route: Vec<Step>,
    /// Some symlink on the way isn't watched.
    misses_links: bool,
    stamp: Option<Stamp>,
}

/// A watched folder on the way.
struct Step {
    watch: i32,
    /// The entry the path leads through, if it matters by itself: the last one, and symlinks.
    name: Option<OsString>,
}

/// What a check compares: where the path leads, and the times a change to the entries moves.
#[derive(PartialEq, Eq)]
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

impl Found {
    fn watches(&self) -> impl Iterator<Item = i32> {
        self.watch.into_iter().chain(self.route.iter().map(|step| step.watch))
    }
}

impl Folder {
    fn notice(&mut self, event: &Event, now: Instant) {
        let went = ReadFlags::DELETE_SELF | ReadFlags::MOVE_SELF | ReadFlags::IGNORED | ReadFlags::UNMOUNT;
        let entries = ReadFlags::CREATE | ReadFlags::DELETE | ReadFlags::MOVED_FROM | ReadFlags::MOVED_TO;
        let went = event.what.intersects(went);
        let replaced = event.what.contains(ReadFlags::QUEUE_OVERFLOW)
            || (went && self.found.watches().any(|watch| watch == event.watch))
            || self.found.route.iter().any(|step| {
                step.watch == event.watch && step.name.is_some() && step.name == event.name && event.what.intersects(entries)
            });
        self.stale |= replaced;
        if replaced || self.found.watch == Some(event.watch) {
            self.due = Some(now + DEBOUNCE);
        }
    }

    fn needs_probe(&self, now: Instant) -> bool {
        let is_replaced = self.stale && self.due.is_none_or(|due| due <= now);
        !self.probing && (is_replaced || self.check.as_ref().is_some_and(|check| check.at <= now))
    }

    fn is_current(&self) -> bool {
        !self.stale && !self.probing
    }

    fn is_due(&self, now: Instant) -> bool {
        self.is_current() && self.due.is_some_and(|due| due <= now)
    }
}

impl Worker {
    fn new(service: Arc<Service>, open_inotify: OpenInotify, probe: Probe) -> Self {
        Self { service, open_inotify, probe, inotify: None, folders: BTreeMap::new() }
    }

    fn run(&mut self) {
        loop {
            self.wait();
            for (id, paths) in self.pass(Instant::now()) {
                let changed = self.service.state().clients.get(&id).map(|client| Arc::clone(&client.changed));
                if let Some(changed) = changed {
                    let call = || changed.lock().unwrap_or_else(PoisonError::into_inner)(paths);
                    // The panic is printed already. The other watchers still need this thread.
                    let _ = std::panic::catch_unwind(AssertUnwindSafe(call));
                }
            }
        }
    }

    fn wait(&self) {
        let timeout = self.next_wake().map(|at| at.saturating_duration_since(Instant::now()));
        let timeout = timeout.map(|t| Timespec { tv_sec: t.as_secs().cast_signed(), tv_nsec: t.subsec_nanos().into() });
        let mut sources = vec![PollFd::new(&self.service.wake, PollFlags::IN)];
        sources.extend(self.inotify.as_deref().map(|i| PollFd::new(i, PollFlags::IN)));
        match rustix::event::poll(&mut sources, timeout.as_ref()) {
            Ok(_) | Err(Errno::INTR) => {}
            // Out of memory, most likely. Don't spin.
            Err(_) => std::thread::sleep(DEBOUNCE),
        }
        let _ = rustix::io::read(&self.service.wake, &mut [0; 8]);
    }

    /// When there is something to do unasked. Probes wake the thread as they finish, so while no
    /// more of them may start, only folders to report count.
    fn next_wake(&self) -> Option<Instant> {
        let may_probe = self.probes() < MAX_PROBES;
        let idle = self.folders.values().filter(|f| !f.probing);
        idle.flat_map(|f| [f.due.filter(|_| may_probe || !f.stale), f.check.as_ref().map(|c| c.at).filter(|_| may_probe)])
            .flatten()
            .min()
    }

    fn probes(&self) -> usize {
        self.folders.values().filter(|f| f.probing).count()
    }

    /// Returns which watchers to call with what.
    fn pass(&mut self, now: Instant) -> Vec<(u64, Vec<PathBuf>)> {
        #[cfg(test)]
        self.service.passes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (wanted, found) = {
            let mut state = self.service.state();
            let wanted: Vec<PathBuf> = state.clients.values().flat_map(|c| c.folders.iter().cloned()).collect();
            (wanted, std::mem::take(&mut state.found))
        };
        self.read_events(now);
        for (path, found) in found {
            self.probed(&path, found, now);
        }
        // Those being probed stay: the watches the probe adds must be released.
        let unwanted = self.folders.extract_if(.., |path, folder| !folder.probing && !wanted.contains(path));
        let released: Vec<i32> = unwanted.flat_map(|(_, folder)| folder.found.watches().collect::<Vec<_>>()).collect();
        self.release(&released);
        for path in wanted {
            self.folders.entry(path).or_insert_with(|| Folder { stale: true, ..Folder::default() });
        }
        self.start_probes(now);

        let mut reports = Vec::new();
        for (id, client) in &mut self.service.state().clients {
            let is_ready = |path: &PathBuf| {
                self.folders.get(path).is_some_and(|f| f.is_due(now) || (f.is_current() && client.owed.contains(path)))
            };
            let ready: Vec<PathBuf> = client.folders.iter().filter(|path| is_ready(path)).cloned().collect();
            client.owed.retain(|path| !ready.contains(path));
            if !ready.is_empty() {
                reports.push((*id, ready));
            }
        }
        for folder in self.folders.values_mut().filter(|f| f.is_due(now)) {
            folder.due = None;
        }
        reports
    }

    fn read_events(&mut self, now: Instant) {
        let Some(inotify) = &self.inotify else { return };
        let mut buffer = [MaybeUninit::uninit(); 16 * 1024];
        let mut reader = inotify::Reader::new(inotify, &mut buffer);
        // Fails only for having nothing to read, or a signal. Either way there is a next time.
        while let Ok(event) = reader.next() {
            let name = event.file_name().map(|name| OsStr::from_bytes(name.to_bytes()).to_owned());
            let event = Event { watch: event.wd(), what: event.events(), name };
            for folder in self.folders.values_mut() {
                folder.notice(&event, now);
                if !folder.probing {
                    continue;
                }
                if folder.early.len() < MAX_EARLY {
                    folder.early.push(event.clone());
                } else {
                    folder.stale = true;
                    folder.due = Some(now + DEBOUNCE);
                }
            }
            if reader.is_buffer_empty() {
                return;
            }
        }
    }

    fn start_probes(&mut self, now: Instant) {
        let free = MAX_PROBES.saturating_sub(self.probes());
        let mut next = self.folders.iter_mut().filter(|(_, folder)| folder.needs_probe(now)).take(free).peekable();
        if next.peek().is_some() && self.inotify.is_none() {
            self.inotify = (self.open_inotify)().ok().map(Arc::new);
        }
        for (path, folder) in next {
            folder.probing = true;
            folder.stale = false;
            let (probe, inotify, service) = (Arc::clone(&self.probe), self.inotify.clone(), Arc::clone(&self.service));
            let asked = path.clone();
            let thread = std::thread::Builder::new().name("folder-probe".into()).spawn(move || {
                let found = probe(&asked, inotify.as_deref());
                service.tell(|state| state.found.push((asked, found)));
            });
            if thread.is_err() {
                // Knowing nothing, it will be checked again.
                self.service.tell(|state| state.found.push((path.clone(), Found::default())));
            }
        }
    }

    fn probed(&mut self, path: &Path, found: Found, now: Instant) {
        let Some(folder) = self.folders.get_mut(path) else { return };
        let changed = folder.found.stamp != found.stamp;
        if changed {
            folder.due.get_or_insert(now);
        }
        let every = match &folder.check {
            Some(check) if !changed => (check.every * 2).min(SLOWEST_CHECK),
            _ => FIRST_CHECK,
        };
        // Counted from the end of the probe: a slow mount gets its pause too.
        folder.check = (found.watch.is_none() || found.misses_links).then_some(Check { at: now + every, every });
        folder.probing = false;
        let old: Vec<i32> = std::mem::replace(&mut folder.found, found).watches().collect();
        for event in std::mem::take(&mut folder.early) {
            folder.notice(&event, now);
        }
        self.release(&old);
    }

    /// Removes watches no folder uses. A running probe may just have been given the same one. The
    /// kernel then says it is gone, and the path is probed again.
    fn release(&self, watches: &[i32]) {
        let Some(inotify) = &self.inotify else { return };
        for watch in watches {
            if !self.folders.values().any(|f| f.found.watches().any(|w| w == *watch)) {
                // Fails when the folder is gone, which removed the watch already.
                let _ = inotify::remove_watch(inotify, *watch);
            }
        }
    }
}

fn probe(path: &Path, inotify: Option<&OwnedFd>) -> Found {
    follow(path, &mut |folder, events| inotify::add_watch(inotify?, folder, events).ok())
}

/// Watches the folder at `path`, then what could make the path lead elsewhere: entries that
/// matter by name, and the other folders on the way going. Each is watched before it is read, so
/// that no replacement goes unseen.
fn follow(path: &Path, add_watch: &mut dyn FnMut(&Path, WatchFlags) -> Option<i32>) -> Found {
    let watch = add_watch(path, ENTRIES);
    let names = |path: &Path| path.components().rev().map(|c| c.as_os_str().to_owned()).collect::<Vec<_>>();
    let mut ahead = names(&std::path::absolute(path).unwrap_or_else(|_| path.to_owned()));
    let mut at = PathBuf::new();
    let mut found = Found { watch, ..Found::default() };
    let mut links = 0;
    while let Some(name) = ahead.pop() {
        match name.as_bytes() {
            b"/" => at = PathBuf::from("/"),
            b"." => {}
            b".." => _ = at.pop(),
            _ => {
                let entry = at.join(&name);
                let read = || rustix::fs::readlink(&entry, Vec::new());
                let mut link = read();
                let mut parent = None;
                if ahead.is_empty() || !matches!(link, Err(Errno::INVAL)) {
                    parent = add_watch(&at, NAMES);
                    found.route.extend(parent.map(|watch| Step { watch, name: Some(name) }));
                    link = read();
                }
                match link {
                    Ok(target) if links < MAX_LINKS => {
                        links += 1;
                        found.misses_links |= parent.is_none();
                        ahead.extend(names(Path::new(&OsString::from_vec(target.into_bytes()))));
                    }
                    Err(Errno::INVAL) => {
                        if !ahead.is_empty() {
                            found.route.extend(add_watch(&entry, WENT).map(|watch| Step { watch, name: None }));
                        }
                        at = entry;
                    }
                    // Nothing there, or no way to know. Its appearance is watched for.
                    _ => return found,
                }
            }
        }
    }
    found.stamp = Stamp::of(at);
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{RecvTimeoutError, Sender, channel};

    const SOON: Duration = Duration::from_secs(5);
    const QUIET: Duration = Duration::from_millis(400);

    /// A worker without its thread, on a clock the test moves. The kernel queues inotify events
    /// before the call that caused them returns, and probes are waited for.
    struct Stepped {
        worker: Worker,
        watcher: FolderWatcher,
        now: Instant,
        probes: Arc<AtomicUsize>,
    }

    impl Stepped {
        fn new(folders: &[&Path]) -> Self {
            Self::with(folders, Box::new(open_inotify), probe)
        }
        fn with(
            folders: &[&Path],
            open_inotify: OpenInotify,
            probe: impl Fn(&Path, Option<&OwnedFd>) -> Found + Send + Sync + 'static,
        ) -> Self {
            let service = Service::new().unwrap();
            let probes = Arc::new(AtomicUsize::new(0));
            let count = Arc::clone(&probes);
            let counted = move |path: &Path, inotify: Option<&OwnedFd>| {
                count.fetch_add(1, Ordering::Relaxed);
                probe(path, inotify)
            };
            let worker = Worker::new(Arc::clone(&service), open_inotify, Arc::new(counted));
            let mut stepped = Self { worker, watcher: FolderWatcher::on(service, |_| {}), now: Instant::now(), probes };
            assert_eq!(stepped.watch(folders), folders, "every folder is reported when watching starts");
            stepped
        }
        fn watch(&mut self, folders: &[&Path]) -> Vec<PathBuf> {
            self.watcher.watch(&folders.iter().map(|f| f.to_path_buf()).collect::<Vec<_>>());
            self.after(Duration::ZERO)
        }
        fn after(&mut self, time: Duration) -> Vec<PathBuf> {
            self.now += time;
            let mut reported = self.worker.pass(self.now);
            while self.worker.probes() > 0 {
                while self.worker.service.state().found.len() < self.worker.probes() {
                    std::thread::sleep(Duration::from_micros(100));
                }
                reported.extend(self.worker.pass(self.now));
            }
            reported.into_iter().flat_map(|(_, paths)| paths).collect()
        }
        /// What is reported for everything that happened up to now.
        fn reported(&mut self) -> Vec<PathBuf> {
            while self.worker.inotify.as_deref().is_some_and(|i| {
                rustix::event::poll(&mut [PollFd::new(i, PollFlags::IN)], Some(&Timespec::default())).unwrap() > 0
            }) {
                assert!(self.after(Duration::ZERO).is_empty(), "reported before it was quiet");
            }
            self.after(DEBOUNCE)
        }
        fn probes(&self) -> usize {
            self.probes.swap(0, Ordering::Relaxed)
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
            let mut watched = Stepped::with(&[&paths[0], &paths[1]], open, probe);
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
        assert_eq!(watched.after(FIRST_CHECK), std::slice::from_ref(&locked));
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
        let mut watched = Stepped::with(&[&folder], no_inotify(), probe);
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
        let mut watched = Stepped::new(&[&watchable]);
        watched.after(Duration::from_secs(3600));
        watched.watch(&[&watchable, &dir.path().join("missing")]);
        let next = |w: &Stepped| w.worker.folders.values().find_map(|f| f.check.as_ref()).unwrap().at - w.now;
        assert_eq!(next(&watched), FIRST_CHECK, "the clock starts with the first folder that needs it");

        let mut watched = Stepped::with(&[&folder], no_inotify(), probe);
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
    fn a_pass_probes_each_folder_and_opens_inotify_at_most_once() {
        let dir = tempfile::tempdir().unwrap();
        let [a, b, c] = folders(dir.path(), ["a", "b", "c"]);
        let opened = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&opened);
        let failing = move || {
            count.fetch_add(1, Ordering::Relaxed);
            Err(Errno::MFILE)
        };
        let mut watched = Stepped::with(&[&a, &b, &c], Box::new(failing), probe);
        assert_eq!((opened.load(Ordering::Relaxed), watched.probes()), (1, 3));
        touch(&a);
        assert_eq!(watched.after(FIRST_CHECK), [a]);
        assert_eq!((opened.load(Ordering::Relaxed), watched.probes()), (2, 3));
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
    fn dropping_it_drops_the_callback() {
        let dir = tempfile::tempdir().unwrap();
        let (report, reports) = channel();
        let watcher = FolderWatcher::new(move |paths| report.send(paths).unwrap()).unwrap();
        watcher.watch(&[dir.path().to_owned()]);
        touch(dir.path());
        drop(watcher);
        // Reports sent before that may come first.
        let deadline = Instant::now() + SOON;
        let end = loop {
            match reports.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(_) => {}
                Err(end) => break end,
            }
        };
        assert_eq!(end, RecvTimeoutError::Disconnected);
    }

    #[test]
    fn watchers_share_a_thread_and_outlive_each_others_panics() {
        let dir = tempfile::tempdir().unwrap();
        let [folder] = folders(dir.path(), ["a"]);
        let (report, reports) = channel();
        let on_thread = move |paths| report.send((std::thread::current().id(), paths)).unwrap();
        let broken = FolderWatcher::new(|_| panic!("on purpose")).unwrap();
        broken.watch(std::slice::from_ref(&folder));
        let watchers = [on_thread.clone(), on_thread].map(|changed| FolderWatcher::new(changed).unwrap());
        watchers.iter().for_each(|w| w.watch(std::slice::from_ref(&folder)));
        for _ in 0..2 {
            let (first, second) = (reports.recv_timeout(SOON).unwrap(), reports.recv_timeout(SOON).unwrap());
            assert_eq!(first, second);
            assert_eq!(first.1, [folder.as_path()]);
            touch(&folder);
        }
    }

    #[test]
    fn a_folder_left_and_wanted_again_is_reported_again() {
        let dir = tempfile::tempdir().unwrap();
        let [a, b] = folders(dir.path(), ["a", "b"]);
        let mut watched = Stepped::new(&[&a]);
        assert_eq!(watched.watch(&[&a]), NOTHING);
        watched.watcher.watch(std::slice::from_ref(&b));
        assert_eq!(watched.watch(&[&a]), std::slice::from_ref(&a));
        watched.watcher.watch(std::slice::from_ref(&b));
        watched.watcher.watch(std::slice::from_ref(&a));
        assert_eq!(watched.watch(&[&a]), std::slice::from_ref(&a), "asking again must not cancel the report");
        assert_eq!(watched.after(DEBOUNCE), NOTHING);
    }

    #[test]
    fn only_what_moves_the_path_counts_on_the_way() {
        let dir = tempfile::tempdir().unwrap();
        let [folder, sibling] = folders(dir.path(), ["busy/parent/a", "busy/parent/b"]);
        let (busy, parent) = (dir.path().join("busy"), dir.path().join("busy/parent"));
        let mut watched = Stepped::new(&[&folder]);
        assert_eq!(watched.probes(), 1);
        for way in [&busy, &parent] {
            fs::set_permissions(way, PermissionsExt::from_mode(0o755)).unwrap();
            fs::File::open(way).unwrap().set_modified(std::time::SystemTime::UNIX_EPOCH).unwrap();
        }
        touch(&busy);
        let woken = rustix::event::poll(
            &mut [PollFd::new(watched.worker.inotify.as_deref().unwrap(), PollFlags::IN)],
            Some(&Timespec::default()),
        );
        assert_eq!(woken, Ok(0), "a busy folder further up wakes the thread");
        touch(&parent);
        fs::remove_dir(&sibling).unwrap();
        assert_eq!(watched.reported(), NOTHING);
        touch(&folder);
        assert_eq!(watched.reported(), std::slice::from_ref(&folder));
        assert_eq!(watched.probes(), 0, "a change inside the folder leaves the path alone");
        fs::rename(&folder, &sibling).unwrap();
        assert_eq!(watched.reported(), [folder]);
        assert_eq!(watched.probes(), 1);
    }

    #[test]
    fn the_folder_itself_gets_the_first_watch() {
        let dir = tempfile::tempdir().unwrap();
        let [folder] = folders(dir.path(), ["a/b"]);
        symlink("a/b", dir.path().join("link")).unwrap();
        for (path, misses_links) in [(folder, false), (dir.path().join("link"), true)] {
            let mut left = 1;
            let found = follow(&path, &mut |_, _| {
                left -= 1;
                (left == 0).then_some(7)
            });
            assert_eq!((found.watch, found.route.len(), found.misses_links), (Some(7), 0, misses_links));
        }
    }

    #[test]
    fn events_during_a_probe_count_for_what_it_finds() {
        let dir = tempfile::tempdir().unwrap();
        let [a, b] = folders(dir.path(), ["a", "b"]);
        let inside = b.clone();
        // The change comes after the watch is set and before the thread knows it.
        let slow = move |path: &Path, inotify: Option<&OwnedFd>| {
            let found = probe(path, inotify);
            if path == inside {
                touch(path);
            }
            found
        };
        let mut watched = Stepped::with(&[&a], Box::new(open_inotify), slow);
        watched.watcher.watch(&[a, b.clone()]);
        assert!(watched.worker.pass(watched.now).is_empty());
        while watched.worker.service.state().found.is_empty() {
            std::thread::yield_now();
        }
        watched.worker.read_events(watched.now);
        assert_eq!(watched.after(Duration::ZERO), std::slice::from_ref(&b));
        assert_eq!(watched.after(DEBOUNCE), [b]);
    }

    /// Probes below `hung` block until the returned sender is dropped.
    fn hanging() -> (Sender<()>, Arc<AtomicUsize>, Arc<Service>) {
        let (release, held) = channel::<()>();
        let held = Mutex::new(held);
        let hung = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&hung);
        let probe = move |path: &Path, inotify: Option<&OwnedFd>| {
            if path.starts_with("/hung") {
                count.fetch_add(1, Ordering::SeqCst);
                let _ = held.lock().unwrap_or_else(PoisonError::into_inner).recv();
            }
            probe(path, inotify)
        };
        (release, hung, Service::start(Box::new(open_inotify), Arc::new(probe)).unwrap())
    }

    #[test]
    fn a_hung_mount_leaves_other_folders_watched() {
        let dir = tempfile::tempdir().unwrap();
        let [local, later, replaced] = folders(dir.path(), ["a", "b", "c"]);
        let (release, hung, service) = hanging();
        let (report, reports) = channel();
        let watcher = FolderWatcher::on(Arc::clone(&service), move |paths| report.send(paths).unwrap());
        watcher.watch(&["/hung/a".into(), local.clone()]);
        assert_eq!(reports.recv_timeout(SOON).unwrap(), std::slice::from_ref(&local));
        touch(&local);
        assert_eq!(reports.recv_timeout(SOON).unwrap(), [local]);
        for _ in 0..50 {
            // Windows opened there and closed again.
            FolderWatcher::on(Arc::clone(&service), |_| {}).watch(&["/hung/a".into(), "/hung/b".into()]);
        }
        watcher.watch(&[later.clone(), replaced.clone()]);
        let mut started = Vec::new();
        while started.len() < 2 {
            started.extend(reports.recv_timeout(SOON).unwrap());
        }
        assert!(hung.load(Ordering::SeqCst) <= 2, "one thread for each path that hangs");

        let many: Vec<PathBuf> = (0..3 * MAX_PROBES).map(|i| format!("/hung/{i}").into()).collect();
        watcher.watch(&[&many[..], &[later.clone(), replaced.clone()]].concat());
        let deadline = Instant::now() + SOON;
        while hung.load(Ordering::SeqCst) < MAX_PROBES && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        fs::rename(&replaced, dir.path().join("away")).unwrap();
        let passes = service.passes.load(Ordering::Relaxed);
        assert_eq!(reports.recv_timeout(QUIET), Err(RecvTimeoutError::Timeout));
        assert!(service.passes.load(Ordering::Relaxed) - passes < 5, "waiting for probes must not spin");
        assert_eq!(hung.load(Ordering::SeqCst), MAX_PROBES);
        touch(&later);
        assert_eq!(reports.recv_timeout(SOON).unwrap(), [later]);
        drop(release);
        let mut all = Vec::new();
        while all.len() <= many.len() {
            all.extend(reports.recv_timeout(SOON).unwrap());
        }
        assert!(all.contains(&replaced));
        for path in many {
            assert!(all.contains(&path), "{path:?}");
        }
    }

    #[test]
    fn a_slow_mount_gets_a_pause_between_probes() {
        let probes = Arc::new(Mutex::new(Vec::new()));
        let times = Arc::clone(&probes);
        let slow = move |_: &Path, _: Option<&OwnedFd>| {
            let started = Instant::now();
            std::thread::sleep(FIRST_CHECK / 2);
            times.lock().unwrap().push((started, Instant::now()));
            Found::default()
        };
        let service = Service::start(Box::new(open_inotify), Arc::new(slow)).unwrap();
        let watcher = FolderWatcher::on(service, |_| {});
        watcher.watch(&["/slow".into()]);
        let deadline = Instant::now() + SOON;
        while probes.lock().unwrap().len() < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let probes = probes.lock().unwrap();
        let pause = probes[1].0 - probes[0].1;
        assert!(pause >= FIRST_CHECK && pause < FIRST_CHECK * 2, "{pause:?}");
    }
}
