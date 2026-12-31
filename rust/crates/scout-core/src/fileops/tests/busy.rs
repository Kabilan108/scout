//! Renames and new entries beside tasks, which they must keep away from.

use super::other_jobs::{Setup, during, hidden_copy};
use super::*;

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
        assert!(is_busy(&path(name)), "{name}");
    }
    assert!(renames(&path("beta"), &path("b")) && renames(&path("notes.md"), &path("beta/file2.txt")));
    // Their neighbors are free.
    for name in ["notes.md", "beta/other", "file2.txt2", "alpha"] {
        assert!(!is_busy(&path(name)), "{name}");
    }
    let pairs = [("notes.md", "n"), ("alpha", "a"), ("file10.txt", "ten"), ("beta", "b")].map(|(a, b)| (path(a), path(b)));
    assert_eq!(busy_rename(&pairs), Some(&pairs[2]));
    assert_eq!(busy_rename(&pairs[..2]), None);
    gate.open();
    // Whoever hears of the end finds it out of the way.
    assert_eq!(first.wait(LIMIT).unwrap().state, TaskState::Done);
    assert!(!is_busy(&path("file2.txt")));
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
    // By the name it was given, right away.
    assert!(is_busy(&base.join("link/inner")));
    soon("it looks up what the link leads to", || is_busy(&base.join("alpha/inner/new.txt")));
    assert!(is_busy(&base.join("alpha/inner")));
    assert!(!is_busy(&base.join("alpha/one.md")));
    // Cancelled while it waits, it is out of the way at once.
    remove.cancel();
    assert!(!is_busy(&base.join("alpha/inner")));
    assert_eq!(remove.wait(LIMIT).unwrap().state, TaskState::Cancelled);

    // The other way around: the rename goes through the link.
    let remove = Task::start_on(host(|_, _, _| {}), Job::Delete { sources: vec![base.join("alpha/inner")] }, || {});
    assert!(renames(&base.join("link/inner"), &base.join("link/other")));
    assert!(renames(&base.join("link/one.md"), &base.join("link/inner/one.md")));
    assert!(!renames(&base.join("link/one.md"), &base.join("link/two.md")));
    remove.cancel();
    gate.open();
    tasks.iter().for_each(|task| assert_eq!(task.wait(LIMIT).unwrap().state, TaskState::Done));
    assert_eq!(read(base.join("alpha/inner/deep.txt")), "hello\n");
}

/// Its task claims the name it is going to have, not the hidden one.
#[test]
fn an_unfinished_copy_is_busy_under_its_hidden_name() {
    let Some(s) = Setup::new() else { return };
    let (sub, seen) = (s.a().join("sub"), Arc::new(Mutex::new(Vec::new())));
    symlink(&sub, s.tree.path().join("link")).unwrap();
    let step = {
        let (sub, link, seen) = (sub.clone(), s.tree.path().join("link"), Arc::clone(&seen));
        during(Step::Copy, s.y(), 6, move || {
            let hidden = hidden_copy(&sub);
            let by_link = link.join(hidden.file_name().unwrap());
            let busy = [&hidden, &hidden.join("new"), &by_link, &sub.join("Y"), &sub].map(|path| is_busy(path));
            let free = [sub.join("Z"), sub.join(".Z.scout-partial-0123abcd")].map(|path| !is_busy(&path));
            seen.lock().unwrap().extend([&busy[..], &free[..]].concat());
        })
    };
    let p = run_with(s.job(), step);
    assert_eq!(*seen.lock().unwrap(), [true; 7]);
    s.assert_moved(&p);
}
