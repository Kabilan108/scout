//! Lets two tasks run at once. The others wait, and start in the order they were given, except that a
//! task whose files another one is working on lets unrelated ones go first.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::sys::{resolved, resolved_entry};
use super::trash::clean;
use super::{Job, TaskId};
use crate::Cancel;

const AT_ONCE: usize = 2;
/// How long a task that is still looking up its paths, perhaps on a dead network mount, holds up the ones behind it.
const PATIENCE: Duration = Duration::from_secs(5);

static QUEUE: Queue =
    Queue { state: Mutex::new(State { running: Vec::new(), waiting: VecDeque::new() }), changed: Condvar::new() };

struct Queue {
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    running: Vec<(TaskId, Arc<Claims>)>,
    waiting: VecDeque<Waiting>,
}

struct Waiting {
    id: TaskId,
    claims: Arc<Claims>,
    since: Instant,
    /// Its paths have been looked up, and its thread is waiting for its turn.
    ready: bool,
}

impl State {
    fn next(&self) -> Option<TaskId> {
        if self.running.len() >= AT_ONCE {
            return None;
        }
        for (i, task) in self.waiting.iter().enumerate() {
            if !task.ready {
                if task.since.elapsed() < PATIENCE {
                    return None;
                }
                continue;
            }
            let before = self.waiting.iter().take(i).map(|other| &other.claims);
            if !self.running.iter().map(|(_, claims)| claims).chain(before).any(|theirs| task.claims.conflict(theirs)) {
                return Some(task.id);
            }
        }
        None
    }
}

fn state() -> MutexGuard<'static, State> {
    QUEUE.state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A place in the queue, and then permission to run. Dropping it lets the next task start.
pub(super) struct Turn(TaskId);

impl Turn {
    /// Doesn't touch the file system.
    pub fn queue(id: TaskId, job: &Job) -> Self {
        let claims = Arc::new(Claims::of(job, false));
        state().waiting.push_back(Waiting { id, claims, since: Instant::now(), ready: false });
        Self(id)
    }

    /// Returns true when it is this task's turn, and false as soon as the task is cancelled.
    pub fn wait(&mut self, job: &Job, cancel: &Cancel) -> bool {
        let claims = Arc::new(Claims::of(job, true));
        let mut state = state();
        if let Some(task) = state.waiting.iter_mut().find(|task| task.id == self.0) {
            task.claims = Arc::clone(&claims);
            task.ready = true;
        }
        QUEUE.changed.notify_all();
        while !cancel.is_cancelled() {
            if state.next() == Some(self.0) {
                state.waiting.retain(|task| task.id != self.0);
                state.running.push((self.0, claims));
                QUEUE.changed.notify_all();
                return true;
            }
            state = QUEUE.changed.wait_timeout(state, PATIENCE).unwrap_or_else(PoisonError::into_inner).0;
        }
        false
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut state = state();
        state.running.retain(|(id, _)| *id != self.0);
        state.waiting.retain(|task| task.id != self.0);
        QUEUE.changed.notify_all();
    }
}

/// Makes waiting tasks look again whether they have been cancelled.
pub(super) fn wake() {
    // With the lock held, no task is between looking and going back to sleep.
    let _state = state();
    QUEUE.changed.notify_all();
}

/// The files a job works on, by the paths it was given and by the ones these really lead to.
pub(super) struct Claims {
    sources: HashSet<PathBuf>,
    /// Folders that get new entries, and names that are going to be used.
    targets: HashSet<PathBuf>,
    only_reads: bool,
}

impl Claims {
    pub fn of(job: &Job, look_up: bool) -> Self {
        let mut claims = Self { sources: HashSet::new(), targets: HashSet::new(), only_reads: matches!(job, Job::Copy { .. }) };
        let given = |path: &Path| clean(&std::path::absolute(path).unwrap_or_else(|_| path.to_owned()));
        let mut add_target = |path: &Path| {
            claims.targets.insert(given(path));
            if look_up {
                claims.targets.insert(resolved(path));
            }
        };
        match job {
            Job::Copy { into, .. } | Job::Move { into, .. } | Job::Trash { trash: into, .. } => add_target(into),
            Job::Restore { moves } => moves.iter().for_each(|(_, to)| add_target(to)),
            // A link only takes a free name.
            Job::Link { .. } => return claims,
            Job::Delete { .. } => {}
        }
        for source in job.sources() {
            claims.sources.insert(given(source));
            if look_up {
                claims.sources.insert(resolved_entry(source));
            }
        }
        claims
    }

    /// True if one job removes, or copies, a tree that the other one works in. Adding to the same folder, or to the
    /// folder that a source is in, is no conflict: both only touch their own entries there.
    pub fn conflict(&self, other: &Self) -> bool {
        let meet = |a: &Self, b: &Self| {
            (!(a.only_reads && b.only_reads) && any_inside(&a.sources, &b.sources)) || any_inside(&a.targets, &b.sources)
        };
        meet(self, other) || meet(other, self)
    }
}

/// Whether any of the paths is one of the trees or below it.
fn any_inside(paths: &HashSet<PathBuf>, trees: &HashSet<PathBuf>) -> bool {
    paths.iter().any(|path| path.ancestors().any(|above| trees.contains(above)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_that_must_not_run_together() {
        let path = |p: &str| PathBuf::from(p);
        let copy = |from, into| Job::Copy { sources: vec![path(from)], into: path(into) };
        let move_to = |from, into| Job::Move { sources: vec![path(from)], into: path(into) };
        let delete = |from| Job::Delete { sources: vec![path(from)] };
        let trash = |from| Job::Trash { sources: vec![path(from)], trash: path("/home/Trash") };
        let restore = |from, to| Job::Restore { moves: vec![(path(from), path(to))] };
        let link = |from, into| Job::Link { sources: vec![path(from)], into: path(into) };
        for (a, b, expected) in [
            // The destination is inside what the other one takes away.
            (move_to("/y", "/a/sub"), delete("/a"), true),
            (move_to("/y", "/a/sub"), move_to("/a", "/out"), true),
            (copy("/y", "/a"), trash("/a"), true),
            (copy("/y", "/a/sub"), copy("/a", "/out"), true),
            (restore("/home/Trash/files/x", "/a/b/x"), delete("/a"), true),
            (restore("/x", "/a/b"), delete("/a/b"), true),
            (trash("/x"), delete("/home"), true),
            // The same files, or some of them.
            (delete("/a"), delete("/a/b"), true),
            (copy("/a", "/out"), delete("/a/b"), true),
            (copy("/a/b", "/out"), move_to("/a", "/out"), true),
            // Readers, neighbors and links don't disturb each other.
            (copy("/a", "/out"), copy("/a/b", "/out"), false),
            (copy("/y", "/a"), delete("/a/x"), false),
            (move_to("/y", "/a"), move_to("/z", "/a/sub"), false),
            (trash("/x"), delete("/home/Trash/files/old"), false),
            (delete("/a"), delete("/ab"), false),
            (link("/a", "/a"), delete("/a"), false),
        ] {
            let (first, second) = (Claims::of(&a, false), Claims::of(&b, false));
            assert_eq!(first.conflict(&second), expected, "{a:?} and {b:?}");
            assert_eq!(second.conflict(&first), expected, "{b:?} and {a:?}");
        }
    }
}
