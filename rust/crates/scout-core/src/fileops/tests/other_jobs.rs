//! Two jobs whose trees overlap. The copy that one of them is making must not be lost to the other.

use std::process::Command;
use std::sync::atomic::AtomicUsize;

use super::faults::{Mount, child_root, with_mounts};
use super::*;

const COPYING: &str = "is still being copied";

pub(super) struct Setup {
    pub tree: TempDir,
    other: TempDir,
}

impl Setup {
    /// Y, on another file system, is going to A/sub.
    pub fn new() -> Option<Self> {
        let tree = tree();
        let other = other_device(&tree)?;
        (0..10).for_each(|i| write(other.path().join(format!("Y/{i}")), &i.to_string()));
        fs::create_dir_all(tree.path().join("A/sub")).unwrap();
        write(tree.path().join("A/before"), "x");
        fs::create_dir(other.path().join("out")).unwrap();
        Some(Self { tree, other })
    }
    pub fn y(&self) -> PathBuf {
        self.other.path().join("Y")
    }
    pub fn a(&self) -> PathBuf {
        self.tree.path().join("A")
    }
    pub fn job(&self) -> Job {
        move_to(&[self.y()], self.a().join("sub"))
    }
    pub fn assert_moved(&self, p: &Progress) {
        assert_eq!((p.state, &p.errors), (TaskState::Done, &vec![]));
        assert_eq!(names(self.a().join("sub")), ["Y"]);
        (0..10).for_each(|i| assert_eq!(read(self.a().join(format!("sub/Y/{i}"))), i.to_string()));
        assert!(!exists(self.y()));
    }
}

/// Calls `act` once, at the `nth` time that `step` is about something in `folder`.
pub(super) fn during(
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

pub(super) fn hidden_copy(folder: &Path) -> PathBuf {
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

/// Y is one big file here.
fn single_file() -> Option<Setup> {
    let s = Setup::new()?;
    fs::remove_dir_all(s.y()).unwrap();
    write(s.y(), "one file");
    Some(s)
}

#[test]
fn a_single_file_in_progress_is_left_alone() {
    let jobs: [(&str, MakeJob); 5] = [
        ("delete around it", |a, _| Job::Delete { sources: vec![a.to_owned()] }),
        ("copy around it", |a, out| copy(&[a.to_owned()], out.to_owned())),
        ("delete it", |a, _| Job::Delete { sources: vec![hidden_copy(&a.join("sub"))] }),
        ("rename it", |a, _| move_to(&[hidden_copy(&a.join("sub"))], a.to_owned())),
        ("trash it", |a, _| Job::Trash { sources: vec![hidden_copy(&a.join("sub"))], trash: a.with_file_name("Trash") }),
    ];
    for (what, job) in jobs {
        let Some(s) = single_file() else { return };
        let (a, out) = (s.a(), s.other.path().join("out"));
        let seen = Arc::new(Mutex::new(None));
        let step = {
            let seen = Arc::clone(&seen);
            during(Step::Bytes, s.other.path().to_owned(), 1, move || {
                *seen.lock().unwrap() = Some(run_unqueued(host(|_, _, _| {}), job(&a, &out), |_| {}));
            })
        };
        let p = run_with(s.job(), step);
        let seen = seen.lock().unwrap().take().expect("the other job ran");
        assert!(seen.errors[0].ends_with(COPYING), "{what}: {:?}", seen.errors);
        assert_eq!((p.state, p.errors), (TaskState::Done, vec![]), "{what}");
        assert_eq!(read(s.a().join("sub/Y")), "one file");
    }
}

#[test]
fn a_source_stays_when_its_copy_was_carried_away() {
    // Another program, or a second scout, renames the folder that the copy is going to.
    for sync in [1, 2] {
        let Some(s) = Setup::new() else { return };
        let (a, elsewhere) = (s.a(), s.tree.path().join("elsewhere"));
        let step = {
            let (a, elsewhere) = (a.clone(), elsewhere.clone());
            let count = AtomicUsize::new(0);
            move |step: Step, _: &Path, _: &Cancel| {
                if step == Step::Sync && count.fetch_add(1, Ordering::Relaxed) + 1 == sync {
                    fs::rename(&a, &elsewhere).unwrap();
                }
            }
        };
        let p = run_with(s.job(), step);
        let error = "copied, but the original was kept, because the copy was moved or deleted meanwhile";
        assert_eq!((p.state, p.created, p.moved), (TaskState::Failed, vec![], vec![]));
        assert_eq!(p.errors, [format!("{}: {error}", s.y().display())]);
        assert_eq!((names(s.y()).len(), names(elsewhere.join("sub/Y")).len()), (10, 10));
    }
}

#[test]
fn a_folder_swapped_right_after_it_was_made_is_not_ours() {
    let Some(s) = Setup::new() else { return };
    let (sub, aside) = (s.a().join("sub"), s.tree.path().join("aside"));
    let step = {
        let sub = sub.clone();
        during(Step::Made, s.other.path().to_owned(), 1, move || {
            let hidden = hidden_copy(&sub);
            fs::rename(&hidden, &aside).unwrap();
            write(hidden.join("keep"), "theirs");
        })
    };
    let p = run_with(s.job(), step);
    assert_eq!((p.state, p.moved, names(s.y()).len()), (TaskState::Failed, vec![], 10));
    assert_eq!(read(hidden_copy(&sub).join("keep")), "theirs");
    assert_eq!(names(hidden_copy(&sub)), ["keep"]);
}

#[test]
fn a_copy_known_twice_stays_known() {
    let tree = tree();
    let folder: OwnedFd = fs::File::open(tree.path()).unwrap().into();
    let (one, two) = (staging::Staging::new(&folder).unwrap(), staging::Staging::new(&folder).unwrap());
    drop(one);
    assert!(staging::holds(&sys::resolved(tree.path())));
    drop(two);
    assert!(!staging::holds(&sys::resolved(tree.path())));
}

#[test]
fn jobs_wait_for_each_other_through_a_bind_mount() {
    if let Some(root) = child_root() {
        let near = tempfile::tempdir_in(&root).unwrap();
        let Some(other) = other_device(&near) else { return };
        let y = other.path().join("Y");
        (0..10).for_each(|i| write(y.join(i.to_string()), "x"));
        let gate = Gate::closed();
        let (sender, copying) = std::sync::mpsc::channel();
        let step = {
            let wait = gate.wait();
            during(Step::Copy, y.clone(), 6, move || {
                sender.send(()).unwrap();
                wait();
            })
        };
        let first = Task::start_on(host(step), move_to(std::slice::from_ref(&y), root.join("mnt/sub")), || {});
        copying.recv_timeout(LIMIT).unwrap();
        let sub = root.join("victim/sub");
        let trash = Job::Trash { sources: vec![sub.clone()], trash: root.join("Trash") };
        let second = Task::start_on(host(|_, _, _| {}), trash, || {});
        assert!(second.wait(Duration::from_millis(200)).is_none());
        assert!(exists(&sub));
        gate.open();
        let (first, second) = (first.wait(LIMIT).unwrap(), second.wait(LIMIT).unwrap());
        assert_eq!((first.state, first.errors), (TaskState::Done, vec![]));
        assert_eq!((second.state, second.errors), (TaskState::Done, vec![]));
        assert!(!exists(&y) && !exists(&sub));
        return assert_eq!(names(root.join("Trash/files/sub/Y")).len(), 10);
    }
    let tree = tree();
    let base = tree.path();
    fs::create_dir_all(base.join("victim/sub")).unwrap();
    fs::create_dir(base.join("mnt")).unwrap();
    let mounts = [(Mount::Again(&base.join("victim")), &*base.join("mnt"))];
    with_mounts("other_jobs::jobs_wait_for_each_other_through_a_bind_mount", base, &mounts);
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
    const JOB: &str = "SCOUT_TEST_JOB";
    if let Some(folder) = std::env::var_os(JOB) {
        let a = PathBuf::from(folder);
        let hidden = hidden_copy(&a.join("sub"));
        let trash = Job::Trash { sources: vec![hidden.clone()], trash: a.with_file_name("Trash") };
        for job in [trash, Job::Delete { sources: vec![hidden] }, Job::Delete { sources: vec![a] }] {
            let p = run(job);
            println!("{:?} {:?}", p.state, p.errors);
        }
        return;
    }
    for (setup, step, parent) in [
        (Setup::new as fn() -> Option<Setup>, Step::Copy, Setup::y as fn(&Setup) -> PathBuf),
        (single_file, Step::Bytes, |s| s.other.path().to_owned()),
    ] {
        let Some(s) = setup() else { return };
        let a = s.a();
        let said = Arc::new(Mutex::new(String::new()));
        let step = {
            let said = Arc::clone(&said);
            during(step, parent(&s), 1, move || {
                let mut child = Command::new(std::env::current_exe().unwrap());
                child.args([
                    "--exact",
                    "fileops::tests::other_jobs::other_processes_leave_a_copy_in_progress_alone",
                    "--nocapture",
                ]);
                let output = child.env(JOB, &a).output().unwrap();
                *said.lock().unwrap() = String::from_utf8(output.stdout).unwrap();
            })
        };
        let p = run_with(s.job(), step);
        let said = said.lock().unwrap().clone();
        assert_eq!((said.matches("Failed").count(), said.matches(COPYING).count()), (3, 3), "{said}");
        assert_eq!((p.state, p.errors), (TaskState::Done, vec![]));
        assert!(exists(s.a().join("sub/Y")) && !exists(s.y()));
    }

    // What a killed process left behind isn't locked, and can go.
    let tree = tree();
    let left = [".x.scout-partial-0123abcd/file", ".y.scout-partial-0123abcd"].map(|name| tree.path().join(name));
    left.iter().for_each(|path| write(path, "x"));
    let sources = vec![left[0].parent().unwrap().to_owned(), left[1].clone()];
    assert_eq!(run(Job::Delete { sources }).errors, [""; 0]);
}

#[test]
fn jobs_on_the_same_files_take_turns() {
    let _alone = hold_up_the_queue();
    let Some(s) = Setup::new() else { return };
    let gate = Gate::closed();
    let (sender, events) = std::sync::mpsc::channel();
    let first = {
        let (wait, sender) = (gate.wait(), sender.clone());
        let step = during(Step::Copy, s.y(), 6, move || {
            sender.send("copying").unwrap();
            wait();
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

    gate.open();
    assert_eq!(first.wait(LIMIT).unwrap().state, TaskState::Done);
    // As the user asked, one after the other.
    assert_eq!(events.recv_timeout(LIMIT), Ok("deleting"));
    let second = second.wait(LIMIT).unwrap();
    assert_eq!((second.state, second.errors), (TaskState::Done, vec![]));
    assert!(!exists(s.a()) && !exists(s.y()));
}

#[test]
fn a_waiting_task_leaves_replaced_files_alone() {
    let _alone = hold_up_the_queue();
    let tree = tree();
    let (beta, gate) = (tree.path().join("beta"), Gate::closed());
    let pkg = beta.join("pkg");
    write(pkg.join("old.txt"), "old");
    write(tree.path().join("new/pkg/new.txt"), "new");
    let (sender, started) = std::sync::mpsc::channel();
    let hold = during(Step::Remove, pkg.clone(), 1, {
        let wait = gate.wait();
        move || {
            sender.send(()).unwrap();
            wait();
        }
    });
    let delete = |path: &Path| Job::Delete { sources: vec![path.to_owned()] };
    let first = Task::start_on(host(hold), delete(&pkg), || {});
    started.recv_timeout(LIMIT).unwrap();
    let quiet = || host(|_, _, _| {});
    let moving = Task::start_on(quiet(), move_to(&[tree.path().join("new/pkg")], beta.clone()), || {});
    // Given while the old folder was still there, and while nothing was called "doc" yet.
    let again = Task::start_on(quiet(), delete(&pkg), || {});
    write(tree.path().join("doc"), "doc");
    let copying = Task::start_on(quiet(), copy(&[tree.path().join("doc"), pkg.clone()], beta.clone()), || {});
    let not_yet = Task::start_on(quiet(), delete(&beta.join("doc")), || {});
    gate.open();
    assert_eq!(first.wait(LIMIT).unwrap().state, TaskState::Done);
    assert_eq!(moving.wait(LIMIT).unwrap().state, TaskState::Done);
    let problem = |path: &Path| {
        vec![format!("{}: {}", path.display(), "changed while waiting for another task, so nothing was done with it")]
    };
    assert_eq!(again.wait(LIMIT).unwrap().errors, problem(&pkg));
    assert_eq!(copying.wait(LIMIT).unwrap().errors, problem(&pkg));
    assert_eq!(not_yet.wait(LIMIT).unwrap().errors, problem(&beta.join("doc")));
    assert_eq!((read(pkg.join("new.txt")), read(beta.join("doc"))), ("new".into(), "doc".into()));
}
