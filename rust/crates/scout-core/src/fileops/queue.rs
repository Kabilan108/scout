//! Lets two tasks run at once. The others wait, and start in the order they were given, except that a
//! task whose files another one is working on lets unrelated ones go first.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rustix::fs::CWD;

use super::busy::Busy;
use super::sys::{Stat, Way, way_to};
use super::trash::{clean, info_name, info_place, mount_top, trashes_at};
use super::{Job, TaskId};

const AT_ONCE: usize = 2;
/// How long a task that is still looking up its paths, perhaps on a dead network mount, holds up the ones behind it.
const PATIENCE: Duration = Duration::from_secs(5);

pub(super) static QUEUE: Queue = Queue::new();

pub(super) struct Queue {
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    running: Vec<(TaskId, Claims)>,
    waiting: Vec<Waiting>,
    /// How many tasks have run. What a path leads to can be different after each.
    ended: usize,
}

struct Waiting {
    id: TaskId,
    /// What is known so far: names alone, until its thread has looked them up.
    claims: Claims,
    /// Since the last task ended, which may have changed what the names lead to.
    looked_up: bool,
    since: Instant,
}

enum Next {
    Start(TaskId),
    /// Until something changes, or for this long.
    Wait(Option<Duration>),
}

impl State {
    fn next(&self) -> Next {
        if self.running.len() < AT_ONCE {
            let mut ahead: Vec<&Claims> = self.running.iter().map(|(_, claims)| claims).collect();
            for task in &self.waiting {
                if task.looked_up && !ahead.iter().any(|other| task.claims.conflict(other)) {
                    return Next::Start(task.id);
                }
                if !task.looked_up
                    && let Some(left) = PATIENCE.checked_sub(task.since.elapsed())
                {
                    return Next::Wait(Some(left));
                }
                // Those that pass it now are apart from it by all that is known. It is compared with them again before it
                // starts.
                ahead.push(&task.claims);
            }
        }
        Next::Wait(None)
    }

    fn in_use(&self, claims: &Claims) -> bool {
        let mut all = self.running.iter().map(|(_, claims)| claims).chain(self.waiting.iter().map(|task| &task.claims));
        all.any(|other| other.conflict(claims))
    }

    fn waiting(&mut self, id: TaskId) -> Option<&mut Waiting> {
        self.waiting.iter_mut().find(|task| task.id == id)
    }
}

impl Queue {
    pub const fn new() -> Self {
        let state = State { running: Vec::new(), waiting: Vec::new(), ended: 0 };
        Self { state: Mutex::new(state), changed: Condvar::new() }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How many tasks have run so far.
    pub fn ended(&self) -> usize {
        self.lock().ended
    }

    /// Takes the last place. `ended_before` is [`Queue::ended`] from when the task was given.
    /// `named` is what the task claims until it has looked up its paths.
    pub fn enter(&self, id: TaskId, ended_before: usize, named: Claims) -> Turn<'_> {
        self.lock().waiting.push(Waiting { id, claims: named, looked_up: false, since: Instant::now() });
        Turn { queue: self, id, ended_before }
    }

    /// Whether a task that hasn't ended is in the way of these, by what each has claimed so far.
    pub fn in_use(&self, claims: &Claims) -> bool {
        self.lock().in_use(claims)
    }

    /// Whether these have to wait for a task. Until a task has looked up its paths, since it was given or since another
    /// one ended, they could lead anywhere, so it is in the way of everything. It gets `limit` for that first, counted
    /// from when it began. Looking up its paths here could hang the window on a dead network mount.
    ///
    /// Takes no longer than `limit` and what `look_up` needs, however many tasks there are or end meanwhile. The queue is
    /// free while it waits, so the tasks can go on.
    pub fn busy_with(&self, look_up: impl Fn() -> Claims, limit: Duration) -> Option<Busy> {
        let end = Instant::now() + limit;
        let mut state = self.lock();
        let mut looked = false;
        while !(state.running.is_empty() && state.waiting.is_empty()) {
            if looked && Instant::now() >= end {
                return Some(Busy::Starting);
            }
            looked = true;
            let ended = state.ended;
            drop(state);
            let claims = look_up();
            state = self.lock();
            // A task that ended may have changed what these lead to as well.
            while state.ended == ended {
                if state.in_use(&claims) {
                    return Some(Busy::InUse);
                }
                let looking = state.waiting.iter().filter(|task| !task.looked_up);
                let left = looking.map(|task| limit.saturating_sub(task.since.elapsed())).max()?;
                let left = left.min(end.saturating_duration_since(Instant::now()));
                if left.is_zero() {
                    return Some(Busy::Starting);
                }
                state = self.changed.wait_timeout(state, left).unwrap_or_else(PoisonError::into_inner).0;
            }
        }
        None
    }

    /// A task that is still waiting leaves the queue, even while it is stuck looking up its paths.
    pub fn cancel(&self, id: TaskId) {
        self.lock().waiting.retain(|task| task.id != id);
        self.changed.notify_all();
    }
}

/// A place in the queue, and then permission to run. Dropping it lets the next task start.
pub(super) struct Turn<'q> {
    queue: &'q Queue,
    id: TaskId,
    ended_before: usize,
}

impl Turn<'_> {
    /// Whether another task has ended since this one was given, and may have changed its files.
    pub fn others_ran(&self) -> bool {
        self.queue.lock().ended != self.ended_before
    }

    /// Returns true when it is this task's turn, and false once it has been cancelled. Looks up its paths right away, so
    /// that renames see what they lead to, and again after each task that ends.
    pub fn wait(&self, look_up: impl Fn() -> Claims) -> bool {
        loop {
            let mut state = self.queue.lock();
            let ended = state.ended;
            let Some(task) = state.waiting(self.id) else { return false };
            (task.looked_up, task.since) = (false, Instant::now());
            drop(state);

            let claims = look_up();
            let mut state = self.queue.lock();
            let current = state.ended == ended;
            let Some(task) = state.waiting(self.id) else { return false };
            (task.claims, task.looked_up) = (claims, current);
            self.queue.changed.notify_all();
            while state.ended == ended {
                let Some(place) = state.waiting.iter().position(|task| task.id == self.id) else { return false };
                let left = match state.next() {
                    Next::Start(id) if id == self.id => {
                        let task = state.waiting.remove(place);
                        state.running.push((id, task.claims));
                        self.queue.changed.notify_all();
                        return true;
                    }
                    Next::Start(_) => None,
                    Next::Wait(left) => left,
                };
                state = match left {
                    Some(left) => self.queue.changed.wait_timeout(state, left).unwrap_or_else(PoisonError::into_inner).0,
                    None => self.queue.changed.wait(state).unwrap_or_else(PoisonError::into_inner),
                };
            }
        }
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut state = self.queue.lock();
        let running = state.running.len();
        state.running.retain(|(id, _)| *id != self.id);
        state.waiting.retain(|task| task.id != self.id);
        if state.running.len() < running {
            state.ended += 1;
            // One that is still looking keeps the time it has used up.
            for task in state.waiting.iter_mut().filter(|task| task.looked_up) {
                (task.looked_up, task.since) = (false, Instant::now());
            }
        }
        self.queue.changed.notify_all();
    }
}

/// The entries a job works on: what it takes, and the names it is going to use.
#[derive(Default)]
pub(super) struct Claims {
    entries: HashSet<Key>,
    /// The folders that these are in, up to the root, and every symlink on the way there with what it leads through.
    above: HashSet<Key>,
    /// The folders whose way is in `above`.
    walked: HashSet<PathBuf>,
}

/// Paths alone would miss bind mounts and folders that ignore case, and files alone what doesn't exist yet.
#[derive(PartialEq, Eq, Hash)]
enum Key {
    Path(PathBuf),
    File(u64, u64),
}

/// Where folders lead, since most entries share theirs.
pub(super) enum Folders {
    /// Nothing is looked up, so this never blocks.
    NamesOnly,
    LookedUp(HashMap<PathBuf, Way>),
}

impl Folders {
    pub fn look_up() -> Self {
        Self::LookedUp(HashMap::new())
    }

    fn way_to(&mut self, folder: &Path) -> Option<&Way> {
        match self {
            Self::NamesOnly => None,
            Self::LookedUp(known) => Some(known.entry(folder.to_owned()).or_insert_with(|| way_to(folder))),
        }
    }

    /// Without symlinks on the way to it, as far as that is looked up.
    pub fn resolved_entry(&mut self, path: &Path) -> PathBuf {
        let real = path.parent().zip(path.file_name()).and_then(|(folder, name)| Some(self.way_to(folder)?.real.join(name)));
        real.unwrap_or_else(|| path.to_owned())
    }

    fn keys(&self, path: &Path) -> impl Iterator<Item = Key> + use<> {
        let stat = if matches!(self, Self::NamesOnly) { None } else { Stat::at(CWD, path).ok() };
        let file = stat.map(|stat| Key::File(stat.stamp.dev, stat.stamp.ino));
        [Some(Key::Path(path.to_owned())), file].into_iter().flatten()
    }
}

impl Claims {
    /// What the paths alone say.
    pub fn named(job: &Job) -> Self {
        Self::with(job, &mut Folders::NamesOnly)
    }

    pub fn of(job: &Job) -> Self {
        Self::with(job, &mut Folders::look_up())
    }

    /// For a rename or a new entry: these alone, so that their folders stay free for work on the neighbors.
    pub fn of_entries(paths: &[&Path], real: &mut Folders) -> Self {
        let mut claims = Self::default();
        paths.iter().for_each(|path| claims.add(path, real));
        claims
    }

    fn with(job: &Job, real: &mut Folders) -> Self {
        let mut claims = Self::default();
        let names_only = matches!(real, Folders::NamesOnly);
        let mut trashes = HashMap::new();
        // A link only names its source.
        if !matches!(job, Job::Link { .. }) {
            job.sources().into_iter().for_each(|source| claims.add(source, real));
        }
        match job {
            Job::Copy { sources, into } | Job::Move { sources, into } | Job::Link { sources, into } => {
                sources.iter().filter_map(|source| source.file_name()).for_each(|name| claims.add(&into.join(name), real));
            }
            Job::Trash { sources, trash } => {
                let sources: Vec<PathBuf> =
                    sources.iter().map(|source| std::path::absolute(source).unwrap_or_else(|_| source.clone())).collect();
                for (folder, name) in sources.iter().filter_map(|source| source.parent().zip(source.file_name())) {
                    let top = || if names_only { None } else { mount_top(folder) };
                    let on_mount = || top().map(|top| trashes_at(&top)).into_iter().flatten();
                    let trashes =
                        trashes.entry(folder.to_owned()).or_insert_with(|| on_mount().chain([trash.clone()]).collect::<Vec<_>>());
                    for trash in trashes.iter() {
                        claims.add(&trash.join("files").join(name), real);
                        claims.add(&trash.join("info").join(info_name(name)), real);
                    }
                }
            }
            Job::Restore { moves } => {
                for (from, to) in moves {
                    claims.add(to, real);
                    if let Some(info) = info_place(from) {
                        claims.add(&info, real);
                    }
                }
            }
            Job::Delete { .. } => {}
        }
        claims
    }

    fn add(&mut self, path: &Path, real: &mut Folders) {
        let given = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
        let cleaned = clean(&given);
        // The kernel follows "link/.." to where the link leads, and people read it as the folder the link is in.
        let entry = real.resolved_entry(&given);
        for path in [Some(&cleaned), Some(&entry).filter(|entry| **entry != cleaned)].into_iter().flatten() {
            let (folder, name) = path.parent().zip(path.file_name()).unwrap_or((path, OsStr::new("")));
            self.entries.extend(real.keys(&folder.join(name)));
            for above in folder.ancestors() {
                // It never comes without the ones above it, up to the root.
                if self.above.contains(&Key::Path(above.to_owned())) {
                    break;
                }
                self.above.extend(real.keys(above));
            }
        }
        // Last, as these come without the root, and the loop above would stop at them. Once for each folder: that its path is
        // among the claims doesn't mean that anybody has gone there.
        if let Some(folder) = given.parent().filter(|folder| !self.walked.contains(*folder))
            && let Some(way) = real.way_to(folder)
        {
            self.above.extend(way.passed.iter().flat_map(|(path, (dev, ino))| [Key::Path(path.clone()), Key::File(*dev, *ino)]));
            self.walked.insert(folder.to_owned());
        }
    }

    /// True unless all their entries are plainly apart: none is the same as, or somewhere inside, one of the other job's.
    pub fn conflict(&self, other: &Self) -> bool {
        // The queue is locked meanwhile, and one of them can have very many. This goes over the smaller set of each two.
        let apart = |a: &HashSet<Key>, b: &HashSet<Key>| a.is_disjoint(b);
        !(apart(&self.entries, &other.entries) && apart(&self.entries, &other.above) && apart(&self.above, &other.entries))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn jobs_that_must_not_run_together() {
        let path = |p: &str| PathBuf::from(p);
        let copy = |from, into| Job::Copy { sources: vec![path(from)], into: path(into) };
        let move_to = |from, into| Job::Move { sources: vec![path(from)], into: path(into) };
        let delete = |from| Job::Delete { sources: vec![path(from)] };
        let trash = |from| Job::Trash { sources: vec![path(from)], trash: path("/none/Trash") };
        let restore = |from, to| Job::Restore { moves: vec![(path(from), path(to))] };
        let link = |from, into| Job::Link { sources: vec![path(from)], into: path(into) };
        let here = std::env::current_dir().unwrap();
        // A name alone is on the disk that this folder is on.
        let [_, own_trash] = trashes_at(&mount_top(&here).unwrap());
        let (deep, single) = (here.join("a/b"), here.join("file"));
        let [_, on_mount] = trashes_at(Path::new("/"));
        for (a, b, expected) in [
            // The destination is inside what the other one takes away.
            (move_to("/y", "/a/sub"), delete("/a"), true),
            (move_to("/y", "/a/sub"), move_to("/a", "/out"), true),
            (copy("/y", "/a"), trash("/a"), true),
            (copy("/y", "/a/sub"), copy("/a", "/out"), true),
            (restore("/none/Trash/files/x", "/a/b/x"), delete("/a"), true),
            (trash("/x"), delete("/none"), true),
            (link("/x", "/a/sub"), delete("/a"), true),
            // The other one works on what this one is making.
            (move_to("/y/pkg", "/a"), delete("/a/pkg"), true),
            (restore("/x", "/a/pkg"), move_to("/y/pkg", "/a"), true),
            (restore("/x", "/a/pkg"), delete("/a/pkg/inner"), true),
            (trash("/x"), delete("/none/Trash/files/x"), true),
            (trash("/x"), delete("/none/Trash/info/x.trashinfo"), true),
            (restore("/none/Trash/files/x", "/x"), delete("/none/Trash/info/x.trashinfo"), true),
            (trash("/x"), delete(on_mount.to_str().unwrap()), true),
            (trash("x"), delete(own_trash.to_str().unwrap()), true),
            // The same files, or some of them.
            (delete("/a"), delete("/a/b"), true),
            (copy("/a", "/out"), copy("/a/b", "/other"), true),
            (delete("a/b/c"), delete(deep.to_str().unwrap()), true),
            (delete("file"), delete(single.to_str().unwrap()), true),
            // Neighbors don't disturb each other, and a link doesn't touch what it names.
            (copy("/y", "/a"), delete("/a/x"), false),
            (move_to("/y", "/a"), move_to("/z", "/a"), false),
            (move_to("/y", "/a"), move_to("/z", "/a/sub"), false),
            (trash("/x"), delete("/none/Trash/files/old"), false),
            (trash("/x"), delete("/none/Trash/info/old.trashinfo"), false),
            (delete("/a"), delete("/ab"), false),
            (link("/a", "/out"), delete("/a"), false),
        ] {
            let (first, second) = (Claims::of(&a), Claims::of(&b));
            assert_eq!(first.conflict(&second), expected, "{a:?} and {b:?}");
            assert_eq!(second.conflict(&first), expected, "{b:?} and {a:?}");
        }
    }

    #[test]
    fn symlinks_on_the_way_are_seen_through() {
        let tree = tempfile::Builder::new().prefix("scout-test-").tempdir().unwrap();
        let path = |name: &str| tree.path().join(name);
        std::fs::create_dir_all(path("real/sub")).unwrap();
        std::os::unix::fs::symlink(path("real"), path("link")).unwrap();
        let into_it = Claims::of(&Job::Copy { sources: vec!["/none/y".into()], into: path("link/sub") });
        let delete = |name| Claims::of(&Job::Delete { sources: vec![path(name)] });
        assert!(into_it.conflict(&delete("real")));
        // The link is on the way too, but deleting another link to the same place takes nothing away.
        assert!(into_it.conflict(&delete("link")));
        std::os::unix::fs::symlink(path("real"), path("other")).unwrap();
        assert!(!into_it.conflict(&delete("other")));
        // Others that go through the same links, or the same folder, don't have to wait for each other.
        std::os::unix::fs::symlink(path("other"), path("chain")).unwrap();
        let through = |from: &str| Claims::of(&Job::Copy { sources: vec![from.into()], into: path("chain/sub") });
        assert!(!through("/none/y").conflict(&through("/none/z")) && !through("/none/z").conflict(&into_it));
        assert!(through("/none/y").conflict(&through("/none/y")) && through("/none/y").conflict(&delete("other")));
        // The same new name in the same folder, although neither exists yet.
        let restore = |to| Claims::of(&Job::Restore { moves: vec![("/none/x".into(), path(to))] });
        assert!(restore("link/sub/new").conflict(&restore("real/sub/new")));
    }

    fn deleting(path: &str) -> Claims {
        Claims::of(&Job::Delete { sources: vec![path.into()] })
    }

    fn enter<'q>(queue: &'q Queue, id: u64, path: &str) -> Turn<'q> {
        queue.enter(TaskId(id), queue.ended(), Claims::named(&Job::Delete { sources: vec![path.into()] }))
    }

    #[test]
    fn a_task_claims_its_names_before_it_looks_anything_up() {
        let tree = tempfile::Builder::new().prefix("scout-test-").tempdir().unwrap();
        let path = |name: &str| tree.path().join(name);
        std::fs::create_dir_all(path("real/sub")).unwrap();
        std::fs::create_dir(path("other")).unwrap();
        std::os::unix::fs::symlink(path("real"), path("link")).unwrap();
        let queue = Queue::new();
        let busy = |path: PathBuf| queue.in_use(&Claims::of(&Job::Delete { sources: vec![path] }));
        let job = Job::Copy { sources: vec![path("from/y")], into: path("other/../link/sub") };
        let turn = queue.enter(TaskId(1), 0, Claims::named(&job));
        assert!(busy(path("link/sub/y")) && busy(path("link/sub")) && busy(path("from/y")));
        assert!(!busy(path("link/sub/z")) && !busy(path("real/sub/y")));
        assert!(turn.wait(|| Claims::of(&job)));
        assert!(busy(path("link/sub/y")) && busy(path("real/sub/y")) && !busy(path("real/sub/z")));
        drop(turn);
        assert!(!busy(path("link/sub/y")));

        let (trash, x) = (path("Trash"), path("x"));
        let trashing = Job::Trash { sources: vec![x.clone()], trash: trash.clone() };
        let _turn = queue.enter(TaskId(2), 0, Claims::named(&trashing));
        assert!(busy(x) && busy(trash.join("files/x")) && busy(trash.join("info/x.trashinfo")) && !busy(trash.join("files/y")));
        let restoring = Job::Restore { moves: vec![(trash.join("files/y"), path("deep/y"))] };
        let _turn = queue.enter(TaskId(3), 0, Claims::named(&restoring));
        assert!(
            busy(trash.join("files/y")) && busy(trash.join("info/y.trashinfo")) && busy(path("deep")) && busy(path("deep/y"))
        );
    }

    /// What a waiting task works on can change whenever another one ends, so nothing passes it on what it saw before.
    #[test]
    fn nothing_passes_a_task_that_has_to_look_again() {
        let queue = Queue::new();
        std::thread::scope(|scope| {
            let [_first, other] = [(1, "/a"), (2, "/c")].map(|(id, path)| {
                let turn = enter(&queue, id, path);
                assert!(turn.wait(|| deleting(path)));
                turn
            });
            let (sender, events) = mpsc::channel();
            let (look, may_look) = mpsc::channel::<()>();
            let start = |id, path, look_up: Box<dyn Fn() -> Claims + Send>, says: [&'static str; 2]| {
                let (turn, sender) = (enter(&queue, id, path), sender.clone());
                scope.spawn(move || {
                    let runs = turn.wait(|| {
                        sender.send(says[0]).unwrap();
                        look_up()
                    });
                    assert!(runs);
                    sender.send(says[1]).unwrap();
                });
            };
            let times = Cell::new(0);
            let second = move || {
                times.set(times.get() + 1);
                if times.get() == 1 {
                    return deleting("/a/x");
                }
                let _ = may_look.recv();
                deleting("/b/x")
            };
            start(3, "/link/x", Box::new(second), ["second looks", "second runs"]);
            assert_eq!(events.recv(), Ok("second looks"));
            start(4, "/b/x/y", Box::new(|| deleting("/b/x/y")), ["third looks", "third runs"]);
            assert_eq!(events.recv(), Ok("third looks"));
            // Until both sleep. Should this be too short, the test still passes.
            std::thread::sleep(Duration::from_millis(50));
            drop(other);
            let mut seen: Vec<_> = std::iter::from_fn(|| events.recv_timeout(Duration::from_millis(300)).ok()).collect();
            seen.sort_unstable();
            assert_eq!(seen, ["second looks", "third looks"]);
            look.send(()).unwrap();
            let rest = [events.recv(), events.recv(), events.recv()];
            assert_eq!(rest, [Ok("second runs"), Ok("third looks"), Ok("third runs")]);
        });
    }

    const LIMIT: Duration = Duration::from_millis(200);
    /// For a busy computer. Far less than waiting for each task, or each time, would take.
    const SLACK: Duration = Duration::from_millis(800);

    #[test]
    fn a_task_without_a_thread_yet_is_starting() {
        let queue = Queue::new();
        let busy = |path: &str| queue.busy_with(|| deleting(path), LIMIT);
        assert_eq!(busy("/b"), None);
        let turn = enter(&queue, 1, "/link/x");
        // By its name at once, and anywhere else once it had its chance.
        assert_eq!((busy("/link"), busy("/b")), (Some(Busy::InUse), Some(Busy::Starting)));
        assert!(turn.wait(|| deleting("/a/x")));
        assert_eq!((busy("/a"), busy("/b")), (Some(Busy::InUse), None));
        // Cancelled before it ran, it never will.
        let _stuck = enter(&queue, 2, "/link/y");
        assert_eq!(busy("/b"), Some(Busy::Starting));
        queue.cancel(TaskId(2));
        assert_eq!(busy("/b"), None);
    }

    /// The window stands still meanwhile, so it is the whole wait that counts and not each task's.
    #[test]
    fn a_check_never_waits_longer_than_its_limit() {
        let queue = Queue::new();
        let check = || {
            let start = Instant::now();
            assert_eq!(queue.busy_with(|| deleting("/b"), LIMIT), Some(Busy::Starting));
            start.elapsed()
        };
        std::thread::scope(|scope| {
            let _stuck = enter(&queue, 1, "/link/x");
            // Another task ends every few milliseconds, and the last one waiting has to look again each time. That goes on
            // until the checks are over, or have failed.
            let (going_on, over) = mpsc::channel::<()>();
            let queue = &queue;
            scope.spawn(move || {
                let mut id = 10;
                while over.try_recv() == Err(mpsc::TryRecvError::Empty) {
                    id += 1;
                    queue.lock().running.push((TaskId(id), deleting("/c")));
                    std::thread::sleep(Duration::from_millis(5));
                    drop(Turn { queue, id: TaskId(id), ended_before: 0 });
                    if let Some(task) = queue.lock().waiting(TaskId(1)) {
                        (task.looked_up, task.since) = (false, Instant::now());
                    }
                }
            });
            let first = check();
            let longest = (0..3).map(|_| check()).max();
            drop(going_on);
            assert!(first < LIMIT + SLACK && longest < Some(LIMIT + SLACK), "{first:?}, {longest:?}");
        });
        // One that has had its chance isn't waited for again.
        let _stuck = enter(&queue, 2, "/link/x");
        check();
        let start = Instant::now();
        (0..20).for_each(|_| _ = check());
        assert!(start.elapsed() < LIMIT + SLACK, "{:?}", start.elapsed());
    }

    /// Its own look took longer than the limit, and by then nothing was left to wait for.
    #[test]
    fn a_slow_look_beside_the_last_task_finds_nothing_busy() {
        let queue = Queue::new();
        let last = Cell::new(Some(enter(&queue, 1, "/a")));
        let turn = last.take().unwrap();
        assert!(turn.wait(|| deleting("/a")));
        last.set(Some(turn));
        let look_up = || {
            std::thread::sleep(Duration::from_millis(20));
            drop(last.take());
            deleting("/b")
        };
        assert_eq!(queue.busy_with(look_up, Duration::from_millis(10)), None);
    }

    /// Nothing may be missing, or a task on a folder far above would go ahead.
    #[test]
    fn claims_hold_every_folder_above_up_to_the_root() {
        let tree = tempfile::Builder::new().prefix("scout-test-").tempdir().unwrap();
        let path = |name: &str| tree.path().join(name);
        std::fs::create_dir_all(path("real/deep/er")).unwrap();
        for (target, link) in [("real/deep", "short"), ("./short/../deep/er", "long"), ("/nowhere/at/all", "dangling")] {
            std::os::unix::fs::symlink(target, path(link)).unwrap();
        }
        let sources = ["short/er/x", "long/y", "dangling/z", "none/at/all", "real/deep/er/x"].map(path).to_vec();
        // Each alone as well, or one could make up for what another one misses.
        let alone = sources.iter().map(|source| vec![source.clone()]);
        for sources in alone.chain([sources.clone(), sources.iter().rev().cloned().collect()]) {
            for claims in [Claims::of(&Job::Delete { sources: sources.clone() }), Claims::named(&Job::Delete { sources })] {
                let paths = claims.above.iter().chain(&claims.entries);
                let parents = paths.filter_map(|key| if let Key::Path(path) = key { path.parent() } else { None });
                let missing: Vec<_> = parents.filter(|path| !claims.above.contains(&Key::Path((*path).to_owned()))).collect();
                assert!(missing.is_empty(), "{missing:?}");
                assert!(claims.conflict(&deleting("/")));
            }
        }
    }

    /// Whatever the ones before them had claimed by then.
    #[test]
    fn the_links_to_every_source_are_claimed() {
        let tree = tempfile::Builder::new().prefix("scout-test-").tempdir().unwrap();
        let path = |name: &str| tree.path().join(name);
        for folder in ["target", "far/in"] {
            std::fs::create_dir_all(path(folder)).unwrap();
        }
        for (target, link) in [("middle", "first"), ("last", "middle"), ("target", "last"), ("far/in", "aside")] {
            std::os::unix::fs::symlink(target, path(link)).unwrap();
        }
        let claims = |sources: [&str; 2]| Claims::of(&Job::Delete { sources: sources.map(path).to_vec() });
        let delete = |name: &str| Claims::of(&Job::Delete { sources: vec![path(name)] });
        for sources in [
            // The same folder directly, and through the links.
            ["target/a", "first/b"],
            ["first/b", "target/a"],
            // The kernel goes on from far, where there is no such folder, and people read it as the link beside.
            ["aside/../first/sub/a", "first/b"],
        ] {
            for link in ["first", "middle", "last", "target"] {
                assert!(claims(sources).conflict(&delete(link)), "{sources:?} and {link}");
            }
        }
    }

    /// Taking one of them away waits, and going through them doesn't.
    #[test]
    fn tasks_on_the_same_way_run_beside_each_other() {
        let tree = tempfile::Builder::new().prefix("scout-test-").tempdir().unwrap();
        let path = |name: &str| tree.path().join(name);
        for folder in ["real", "target", "alpha"] {
            std::fs::create_dir(path(folder)).unwrap();
        }
        let links = [("middle", "first"), ("a/b", "middle"), ("real", "a"), ("../target", "real/b"), ("real", "beside")];
        links.iter().for_each(|(target, link)| std::os::unix::fs::symlink(target, path(link)).unwrap());
        let copy = |from: &str, into: &str| Claims::of(&Job::Copy { sources: vec![path(from)], into: path(into) });
        let copying = copy("file2.txt", "first");
        for name in ["middle", "real", "real/b"] {
            let taking =
                [Job::Delete { sources: vec![path(name)] }, Job::Move { sources: vec![path(name)], into: path("alpha") }];
            taking.iter().for_each(|job| assert!(copying.conflict(&Claims::of(job)), "{job:?}"));
        }
        for into in ["first", "middle", "a/b", "beside", "target"] {
            assert!(!copying.conflict(&copy("notes.md", into)), "{into}");
        }
    }

    /// Before their threads get to it: a check that comes in between must not go by what they saw before.
    #[test]
    fn tasks_that_wait_have_to_look_again_once_one_ends() {
        let queue = Queue::new();
        let first = enter(&queue, 1, "/a");
        assert!(first.wait(|| deleting("/a")));
        let _second = enter(&queue, 2, "/a/x");
        let looked_up = |to: Option<bool>| {
            let mut state = queue.lock();
            let task = state.waiting(TaskId(2)).unwrap();
            task.looked_up = to.unwrap_or(task.looked_up);
            task.looked_up
        };
        looked_up(Some(true));
        // One that never ran changed nothing.
        drop(enter(&queue, 3, "/b"));
        assert!(looked_up(None));
        drop(first);
        assert!(!looked_up(None));
        assert_eq!(queue.busy_with(|| deleting("/c"), Duration::ZERO), Some(Busy::Starting));
    }

    /// A task that ended while the check waited may have changed what its paths lead to.
    #[test]
    fn a_check_looks_again_when_a_task_ends() {
        let queue = Queue::new();
        let deleting_a = enter(&queue, 1, "/a");
        assert!(deleting_a.wait(|| deleting("/a")));
        let linking = enter(&queue, 2, "/links/new");
        // Keeps the check waiting, whenever the other one ends.
        let _stuck = enter(&queue, 3, "/stuck");
        std::thread::scope(|scope| {
            scope.spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                assert!(linking.wait(|| deleting("/links/new")));
            });
            // The link that it goes through leads to what is being deleted, once it is there.
            let claims = || deleting(if queue.ended() == 0 { "/links/other/x" } else { "/a/x" });
            assert_eq!(queue.busy_with(claims, Duration::from_secs(60)), Some(Busy::InUse));
        });
    }

    /// Looking up the paths of the check, or waiting, must not keep a task from finishing its own look.
    #[test]
    fn a_check_ends_as_soon_as_the_task_has_looked() {
        let queue = Queue::new();
        let turn = enter(&queue, 1, "/link/x");
        std::thread::scope(|scope| {
            let (sender, looking) = mpsc::channel();
            let turn = &turn;
            scope.spawn(move || {
                assert!(turn.wait(|| {
                    sender.send(()).unwrap();
                    std::thread::sleep(Duration::from_millis(20));
                    deleting("/a/x")
                }));
            });
            looking.recv().unwrap();
            // With a limit that would be over long after the test.
            let start = Instant::now();
            assert_eq!(queue.busy_with(|| deleting("/a"), Duration::from_secs(300)), Some(Busy::InUse));
            assert_eq!(queue.busy_with(|| deleting("/b"), Duration::from_secs(300)), None);
            assert!(start.elapsed() < Duration::from_secs(60));
        });
    }

    fn waiting(id: u64, path: &str, looked_up: bool, since: Instant) -> Waiting {
        Waiting { id: TaskId(id), claims: deleting(path), looked_up, since }
    }

    #[test]
    fn the_first_that_can_run_is_next() {
        let now = Instant::now();
        let long_ago = now.checked_sub(PATIENCE * 2).unwrap();
        let next = |running: &[(u64, &str)], waiting: Vec<Waiting>| {
            let running = running.iter().map(|(id, path)| (TaskId(*id), deleting(path))).collect();
            match (State { running, waiting, ended: 0 }).next() {
                Next::Start(id) => Ok(id.0),
                Next::Wait(left) => Err(left.is_some()),
            }
        };
        let ready = |id, path| waiting(id, path, true, now);
        assert_eq!(next(&[], vec![]), Err(false));
        assert_eq!(next(&[(1, "/a")], vec![ready(3, "/c"), ready(4, "/d"), ready(5, "/e")]), Ok(3));
        assert_eq!(next(&[(1, "/a"), (2, "/b")], vec![ready(3, "/c")]), Err(false));
        // Unrelated ones pass one that has to wait, but nothing passes a task it could disturb.
        assert_eq!(next(&[(1, "/a")], vec![ready(3, "/a/x"), ready(4, "/d")]), Ok(4));
        assert_eq!(next(&[(1, "/a")], vec![ready(3, "/a/x"), ready(4, "/a/x/y")]), Err(false));
        assert_eq!(next(&[(1, "/a/x")], vec![ready(3, "/a"), ready(4, "/a/y")]), Err(false));
        // One that is still looking up its paths holds up the others, though not for good.
        assert_eq!(next(&[], vec![waiting(3, "/c", false, now), ready(4, "/d")]), Err(true));
        assert_eq!(next(&[], vec![waiting(3, "/c", false, long_ago), ready(4, "/d")]), Ok(4));
        // Those that are after the same names never pass it.
        assert_eq!(next(&[], vec![waiting(3, "/c", false, long_ago), ready(4, "/c/x"), ready(5, "/d")]), Ok(5));
    }

    #[test]
    fn a_cancelled_task_leaves_the_queue_at_once() {
        let queue = Queue::new();
        // One that never comes back from looking up its paths, and one that hasn't begun.
        let (_stuck, early, last) = (enter(&queue, 1, "/x"), enter(&queue, 2, "/y"), enter(&queue, 3, "/a"));
        queue.cancel(TaskId(1));
        queue.cancel(TaskId(2));
        assert!(!early.wait(|| panic!("a cancelled task looks at its files")));
        assert!(last.wait(|| deleting("/a")));
    }

    #[test]
    fn cancelling_wakes_a_waiting_task() {
        let queue = Queue::new();
        let first = enter(&queue, 1, "/a");
        assert!(first.wait(|| deleting("/a")));
        std::thread::scope(|scope| {
            let (sender, receiver) = mpsc::channel();
            let second = enter(&queue, 2, "/link/x");
            scope.spawn(move || {
                let runs = second.wait(|| {
                    sender.send(None).unwrap();
                    deleting("/a")
                });
                sender.send(Some(runs)).unwrap();
            });
            assert_eq!(receiver.recv(), Ok(None));
            // Until it sleeps. Should this be too short, the test still passes.
            std::thread::sleep(Duration::from_millis(50));
            queue.cancel(TaskId(2));
            let answer = receiver.recv_timeout(Duration::from_secs(300));
            // Or the scope would never end.
            drop(first);
            assert_eq!(answer, Ok(Some(false)));
        });
    }

    #[test]
    fn paths_are_looked_up_again_after_another_task() {
        let queue = Queue::new();
        let first = enter(&queue, 1, "/a");
        assert!(first.wait(|| deleting("/a")));
        std::thread::scope(|scope| {
            let (sender, receiver) = mpsc::channel();
            let second = enter(&queue, 2, "/link/x");
            scope.spawn(move || {
                let times = Cell::new(0);
                let runs = second.wait(|| {
                    times.set(times.get() + 1);
                    sender.send(times.get()).unwrap();
                    // The first task has changed what a symlink on the way leads to.
                    deleting(if times.get() == 1 { "/a/link/x" } else { "/b/x" })
                });
                assert!(runs);
                let state = second.queue.lock();
                let claims = &state.running.iter().find(|(id, _)| *id == TaskId(2)).unwrap().1;
                assert!(claims.conflict(&deleting("/b")) && !claims.conflict(&deleting("/a")));
            });
            assert_eq!(receiver.recv(), Ok(1));
            drop(first);
            assert_eq!(receiver.recv(), Ok(2));
        });
    }
}
