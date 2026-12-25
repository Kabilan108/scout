//! Two jobs whose trees overlap. The copy that one of them is making must not be lost to the other.

use std::process::Command;
use std::sync::atomic::AtomicUsize;

use super::*;

const COPYING: &str = "is still being copied";

struct Setup {
    tree: TempDir,
    other: TempDir,
}

impl Setup {
    /// Y, on another file system, is going to A/sub.
    fn new() -> Option<Self> {
        let tree = tree();
        let other = other_device(&tree)?;
        (0..10).for_each(|i| write(other.path().join(format!("Y/{i}")), &i.to_string()));
        fs::create_dir_all(tree.path().join("A/sub")).unwrap();
        write(tree.path().join("A/before"), "x");
        fs::create_dir(other.path().join("out")).unwrap();
        Some(Self { tree, other })
    }
    fn y(&self) -> PathBuf {
        self.other.path().join("Y")
    }
    fn a(&self) -> PathBuf {
        self.tree.path().join("A")
    }
    fn job(&self) -> Job {
        move_to(&[self.y()], self.a().join("sub"))
    }
    fn assert_moved(&self, p: &Progress) {
        assert_eq!((p.state, &p.errors), (TaskState::Done, &vec![]));
        assert_eq!(names(self.a().join("sub")), ["Y"]);
        (0..10).for_each(|i| assert_eq!(read(self.a().join(format!("sub/Y/{i}"))), i.to_string()));
        assert!(!exists(self.y()));
    }
}

/// Calls `act` once, at the `nth` time that `step` is about something in `folder`.
fn during(
    step: Step,
    folder: PathBuf,
    nth: usize,
    act: impl Fn() + Send + 'static,
) -> impl Fn(Step, &Path, &Cancel) + Send + 'static {
    let count = AtomicUsize::new(0);
    move |now, path, _| {
        if now == step && path.parent() == Some(&folder) && count.fetch_add(1, Ordering::Relaxed) + 1 == nth {
            act();
        }
    }
}

fn hidden_copy(folder: &Path) -> PathBuf {
    let hidden = names(folder).into_iter().find(|name| name.starts_with(".Y.scout-partial-"));
    folder.join(hidden.expect("the copy is under way"))
}

type MakeJob = fn(&Path, &Path) -> Job;

#[test]
fn a_copy_in_progress_is_left_alone() {
    let jobs: [(&str, MakeJob); 8] = [
        ("delete around it", |a, _| Job::Delete { sources: vec![a.to_owned()] }),
        ("move around it", |a, out| move_to(&[a.to_owned()], out.to_owned())),
        ("copy around it", |a, out| copy(&[a.to_owned()], out.to_owned())),
        ("delete it", |a, _| Job::Delete { sources: vec![hidden_copy(&a.join("sub"))] }),
        ("rename it", |a, _| move_to(&[hidden_copy(&a.join("sub"))], a.to_owned())),
        ("trash it", |a, _| Job::Trash { sources: vec![hidden_copy(&a.join("sub"))], trash: a.with_file_name("Trash") }),
        ("delete in it", |a, _| Job::Delete { sources: vec![only_file(&hidden_copy(&a.join("sub")))] }),
        ("rename in it", |a, _| move_to(&[only_file(&hidden_copy(&a.join("sub")))], a.to_owned())),
    ];
    for (what, job) in jobs {
        let Some(s) = Setup::new() else { return };
        let (a, out) = (s.a(), s.other.path().join("out"));
        let seen = Arc::new(Mutex::new(None));
        let step = {
            let (a, out, seen) = (a.clone(), out.clone(), Arc::clone(&seen));
            during(Step::Copy, s.y(), 6, move || {
                *seen.lock().unwrap() = Some(run_unqueued(host(|_, _, _| {}), job(&a, &out), |_| {}));
            })
        };
        let p = run_with(s.job(), step);
        let seen = seen.lock().unwrap().take().expect("the other job ran");
        assert!(seen.errors[0].ends_with(COPYING), "{what}: {:?}", seen.errors);
        s.assert_moved(&p);
        assert!(names(&out).iter().all(|name| !name.contains("scout-partial")), "{what}");
    }
}

fn only_file(folder: &Path) -> PathBuf {
    folder.join(names(folder).first().expect("some files have been copied"))
}

#[test]
fn a_symlink_to_a_copy_in_progress_is_only_a_symlink() {
    let Some(s) = Setup::new() else { return };
    let (sub, link) = (s.a().join("sub"), s.tree.path().join("link"));
    let seen = Arc::new(Mutex::new(None));
    let step = {
        let (link, seen) = (link.clone(), Arc::clone(&seen));
        during(Step::Copy, s.y(), 6, move || {
            symlink(hidden_copy(&sub), &link).unwrap();
            *seen.lock().unwrap() = Some(run_unqueued(host(|_, _, _| {}), Job::Delete { sources: vec![link.clone()] }, |_| {}));
        })
    };
    let p = run_with(s.job(), step);
    assert_eq!(seen.lock().unwrap().take().unwrap().errors, [""; 0]);
    assert!(!exists(link));
    s.assert_moved(&p);
}

#[test]
fn a_finished_copy_is_left_alone_until_its_source_is_gone() {
    let Some(s) = Setup::new() else { return };
    let a = s.a();
    let seen = Arc::new(Mutex::new(None));
    let step = {
        let seen = Arc::clone(&seen);
        during(Step::Remove, s.y(), 1, move || {
            *seen.lock().unwrap() = Some(run_unqueued(host(|_, _, _| {}), Job::Delete { sources: vec![a.clone()] }, |_| {}));
        })
    };
    let p = run_with(s.job(), step);
    let copy = s.a().join("sub/Y");
    assert_eq!(seen.lock().unwrap().take().unwrap().errors, [format!("{}: {COPYING}", copy.display())]);
    s.assert_moved(&p);
    // From then on it is a folder like any other.
    assert_eq!(run(Job::Delete { sources: vec![s.a()] }).state, TaskState::Done);
}

#[test]
fn nothing_is_moved_into_a_copy_in_progress() {
    let Some(s) = Setup::new() else { return };
    let (sub, notes) = (s.a().join("sub"), s.tree.path().join("notes.md"));
    let seen = Arc::new(Mutex::new(None));
    let count = AtomicUsize::new(0);
    let step = {
        let (y, notes, seen) = (s.y(), notes.clone(), Arc::clone(&seen));
        move |step: Step, path: &Path, cancel: &Cancel| {
            if step == Step::Copy && path.parent() == Some(&y) && count.fetch_add(1, Ordering::Relaxed) == 5 {
                let job = move_to(std::slice::from_ref(&notes), hidden_copy(&sub));
                *seen.lock().unwrap() = Some(run_unqueued(host(|_, _, _| {}), job, |_| {}));
                // The cleanup would take it along.
                cancel.cancel();
            }
        }
    };
    assert_eq!(run_with(s.job(), step).state, TaskState::Cancelled);
    let errors = seen.lock().unwrap().take().unwrap().errors;
    assert_eq!(errors, [format!("{}: the destination {COPYING}", notes.display())]);
    assert_eq!(read(notes), "# Notes\n");
}

#[test]
fn other_processes_leave_a_copy_in_progress_alone() {
    const TARGET: &str = "SCOUT_TEST_DELETE";
    if let Some(target) = std::env::var_os(TARGET) {
        let p = run(Job::Delete { sources: vec![target.into()] });
        return println!("{:?} {:?}", p.state, p.errors);
    }
    let Some(s) = Setup::new() else { return };
    let a = s.a();
    let said = Arc::new(Mutex::new(String::new()));
    let step = {
        let said = Arc::clone(&said);
        during(Step::Copy, s.y(), 6, move || {
            let mut child = Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", "fileops::tests::other_jobs::other_processes_leave_a_copy_in_progress_alone", "--nocapture"]);
            let output = child.env(TARGET, &a).output().unwrap();
            *said.lock().unwrap() = String::from_utf8(output.stdout).unwrap();
        })
    };
    let p = run_with(s.job(), step);
    let said = said.lock().unwrap().clone();
    assert!(said.contains("Failed") && said.contains(COPYING), "{said}");
    s.assert_moved(&p);

    // What a killed process left behind isn't locked, and can go.
    let left = s.a().join(".x.scout-partial-0123abcd");
    write(left.join("file"), "x");
    assert_eq!(run(Job::Delete { sources: vec![left] }).errors, [""; 0]);
}

#[test]
fn jobs_on_the_same_files_take_turns() {
    let _alone = hold_up_the_queue();
    let Some(s) = Setup::new() else { return };
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let (sender, events) = std::sync::mpsc::channel();
    let first = {
        let (gate, sender) = (Arc::clone(&gate), sender.clone());
        let step = during(Step::Copy, s.y(), 6, move || {
            sender.send("copying").unwrap();
            drop(gate.1.wait_while(gate.0.lock().unwrap(), |open| !*open).unwrap());
        });
        Task::start_on(host(step), s.job(), || {})
    };
    assert_eq!(events.recv_timeout(LIMIT), Ok("copying"));
    // The same folder by another path.
    symlink(s.tree.path(), s.other.path().join("link")).unwrap();
    let around = Job::Delete { sources: vec![s.other.path().join("link/A")] };
    let step = move |step, _: &Path, _: &Cancel| {
        if step == Step::Remove {
            sender.send("deleting").unwrap();
        }
    };
    let second = Task::start_on(host(step), around, || {});
    // An unrelated job doesn't have to wait behind it.
    let third = Task::start_on(host(|_, _, _| {}), copy(&[s.tree.path().join("notes.md")], s.tree.path().join("beta")), || {});
    assert_eq!(third.wait(LIMIT).expect("it passes the waiting one").state, TaskState::Done);
    assert!(events.recv_timeout(Duration::from_millis(100)).is_err());
    assert!(second.wait(Duration::ZERO).is_none());

    *gate.0.lock().unwrap() = true;
    gate.1.notify_all();
    assert_eq!(first.wait(LIMIT).unwrap().state, TaskState::Done);
    // As the user asked, one after the other.
    assert_eq!(events.recv_timeout(LIMIT), Ok("deleting"));
    let second = second.wait(LIMIT).unwrap();
    assert_eq!((second.state, second.errors), (TaskState::Done, vec![]));
    assert!(!exists(s.a()) && !exists(s.y()));
}
