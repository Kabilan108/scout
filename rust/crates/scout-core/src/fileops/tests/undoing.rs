//! Tasks that undo something, and files that change before their turn comes.

use super::random::let_a_tick_pass;
use super::*;
use crate::undo::FileStamp;

const LEFT_ALONE: &str = "has changed since, so it was left alone";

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
