//! Lets two tasks run at once. The others wait, and start in the order they were given, except that a
//! task whose files another one is working on lets unrelated ones go first.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rustix::fs::CWD;

use super::sys::{Stat, resolved};
use super::trash::{info_name, info_place, mount_top, trashes_at};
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
    /// `None` while it is looking them up.
    claims: Option<Claims>,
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
                match &task.claims {
                    Some(claims) if ahead.iter().any(|other| claims.conflict(other)) => ahead.push(claims),
                    Some(_) => return Next::Start(task.id),
                    // Passing it by is safe, since it is compared with whatever is running then.
                    None => {
                        if let Some(left) = PATIENCE.checked_sub(task.since.elapsed()) {
                            return Next::Wait(Some(left));
                        }
                    }
                }
            }
        }
        Next::Wait(None)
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
    pub fn enter(&self, id: TaskId, ended_before: usize) -> Turn<'_> {
        self.lock().waiting.push(Waiting { id, claims: None, since: Instant::now() });
        Turn { queue: self, id, ended_before }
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

    /// Returns true when it is this task's turn, and false once it has been cancelled.
    pub fn wait(&self, look_up: impl Fn() -> Claims) -> bool {
        loop {
            let mut state = self.queue.lock();
            let ended = state.ended;
            let Some(task) = state.waiting(self.id) else { return false };
            (task.claims, task.since) = (None, Instant::now());
            drop(state);

            let claims = look_up();
            let mut state = self.queue.lock();
            let Some(task) = state.waiting(self.id) else { return false };
            task.claims = Some(claims);
            self.queue.changed.notify_all();
            while state.waiting(self.id).is_some() {
                let left = match state.next() {
                    Next::Start(id) if id == self.id => {
                        if state.ended != ended {
                            break;
                        }
                        let place = state.waiting.iter().position(|task| task.id == id);
                        let claims = place.and_then(|place| state.waiting.remove(place).claims);
                        state.running.extend(claims.map(|claims| (id, claims)));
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
        state.ended += running - state.running.len();
        state.waiting.retain(|task| task.id != self.id);
        self.queue.changed.notify_all();
    }
}

/// The entries a job works on: what it takes, and the names it is going to use.
#[derive(Default)]
pub(super) struct Claims {
    entries: HashSet<Key>,
    /// The folders that these are in, up to the root.
    above: HashSet<Key>,
}

/// Paths alone would miss bind mounts and folders that ignore case, and files alone what doesn't exist yet.
#[derive(PartialEq, Eq, Hash)]
enum Key {
    Path(PathBuf),
    File(u64, u64),
}

fn keys(path: &Path) -> impl Iterator<Item = Key> {
    let file = Stat::at(CWD, path).ok().map(|stat| Key::File(stat.stamp.dev, stat.stamp.ino));
    [Some(Key::Path(path.to_owned())), file].into_iter().flatten()
}

impl Claims {
    pub fn of(job: &Job) -> Self {
        let mut claims = Self::default();
        // What folders resolve to, and the trashes for them, since most entries share theirs.
        let (mut real, mut trashes) = (HashMap::new(), HashMap::new());
        // A link only names its source.
        if !matches!(job, Job::Link { .. }) {
            job.sources().into_iter().for_each(|source| claims.add(source, &mut real));
        }
        match job {
            Job::Copy { sources, into } | Job::Move { sources, into } | Job::Link { sources, into } => {
                sources.iter().filter_map(|source| source.file_name()).for_each(|name| claims.add(&into.join(name), &mut real));
            }
            Job::Trash { sources, trash } => {
                for (folder, name) in sources.iter().filter_map(|source| source.parent().zip(source.file_name())) {
                    let on_mount = || mount_top(folder).map(|top| trashes_at(&top)).into_iter().flatten();
                    let trashes = trashes.entry(folder).or_insert_with(|| on_mount().chain([trash.clone()]).collect::<Vec<_>>());
                    for trash in trashes.iter() {
                        claims.add(&trash.join("files").join(name), &mut real);
                        claims.add(&trash.join("info").join(info_name(name)), &mut real);
                    }
                }
            }
            Job::Restore { moves } => {
                for (from, to) in moves {
                    claims.add(to, &mut real);
                    if let Some(info) = info_place(from) {
                        claims.add(&info, &mut real);
                    }
                }
            }
            Job::Delete { .. } => {}
        }
        claims
    }

    fn add(&mut self, path: &Path, real: &mut HashMap<PathBuf, PathBuf>) {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
        let (folder, name) = path.parent().zip(path.file_name()).unwrap_or((&path, OsStr::new("")));
        let resolved = real.entry(folder.to_owned()).or_insert_with(|| resolved(folder));
        for folder in [folder, resolved] {
            self.entries.extend(keys(&folder.join(name)));
            for above in folder.ancestors() {
                if self.above.contains(&Key::Path(above.to_owned())) {
                    break;
                }
                self.above.extend(keys(above));
            }
        }
    }

    /// True unless all their entries are plainly apart: none is the same as, or somewhere inside, one of the other job's.
    pub fn conflict(&self, other: &Self) -> bool {
        let meet = |a: &Self, b: &Self| a.entries.iter().any(|key| b.entries.contains(key) || b.above.contains(key));
        meet(self, other) || meet(other, self)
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
        // The same new name in the same folder, although neither exists yet.
        let restore = |to| Claims::of(&Job::Restore { moves: vec![("/none/x".into(), path(to))] });
        assert!(restore("link/sub/new").conflict(&restore("real/sub/new")));
    }

    fn deleting(path: &str) -> Claims {
        Claims::of(&Job::Delete { sources: vec![path.into()] })
    }

    fn waiting(id: u64, claims: Option<&str>, since: Instant) -> Waiting {
        Waiting { id: TaskId(id), claims: claims.map(deleting), since }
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
        let ready = |id, path| waiting(id, Some(path), now);
        assert_eq!(next(&[], vec![]), Err(false));
        assert_eq!(next(&[(1, "/a")], vec![ready(3, "/c"), ready(4, "/d"), ready(5, "/e")]), Ok(3));
        assert_eq!(next(&[(1, "/a"), (2, "/b")], vec![ready(3, "/c")]), Err(false));
        // Unrelated ones pass one that has to wait, but nothing passes a task it could disturb.
        assert_eq!(next(&[(1, "/a")], vec![ready(3, "/a/x"), ready(4, "/d")]), Ok(4));
        assert_eq!(next(&[(1, "/a")], vec![ready(3, "/a/x"), ready(4, "/a/x/y")]), Err(false));
        assert_eq!(next(&[(1, "/a/x")], vec![ready(3, "/a"), ready(4, "/a/y")]), Err(false));
        // One that is still looking up its paths holds up the others, though not for good.
        assert_eq!(next(&[], vec![waiting(3, None, now), ready(4, "/d")]), Err(true));
        assert_eq!(next(&[], vec![waiting(3, None, long_ago), ready(4, "/d")]), Ok(4));
    }

    #[test]
    fn a_cancelled_task_leaves_the_queue_at_once() {
        let queue = Queue::new();
        // One that never comes back from looking up its paths, and one that hasn't begun.
        let (_stuck, early, last) = (queue.enter(TaskId(1), 0), queue.enter(TaskId(2), 0), queue.enter(TaskId(3), 0));
        queue.cancel(TaskId(1));
        queue.cancel(TaskId(2));
        assert!(!early.wait(|| panic!("a cancelled task looks at its files")));
        assert!(last.wait(|| deleting("/a")));
    }

    #[test]
    fn cancelling_wakes_a_waiting_task() {
        let queue = Queue::new();
        let first = queue.enter(TaskId(1), 0);
        assert!(first.wait(|| deleting("/a")));
        std::thread::scope(|scope| {
            let (sender, receiver) = mpsc::channel();
            let second = queue.enter(TaskId(2), 0);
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
        let first = queue.enter(TaskId(1), 0);
        assert!(first.wait(|| deleting("/a")));
        std::thread::scope(|scope| {
            let (sender, receiver) = mpsc::channel();
            let second = queue.enter(TaskId(2), 0);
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
