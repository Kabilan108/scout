//! Renames and new entries beside tasks, which they must keep away from.

use super::other_jobs::{Setup, during, hidden_copy};
use super::queue::Claims;
use super::*;
use crate::fileops::busy::first_busy;

/// A host whose tasks can't look up their paths until the gate opens. Tells when one tries.
fn stalled(gate: &Gate) -> (Host, std::sync::mpsc::Receiver<()>) {
    let (wait, (sender, looking)) = (gate.wait(), std::sync::mpsc::channel());
    let look_up = move |job: &Job| {
        let _ = sender.send(());
        wait();
        Claims::of(job)
    };
    (Host { look_up: Box::new(look_up), ..host(|_, _, _| {}) }, looking)
}

fn is_in_the_way(path: &Path) -> bool {
    busy_with(path) == Some(Busy::InUse)
}

fn renames(from: &Path, to: &Path) -> bool {
    busy_rename(&[(from.to_owned(), to.to_owned())]).is_some()
}

/// Two copies into beta that wait for the gate, so that every other task has to wait.
fn fill_the_queue(base: &Path) -> (Gate, [Task; 2]) {
    let gate = Gate::closed();
    let (sender, copying) = std::sync::mpsc::channel();
    let tasks = ["file2.txt", "file10.txt"].map(|name| {
        let (sender, wait) = (sender.clone(), gate.wait());
        let step = move |step: Step, _: &Path, _: &Cancel| {
            if step == Step::Copy {
                sender.send(()).unwrap();
                wait();
            }
        };
        Task::start_on(host(step), copy(&[base.join(name)], base.join("beta")), || {})
    });
    (0..2).for_each(|_| copying.recv_timeout(LIMIT).unwrap());
    (gate, tasks)
}

fn soon(what: &str, so: impl Fn() -> bool) {
    let start = std::time::Instant::now();
    while !so() {
        assert!(start.elapsed() < LIMIT, "never happened: {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn what_a_task_works_on_is_busy_until_it_ends() {
    let _alone = hold_up_the_queue();
    let tree = tree();
    let base = tree.path();
    let path = |name: &str| base.join(name);
    let (gate, [first, second]) = fill_the_queue(base);
    // The file, the folder it goes to, and the name it is going to have.
    for name in ["file2.txt", "beta", "beta/file2.txt", "beta/file2.txt/x", ""] {
        assert!(is_in_the_way(&path(name)), "{name}");
    }
    assert!(renames(&path("beta"), &path("b")) && renames(&path("notes.md"), &path("beta/file2.txt")));
    // Their neighbors are free.
    for name in ["notes.md", "beta/other", "file2.txt2", "alpha"] {
        assert!(!is_in_the_way(&path(name)), "{name}");
    }
    let pairs = [("notes.md", "n"), ("alpha", "a"), ("file10.txt", "ten"), ("beta", "b")].map(|(a, b)| (path(a), path(b)));
    assert_eq!(busy_rename(&pairs), Some((pairs[2].0.as_path(), Busy::InUse)));
    assert_eq!(busy_rename(&pairs[..2]), None);
    gate.open();
    // Whoever hears of the end finds it out of the way.
    assert_eq!(first.wait(LIMIT).unwrap().state, TaskState::Done);
    assert!(!is_in_the_way(&path("file2.txt")));
    assert_eq!(second.wait(LIMIT).unwrap().state, TaskState::Done);
    assert_eq!(busy_rename(&pairs), None);
}

#[test]
fn renames_see_through_symlinks_of_waiting_tasks() {
    let _alone = hold_up_the_queue();
    let tree = tree();
    let base = tree.path();
    symlink(base.join("alpha"), base.join("link")).unwrap();
    let (gate, tasks) = fill_the_queue(base);
    let remove = Task::start_on(host(|_, _, _| {}), Job::Delete { sources: vec![base.join("link/inner")] }, || {});
    // Even before it has looked up where the link leads.
    assert!(busy_with(&base.join("alpha/inner/new.txt")).is_some());
    assert!(busy_with(&base.join("alpha/inner")).is_some() && is_in_the_way(&base.join("link/inner")));
    soon("it has looked", || busy_with(&base.join("alpha/one.md")).is_none());
    assert!(is_in_the_way(&base.join("alpha/inner")));
    // Cancelled while it waits, it is out of the way at once.
    remove.cancel();
    assert!(!is_in_the_way(&base.join("alpha/inner")));
    assert_eq!(remove.wait(LIMIT).unwrap().state, TaskState::Cancelled);

    // The other way around: the rename goes through the link.
    let remove = Task::start_on(host(|_, _, _| {}), Job::Delete { sources: vec![base.join("alpha/inner")] }, || {});
    assert!(renames(&base.join("link/inner"), &base.join("link/other")));
    assert!(renames(&base.join("link/one.md"), &base.join("link/inner/one.md")));
    soon("it has looked", || !renames(&base.join("link/one.md"), &base.join("link/two.md")));
    remove.cancel();
    gate.open();
    tasks.iter().for_each(|task| assert_eq!(task.wait(LIMIT).unwrap().state, TaskState::Done));
    assert_eq!(read(base.join("alpha/inner/deep.txt")), "hello\n");
}

/// Its task claims the name it is going to have, not the hidden one.
#[test]
fn an_unfinished_copy_is_busy_under_its_hidden_name() {
    let _alone = hold_up_the_queue();
    let Some(s) = Setup::new() else { return };
    let (sub, seen) = (s.a().join("sub"), Arc::new(Mutex::new(Vec::new())));
    symlink(&sub, s.tree.path().join("link")).unwrap();
    let step = {
        let (sub, link, seen) = (sub.clone(), s.tree.path().join("link"), Arc::clone(&seen));
        during(Step::Copy, s.y(), 6, move || {
            let hidden = hidden_copy(&sub);
            let by_link = link.join(hidden.file_name().unwrap());
            // From the folder the tests run in, by the shortest way. The app has only absolute paths.
            let here = std::env::current_dir().unwrap();
            let shared = here.components().zip(hidden.components()).take_while(|(a, b)| a == b).count();
            let up = std::iter::repeat_n("..", here.components().count() - shared).map(Path::new);
            let relative: PathBuf = up.chain(hidden.components().skip(shared).map(|part| Path::new(part.as_os_str()))).collect();
            let busy = [&hidden, &hidden.join("new"), &by_link, &relative, &sub.join("Y"), &sub].map(|path| is_in_the_way(path));
            let free = [sub.join("Z"), sub.join(".Z.scout-partial-0123abcd")].map(|path| !is_in_the_way(&path));
            seen.lock().unwrap().extend([&busy[..], &free[..]].concat());
        })
    };
    let p = run_with(s.job(), step);
    assert_eq!(*seen.lock().unwrap(), [true; 8]);
    s.assert_moved(&p);
}

#[test]
fn renames_wait_for_tasks_to_look_up_their_paths() {
    let _alone = hold_up_the_queue();
    let tree = tree();
    let base = tree.path();
    let path = |name: &str| base.join(name);
    symlink(path("alpha"), path("link")).unwrap();
    let gate = Gate::closed();
    let (host, looking) = stalled(&gate);
    // It hasn't seen that the link leads to alpha.
    let copying = Task::start_on(host, copy(&[path("file2.txt")], path("link/inner")), || {});
    looking.recv_timeout(LIMIT).unwrap();
    let start = std::time::Instant::now();
    // Where the copy goes, and anywhere else, as the paths could lead anywhere.
    for name in ["alpha/inner", "beta/new.txt"] {
        assert_eq!(busy_with(&path(name)), Some(Busy::Starting), "{name}");
    }
    // Many at once cost no more than one.
    let many: Vec<_> = (0..500).map(|i| (path(&format!("beta/{i}")), path(&format!("beta/new{i}")))).collect();
    assert_eq!(busy_rename(&many), Some((many[0].0.as_path(), Busy::Starting)));
    assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
    gate.open();
    assert_eq!(copying.wait(LIMIT).unwrap().state, TaskState::Done);
    assert_eq!((read(path("alpha/inner/file2.txt")), busy_with(&path("alpha/inner"))), ("two\n".into(), None));

    // One that is cancelled before it ran never will, even if it is stuck.
    let gate = Gate::closed();
    let (host, looking) = stalled(&gate);
    let stuck = Task::start_on(host, Job::Delete { sources: vec![path("notes.md")] }, || {});
    looking.recv_timeout(LIMIT).unwrap();
    assert_eq!(busy_with(&path("beta/new.txt")), Some(Busy::Starting));
    stuck.cancel();
    assert_eq!((busy_with(&path("beta/new.txt")), busy_with(&path("notes.md"))), (None, None));
    gate.open();
    assert_eq!(stuck.wait(LIMIT).unwrap().state, TaskState::Cancelled);
    assert!(exists(path("notes.md")));
}

/// It has a name that its task didn't claim, and its original isn't gone yet.
#[test]
fn a_numbered_copy_is_busy_until_its_original_is_gone() {
    let _alone = hold_up_the_queue();
    let Some(s) = Setup::new() else { return };
    let sub = s.a().join("sub");
    write(sub.join("Y"), "taken");
    let seen = Arc::new(Mutex::new(None));
    let step = {
        let (sub, seen) = (sub.clone(), Arc::clone(&seen));
        during(Step::Remove, s.y(), 1, move || {
            let paths = ["Y (2)", "Y (2)/new", "Y (3)"].map(|name| busy_with(&sub.join(name)));
            *seen.lock().unwrap() = Some(paths);
        })
    };
    let p = run_with(s.job(), step);
    assert_eq!((p.state, p.created), (TaskState::Done, vec![sub.join("Y (2)")]));
    assert_eq!(*seen.lock().unwrap(), Some([Some(Busy::InUse), Some(Busy::InUse), None]));
    assert_eq!(busy_with(&sub.join("Y (2)")), None);
}

/// Swapping one would send the rest of the task's files elsewhere.
#[test]
fn every_link_on_the_way_is_busy() {
    let _alone = hold_up_the_queue();
    let tree = tree();
    let path = |name: &str| tree.path().join(name);
    fs::create_dir_all(path("real/target")).unwrap();
    symlink("./middle", path("first")).unwrap();
    symlink(path("a/b"), path("middle")).unwrap();
    symlink("real", path("a")).unwrap();
    symlink("target", path("real/b")).unwrap();
    symlink("real", path("beside")).unwrap();
    let gate = Gate::closed();
    let (sender, copying) = std::sync::mpsc::channel();
    let wait = gate.wait();
    let step = move |step: Step, _: &Path, _: &Cancel| {
        if step == Step::Copy {
            let _ = sender.send(());
            wait();
        }
    };
    let sources = ["file2.txt", "file10.txt"].map(path);
    let task = Task::start_on(host(step), copy(&sources, path("first")), || {});
    copying.recv_timeout(LIMIT).unwrap();
    for name in ["first", "middle", "a", "real", "real/b", "a/b", "real/target"] {
        assert_eq!(busy_with(&path(name)), Some(Busy::InUse), "{name}");
    }
    for name in ["beside", "real/target/other", "real/other", "alpha", "notes.md"] {
        assert_eq!(busy_with(&path(name)), None, "{name}");
    }
    gate.open();
    assert_eq!(task.wait(LIMIT).unwrap().state, TaskState::Done);
    assert_eq!(names(path("real/target")), ["file10.txt", "file2.txt"]);
}

/// Between the look at all renames and the one at each.
#[test]
fn a_task_that_just_ended_blames_no_file() {
    let renames = ["a", "b"].map(|name| (PathBuf::from("/").join(name), PathBuf::from("/new").join(name)));
    fn answers(all: &[Option<Busy>]) -> impl FnMut(&[&Path]) -> Option<Busy> {
        let mut all = all.iter().copied();
        move |_| all.next().unwrap()
    }
    let (in_use, starting) = (Some(Busy::InUse), Some(Busy::Starting));
    assert_eq!(first_busy(&renames, answers(&[in_use, None]), |_| false), None);
    assert_eq!(first_busy(&renames, answers(&[in_use, starting]), |_| false), Some((Path::new("/a"), Busy::Starting)));
    let second = |paths: &[&Path]| paths[0] == Path::new("/b");
    assert_eq!(first_busy(&renames, answers(&[in_use]), second), Some((Path::new("/b"), Busy::InUse)));
    // Nothing to ask about, whatever the tasks do.
    assert_eq!(first_busy(&[], answers(&[]), |_| true), None);
}

/// If it were let through between two files, the rest of them would land elsewhere, and the task would end as if all was
/// well.
#[test]
fn renames_on_the_way_cannot_redirect_a_task() {
    let _alone = hold_up_the_queue();
    for through_folder in [false, true] {
        let tree = tree();
        let path = |name: &str| tree.path().join(name);
        fs::create_dir(path("target")).unwrap();
        fs::create_dir(path("elsewhere")).unwrap();
        // link1 -> link2 -> target, or a/b where a -> real and real/b -> ../target.
        let (into, renamed) = if through_folder { (path("a/b"), path("real")) } else { (path("link1"), path("link2")) };
        if through_folder {
            fs::create_dir(&renamed).unwrap();
            symlink("real", path("a")).unwrap();
            symlink("../target", path("real/b")).unwrap();
        } else {
            symlink("link2", path("link1")).unwrap();
            symlink("target", path("link2")).unwrap();
        }
        let asked = Arc::new(AtomicU64::new(0));
        let step = {
            // When the first file goes in, as a user's rename could come. The folder is open by then, so this can't send
            // that one elsewhere, but the next.
            let (first, renamed, asked) = (into.join("file2.txt"), renamed.clone(), Arc::clone(&asked));
            move |step: Step, to: &Path, _: &Cancel| {
                if step != Step::Rename || to != first {
                    return;
                }
                asked.fetch_add(1, Ordering::Relaxed);
                let old = renamed.with_extension("old");
                if renames(&renamed, &old) {
                    return;
                }
                fs::rename(&renamed, old).unwrap();
                if through_folder {
                    fs::create_dir(&renamed).unwrap();
                    symlink("../elsewhere", renamed.join("b")).unwrap();
                } else {
                    symlink("elsewhere", &renamed).unwrap();
                }
            }
        };
        let p = run_with(move_to(&[path("file2.txt"), path("file10.txt")], into), step);
        assert_eq!((p.state, asked.load(Ordering::Relaxed)), (TaskState::Done, 1));
        assert_eq!(names(path("target")), ["file10.txt", "file2.txt"]);
        assert_eq!(names(path("elsewhere")), [""; 0]);
    }
}
