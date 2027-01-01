//! Tasks that undo something, and files that change before their turn comes.

use super::faults::{Mount, child_root, with_mounts};
use super::random::let_a_tick_pass;
use super::*;
use crate::undo::FileStamp;

const LEFT_ALONE: &str = "changed since, so it was left alone";

fn stamps(paths: &[PathBuf]) -> Vec<FileStamp> {
    paths.iter().map(|path| FileStamp::of(path).unwrap()).collect()
}

/// Another program puts its own file there, and keeps the old one.
fn swap(path: &Path) {
    let_a_tick_pass();
    fs::rename(path, path.with_extension("kept")).unwrap();
    write(path, "theirs");
}

/// Plays the other program once, at `step` for `path`.
fn swapping(step: Step, path: PathBuf, victim: PathBuf) -> Host {
    let done = AtomicBool::new(false);
    host(move |now, at, _| {
        if now == step && at == path && !done.swap(true, Ordering::Relaxed) {
            swap(&victim);
        }
    })
}

fn run_undo(host: Host, job: Job, recorded: Vec<FileStamp>) -> Progress {
    Task::start_recorded(host, job, Some(recorded), || {}).wait(LIMIT).expect("the task ends")
}

#[test]
fn a_file_swapped_while_another_goes_back_is_left_alone() {
    let tree = tree();
    let base = tree.path();
    let names = ["a", "b", "c"];
    let there = names.map(|name| base.join("beta").join(name));
    there.iter().for_each(|path| write(path, "ours"));
    let moves: Vec<_> = there.iter().cloned().zip(names.map(|name| base.join(name))).collect();
    let host = swapping(Step::Rename, base.join("a"), there[1].clone());
    let p = run_undo(host, Job::Restore { moves: moves.clone() }, stamps(&there));
    assert_eq!(p.errors, [format!("{}: {LEFT_ALONE}", there[1].display())]);
    assert_eq!((p.state, p.moved), (TaskState::Failed, vec![moves[0].clone(), moves[2].clone()]));
    assert_eq!((read(&there[1]), exists(base.join("b"))), ("theirs".into(), false));
}

#[test]
fn an_undone_copy_swapped_meanwhile_is_not_trashed() {
    let tree = tree();
    let base = tree.path();
    let trash = base.join("Trash");
    let sources = ["a", "b"].map(|name| base.join("beta").join(name)).to_vec();
    sources.iter().for_each(|path| write(path, "ours"));
    let host = swapping(Step::Rename, trash.join("files/a"), sources[1].clone());
    let p = run_undo(host, Job::Trash { sources: sources.clone(), trash: trash.clone() }, stamps(&sources));
    assert_eq!(p.errors, [format!("{}: {LEFT_ALONE}", sources[1].display())]);
    assert_eq!((read(&sources[1]), names(trash.join("files"))), ("theirs".into(), vec!["a".into()]));
}

/// Swapped after the last look at it, and just before it is copied.
#[test]
fn a_file_swapped_before_it_is_copied_back_stays() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let (there, back) = (other.path().join("a"), tree.path().join("new/a"));
    write(&there, "ours");
    let recorded = stamps(std::slice::from_ref(&there));
    let host = swapping(Step::Copy, there.clone(), there.clone());
    let p = run_undo(host, Job::Restore { moves: vec![(there.clone(), back.clone())] }, recorded);
    assert_eq!(p.errors, [format!("{}: {LEFT_ALONE}", there.display())]);
    assert_eq!((read(&there), exists(tree.path().join("new")), p.moved), ("theirs".into(), false, vec![]));
}

#[test]
fn an_unchanged_undo_goes_through() {
    let tree = tree();
    let there: Vec<_> = ["file2.txt", "file10.txt"].map(|name| tree.path().join(name)).to_vec();
    let moves = there.iter().map(|path| (path.clone(), path.with_extension("back"))).collect();
    assert_eq!(run_undo(host(|_, _, _| {}), Job::Restore { moves }, stamps(&there)).errors, [""; 0]);
}

/// The same as on one disk: what was measured and copied by then is ours, and goes on.
#[test]
fn a_file_swapped_while_another_goes_back_across_disks_is_left_alone() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let there = ["a", "b"].map(|name| other.path().join(name));
    there.iter().for_each(|path| write(path, "ours"));
    let moves: Vec<_> = there.iter().cloned().zip(["a", "b"].map(|name| tree.path().join(name))).collect();
    let host = swapping(Step::Copy, there[0].clone(), there[1].clone());
    let p = run_undo(host, Job::Restore { moves: moves.clone() }, stamps(&there));
    assert_eq!(p.errors, [format!("{}: {LEFT_ALONE}", there[1].display())]);
    assert_eq!((p.moved, read(&there[1]), exists(&moves[1].1)), (vec![moves[0].clone()], "theirs".into(), false));
}

#[test]
fn a_file_swapped_while_it_is_copied_back_stays() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let (there, back) = (other.path().join("a"), tree.path().join("a"));
    write(&there, "ours");
    let recorded = stamps(std::slice::from_ref(&there));
    let host = swapping(Step::Bytes, there.clone(), there.clone());
    let p = run_undo(host, Job::Restore { moves: vec![(there.clone(), back.clone())] }, recorded);
    let why = "copied, but the original was kept: it changed during the move";
    assert_eq!(p.errors, [format!("{}: {why}", there.display())]);
    assert_eq!((read(&there), read(&back), p.moved), ("theirs".into(), "ours".into(), vec![]));
}

/// Nothing of the other one is copied, which could take long.
#[test]
fn a_folder_replaced_while_it_is_measured_stays() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let there = other.path().join("folder");
    write(there.join("ours"), "ours");
    write(other.path().join("theirs/theirs"), "theirs");
    let recorded = stamps(std::slice::from_ref(&there));
    let copied = Arc::new(AtomicBool::new(false));
    let host = {
        let (there, copied, root) = (there.clone(), Arc::clone(&copied), other.path().to_owned());
        host(move |step, path, _| {
            if step == Step::Measure && path == there.join("ours") {
                fs::rename(&there, root.join("kept")).unwrap();
                fs::rename(root.join("theirs"), &there).unwrap();
            }
            copied.fetch_or(step == Step::Copy, Ordering::Relaxed);
        })
    };
    let p = run_undo(host, Job::Restore { moves: vec![(there.clone(), tree.path().join("new/folder"))] }, recorded);
    assert_eq!(p.errors, [format!("{}: {LEFT_ALONE}", there.display())]);
    assert_eq!((read(there.join("theirs")), exists(tree.path().join("new"))), ("theirs".into(), false));
    assert!(!copied.load(Ordering::Relaxed));
}

/// Undo has looked at the files since the other task began, so that one says nothing about them.
#[test]
fn undo_goes_by_its_own_stamps_after_another_task() {
    let _alone = hold_up_the_queue();
    let tree = tree();
    let file = tree.path().join("notes.md");
    let gate = Gate::closed();
    let (sender, started) = std::sync::mpsc::channel();
    let wait = gate.wait();
    let step = move |step: Step, _: &Path, _: &Cancel| {
        if step == Step::Copy {
            let _ = sender.send(());
            wait();
        }
    };
    let first = Task::start_on(host(step), copy(std::slice::from_ref(&file), tree.path().join("beta")), || {});
    started.recv_timeout(LIMIT).unwrap();
    let job = Job::Trash { sources: vec![file.clone()], trash: tree.path().join("Trash") };
    let undo = Task::start_recorded(host(|_, _, _| {}), job, Some(stamps(std::slice::from_ref(&file))), || {});
    swap(&file);
    gate.open();
    first.wait(LIMIT).unwrap();
    assert_eq!(undo.wait(LIMIT).unwrap().errors, [format!("{}: {LEFT_ALONE}", file.display())]);
    assert_eq!(read(file), "theirs");
}

/// A file that got the number of the one before it isn't that one, whatever the task has moved since.
#[test]
fn a_birth_time_that_differs_is_another_file() {
    let tree = tree();
    let now = sys::Stat::at(CWD, tree.path().join("notes.md")).unwrap();
    assert!(tree.path().join("notes.md").metadata().unwrap().created().is_ok(), "it has no birth times");
    let before = FileStamp { born_ns: now.stamp.born_ns - 1, ..now.stamp };
    assert!(now.has_stamp(&now.stamp, false) && now.has_stamp(&now.stamp, true));
    assert!(!now.has_stamp(&before, false) && !now.has_stamp(&before, true));
}

/// There the only time that could tell a file from its successor changes when another name of the file is moved.
#[test]
fn two_names_of_one_file_go_back_without_birth_times() {
    if let Some(root) = child_root() {
        let bare = root.join("bare");
        for names in [["a", "b"], ["c", "d"]] {
            let there = names.map(|name| bare.join("beta").join(name));
            write(&there[0], "ours");
            fs::hard_link(&there[0], &there[1]).unwrap();
            assert!(there[0].metadata().unwrap().created().is_err(), "it has birth times");
        }
        let slowly = |act: Box<dyn Fn(&Path) + Send>| {
            host(move |step, path, _| {
                if step == Step::Rename {
                    let_a_tick_pass();
                    act(path);
                }
            })
        };
        let moves = |names: [&str; 2]| names.map(|name| (bare.join("beta").join(name), bare.join(name))).to_vec();
        let both = moves(["a", "b"]);
        let recorded = stamps(&both.iter().map(|(from, _)| from.clone()).collect::<Vec<_>>());
        let p = run_undo(slowly(Box::new(|_| {})), Job::Restore { moves: both.clone() }, recorded);
        assert_eq!((p.errors, p.moved), (vec![], both));
        // Another file in the place of the second name is still noticed.
        let both = moves(["c", "d"]);
        let recorded = stamps(&both.iter().map(|(from, _)| from.clone()).collect::<Vec<_>>());
        let (first, second) = (both[0].1.clone(), both[1].0.clone());
        let swap_second = {
            let second = second.clone();
            slowly(Box::new(move |path| {
                if path == first {
                    swap(&second)
                }
            }))
        };
        let p = run_undo(swap_second, Job::Restore { moves: both.clone() }, recorded);
        assert_eq!(p.errors, [format!("{}: {LEFT_ALONE}", second.display())]);
        return assert_eq!(read(second), "theirs");
    }
    let tree = tree();
    let bare = tree.path().join("bare");
    fs::create_dir(&bare).unwrap();
    with_mounts("undoing::two_names_of_one_file_go_back_without_birth_times", tree.path(), &[(Mount::Bare, &bare)]);
}
