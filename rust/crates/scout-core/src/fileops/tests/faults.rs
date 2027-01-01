//! What happens when something goes wrong, or another program interferes at the worst moment.

use std::os::unix::ffi::OsStringExt;
use std::process::Command;

use super::*;

/// Runs `act` once, at the first `step` for `path`.
fn at<F: Fn(&Cancel) + Send + 'static>(step: Step, path: &Path, act: F) -> impl Fn(Step, &Path, &Cancel) + Send + use<F> {
    let path = path.to_owned();
    at_any(step, move |p| p == path, act)
}

fn at_any(
    step: Step,
    when: impl Fn(&Path) -> bool + Send + 'static,
    act: impl Fn(&Cancel) + Send + 'static,
) -> impl Fn(Step, &Path, &Cancel) + Send + 'static {
    let done = AtomicBool::new(false);
    move |now, path, cancel| {
        if now == step && when(path) && !done.swap(true, Ordering::Relaxed) {
            act(cancel);
        }
    }
}

const LEFT: &str = "changed during the move, so it was left in place";

#[test]
fn cross_device_move_keeps_late_arrivals() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let (pkg, moved) = (other.path().join("pkg"), tree.path().join("beta/pkg"));
    for name in ["copied/a", "edited", "grown", "replaced", "swapped/old"] {
        write(pkg.join(name), "before");
    }
    fs::create_dir(pkg.join("folder")).unwrap();
    let step = {
        let pkg = pkg.clone();
        // Everything has been copied, and nothing removed yet.
        at(Step::Remove, &pkg.clone(), move |_| {
            let mtime = pkg.join("edited").metadata().unwrap().modified().unwrap();
            write(pkg.join("late"), "late");
            write(pkg.join("copied/late"), "late");
            // Same size, so only the time tells.
            fs::write(pkg.join("edited"), "after!").unwrap();
            fs::File::open(pkg.join("edited")).unwrap().set_modified(mtime + Duration::from_nanos(1)).unwrap();
            // Same time, so only the size tells.
            let mtime = pkg.join("grown").metadata().unwrap().modified().unwrap();
            fs::write(pkg.join("grown"), "before and after").unwrap();
            fs::File::open(pkg.join("grown")).unwrap().set_modified(mtime).unwrap();
            // Same size and time, and perhaps the old inode number.
            let mtime = pkg.join("replaced").metadata().unwrap().modified().unwrap();
            fs::remove_file(pkg.join("replaced")).unwrap();
            write(pkg.join("replaced"), "theirs");
            fs::File::open(pkg.join("replaced")).unwrap().set_modified(mtime).unwrap();
            // A new folder in place of the old one.
            fs::remove_dir(pkg.join("folder")).unwrap();
            fs::create_dir(pkg.join("folder")).unwrap();
            fs::remove_dir_all(pkg.join("swapped")).unwrap();
            write(pkg.join("swapped/old"), "theirs");
        })
    };
    let p = run_with(move_to(std::slice::from_ref(&pkg), tree.path().join("beta")), step);
    assert_eq!(p.state, TaskState::Failed);
    assert_eq!(p.moved, [(pkg.clone(), moved.clone())]);
    let mut left = ["late", "copied/late", "edited", "grown", "replaced", "folder", "swapped"]
        .map(|name| format!("{}: {LEFT}", pkg.join(name).display()))
        .to_vec();
    left.push(format!("{}: copied, but the original could not be fully removed", pkg.display()));
    let mut errors = p.errors;
    errors.sort();
    left.sort();
    assert_eq!(errors, left);
    // What was copied unchanged is gone from the source, and everything else is still there.
    assert_eq!(names(&pkg), ["copied", "edited", "folder", "grown", "late", "replaced", "swapped"]);
    assert_eq!(names(pkg.join("copied")), ["late"]);
    assert_eq!(read(pkg.join("edited")), "after!");
    assert_eq!(read(pkg.join("replaced")), "theirs");
    assert_eq!(read(pkg.join("swapped/old")), "theirs");
    for name in ["copied/a", "edited", "grown", "replaced", "swapped/old"] {
        assert_eq!(read(moved.join(name)), "before", "{name}");
    }
}

#[test]
fn a_file_edited_while_it_is_copied_stays() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let log = other.path().join("log");
    write(&log, "one\n");
    let step = {
        let log = log.clone();
        // Opened, but not read yet: the copy has both lines and the source is still newer than expected.
        at(Step::Bytes, &log.clone(), move |_| {
            use std::io::Write;
            fs::OpenOptions::new().append(true).open(&log).unwrap().write_all(b"two\n").unwrap();
        })
    };
    let p = run_with(move_to(std::slice::from_ref(&log), tree.path().join("beta")), step);
    assert_eq!(p.errors, [format!("{}: copied, but the original was kept: it changed during the move", log.display())]);
    assert_eq!(read(&log), "one\ntwo\n");
    assert_eq!(read(tree.path().join("beta/log")), "one\ntwo\n");
}

/// Nothing is made for it, not even for a moment.
#[test]
fn an_unreadable_folder_leaves_the_destination_untouched() {
    if is_root() {
        return;
    }
    let tree = tree();
    let (alpha, beta) = (tree.path().join("alpha"), tree.path().join("beta"));
    let before = times(&beta);
    chmod(&alpha, 0);
    let p = run(copy(std::slice::from_ref(&alpha), beta.clone()));
    chmod(&alpha, 0o755);
    assert_eq!(p.errors, [format!("{}: Permission denied", alpha.display())]);
    assert_eq!(times(&beta)[1], before[1]);
}

#[test]
fn a_source_that_vanishes_fails_the_whole_copy() {
    let tree = tree();
    let base = tree.path();
    let gone = base.join("alpha/one.md");
    let step = {
        let gone = gone.clone();
        at(Step::Copy, &gone.clone(), move |_| fs::remove_file(&gone).unwrap())
    };
    let p = run_with(copy(&[base.join("alpha"), base.join("notes.md")], base.join("beta")), step);
    assert_eq!(p.errors, [format!("{}: No such file or directory", gone.display())]);
    // The other source isn't affected.
    assert_eq!(names(base.join("beta")), ["notes.md"]);
}

#[test]
fn a_name_taken_at_the_last_moment_is_not_replaced() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    write(other.path().join("far"), "far");
    let base = tree.path().to_owned();
    let beta = base.join("beta");
    let take = |name: &str| {
        let path = beta.join(name);
        at(Step::Rename, &path.clone(), move |_| write(&path, "theirs"))
    };
    let trash_job = || Job::Restore { moves: vec![(base.join("file10.txt"), beta.join("exact"))] };
    let jobs = [
        ("notes.md", copy(&[base.join("notes.md")], beta.clone()), "notes (2).md", "# Notes\n"),
        ("file2.txt", move_to(&[base.join("file2.txt")], beta.clone()), "file2 (2).txt", "two\n"),
        ("far", move_to(&[other.path().join("far")], beta.clone()), "far (2)", "far"),
    ];
    for (name, job, second, content) in jobs {
        let p = run_with(job, take(name));
        assert_eq!(p.errors, [""; 0]);
        assert_eq!(p.created, [beta.join(second)]);
        assert_eq!((read(beta.join(name)), read(beta.join(second))), ("theirs".into(), content.into()));
    }
    let p = run_with(Job::Link { sources: vec![base.join("alpha")], into: beta.clone() }, take("alpha"));
    assert_eq!(p.created, [beta.join("alpha (2)")]);
    assert_eq!(read(beta.join("alpha")), "theirs");

    // A restored item gets its own name or none.
    let p = run_with(trash_job(), take("exact"));
    let (from, to) = (base.join("file10.txt"), beta.join("exact"));
    assert_eq!(p.errors, [format!("{}: {} already exists", from.display(), to.display())]);
    assert_eq!((read(from), read(to)), ("ten\n".into(), "theirs".into()));

    let expected = ["alpha", "alpha (2)", "exact", "far", "far (2)", "file2 (2).txt", "file2.txt", "notes (2).md", "notes.md"];
    assert_eq!(names(beta), expected);
}

#[test]
fn a_cancelled_copy_leaves_nothing_half_made() {
    let tree = tree();
    let base = tree.path();
    let big = base.join("alpha/big");
    fs::write(&big, vec![7; 20 << 20]).unwrap();
    let pieces = std::sync::atomic::AtomicUsize::new(0);
    let step = move |step: Step, path: &Path, cancel: &Cancel| {
        if step == Step::Bytes && path == big && pieces.fetch_add(1, Ordering::Relaxed) == 1 {
            cancel.cancel();
        }
    };
    let sources = [base.join("notes.md"), base.join("alpha"), base.join("file2.txt")];
    let p = run_with(copy(&sources, base.join("beta")), step);
    assert_eq!((p.state, p.errors), (TaskState::Cancelled, vec![]));
    assert!(p.done_bytes >= 8 << 20 && p.done_bytes < p.total_bytes);
    // What was finished before stays, and can be undone.
    assert_eq!(p.created, [base.join("beta/notes.md")]);
    assert_eq!(names(base.join("beta")), ["notes.md"]);
}

#[test]
fn a_cancelled_single_file_leaves_nothing_and_no_complaint() {
    let tree = tree();
    let (notes, beta) = (tree.path().join("notes.md"), tree.path().join("beta"));
    let p = run_with(copy(std::slice::from_ref(&notes), beta.clone()), at(Step::Bytes, &notes, Cancel::cancel));
    assert_eq!((p.state, p.created, p.errors), (TaskState::Cancelled, vec![], vec![]));
    assert_eq!(names(&beta), [""; 0]);
}

/// The hidden one is there to be found, and nothing has the name it was going to get.
#[test]
fn a_copy_that_cannot_be_cleaned_up_is_named_as_it_is() {
    if is_root() {
        return;
    }
    let tree = tree();
    let (notes, beta) = (tree.path().join("notes.md"), tree.path().join("beta"));
    let step = {
        let beta = beta.clone();
        at(Step::Bytes, &notes, move |cancel| {
            chmod(&beta, 0o500);
            cancel.cancel();
        })
    };
    let p = run_with(copy(std::slice::from_ref(&notes), beta.clone()), step);
    chmod(&beta, 0o700);
    let left = only_name(&beta);
    assert!(base_name(&left).starts_with(".notes.md.scout-partial-"));
    assert_eq!(p.errors.last(), Some(&format!("{}: partial copy left behind", left.display())));
}

/// The only name in a folder.
fn only_name(folder: &Path) -> PathBuf {
    let [name] = &names(folder)[..] else { panic!("{:?}", names(folder)) };
    folder.join(name)
}

#[test]
fn cleaning_up_spares_what_took_the_hidden_name() {
    let tree = tree();
    let base = tree.path().to_owned();
    let beta = base.join("beta");
    // The file being written is replaced, and then the copy is cancelled.
    let step = {
        let beta = beta.clone();
        at(Step::Bytes, &base.join("notes.md"), move |cancel| {
            let hidden = only_name(&beta);
            fs::remove_file(&hidden).unwrap();
            write(&hidden, "theirs");
            cancel.cancel();
        })
    };
    let p = run_with(copy(&[base.join("notes.md")], beta.clone()), step);
    assert_eq!((p.state, p.errors), (TaskState::Cancelled, vec![]));
    assert_eq!(read(only_name(&beta)), "theirs");
    fs::remove_file(only_name(&beta)).unwrap();

    // The whole hidden folder is replaced just before the cleanup.
    let step = {
        let (base, beta) = (base.clone(), beta.clone());
        move |step: Step, path: &Path, cancel: &Cancel| match step {
            Step::Copy if path.ends_with("alpha/one.md") => cancel.cancel(),
            Step::Remove if path.parent() == Some(&beta) => {
                fs::rename(path, base.join("aside")).unwrap();
                write(path.join("keep"), "theirs");
            }
            _ => {}
        }
    };
    let p = run_with(copy(&[base.join("alpha")], beta.clone()), step);
    assert_eq!((p.state, p.errors), (TaskState::Cancelled, vec![]));
    assert_eq!(read(only_name(&beta).join("keep")), "theirs");
}

#[test]
fn cleaning_up_leaves_the_mode_of_a_swapped_folder() {
    if is_root() {
        return;
    }
    for mode in [0o500, 0o000] {
        let tree = tree();
        let base = tree.path().to_owned();
        write(base.join("src/a/file"), "x");
        write(base.join("src/z"), "secret");
        chmod(base.join("src/z"), 0);
        fs::create_dir(base.join("private")).unwrap();
        let step = {
            let base = base.clone();
            let done = AtomicBool::new(false);
            move |step: Step, path: &Path, _: &Cancel| {
                if step == Step::Open
                    && path.starts_with(base.join("beta"))
                    && path.ends_with("a")
                    && !done.swap(true, Ordering::Relaxed)
                {
                    fs::rename(path, base.join("aside")).unwrap();
                    fs::rename(base.join("private"), path).unwrap();
                    chmod(path, mode);
                }
            }
        };
        let p = run_with(copy(&[base.join("src")], base.join("beta")), step);
        assert!(p.errors.iter().any(|error| error.ends_with("/a: changed while deleting")), "{:?}", p.errors);
        let private = only_name(&base.join("beta")).join("a");
        assert_eq!(private.metadata().unwrap().mode() & 0o777, mode);
        chmod(private, 0o700);
    }
}

#[test]
fn a_symlink_swapped_while_it_is_moved_goes_as_one() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let link = other.path().join("link");
    symlink("old", &link).unwrap();
    let step = {
        let link = link.clone();
        at(Step::Open, &link.clone(), move |_| {
            fs::remove_file(&link).unwrap();
            symlink("new", &link).unwrap();
        })
    };
    // What was copied is the new link, so that is what may be removed.
    let p = run_with(move_to(std::slice::from_ref(&link), tree.path().join("beta")), step);
    assert_eq!((p.state, p.errors), (TaskState::Done, vec![]));
    assert_eq!(fs::read_link(tree.path().join("beta/link")).unwrap(), Path::new("new"));
    assert!(!exists(&link));
}

#[test]
fn a_cancelled_move_is_all_or_nothing() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let beta = tree.path().join("beta");
    let pkg = other.path().join("pkg");
    let fill = || (0..5).for_each(|i| write(pkg.join(format!("{i}")), "x"));
    fill();
    let second = pkg.clone();
    let during_copy = at_any(Step::Copy, move |path| path.parent() == Some(&second), Cancel::cancel);
    let p = run_with(move_to(std::slice::from_ref(&pkg), beta.clone()), during_copy);
    assert_eq!((p.state, p.moved.len(), p.errors), (TaskState::Cancelled, 0, vec![]));
    assert_eq!(names(&pkg).len(), 5);
    assert_eq!(names(&beta), [""; 0]);

    // Once the copy is in place, stopping halfway would leave some files in both folders.
    let second = pkg.clone();
    let during_removal = at_any(Step::Remove, move |path| path.parent() == Some(&second), Cancel::cancel);
    let p = run_with(move_to(std::slice::from_ref(&pkg), beta.clone()), during_removal);
    assert_eq!((p.state, p.moved.len(), p.errors), (TaskState::Cancelled, 1, vec![]));
    assert_eq!(names(other.path()), [""; 0]);
    assert_eq!(names(beta.join("pkg")).len(), 5);
}

#[test]
fn a_cancelled_delete_stops_there() {
    let tree = tree();
    let base = tree.path();
    let count = std::sync::atomic::AtomicUsize::new(0);
    let step = move |step: Step, _: &Path, cancel: &Cancel| {
        if step == Step::Remove && count.fetch_add(1, Ordering::Relaxed) == 1 {
            cancel.cancel();
        }
    };
    (0..5).for_each(|i| write(base.join(format!("many/{i}")), "x"));
    let p = run_with(Job::Delete { sources: vec![base.join("many"), base.join("notes.md")] }, step);
    assert_eq!((p.state, p.errors), (TaskState::Cancelled, vec![]));
    assert_eq!(names(base.join("many")).len(), 4);
    assert!(exists(base.join("notes.md")));
}

#[test]
fn delete_is_not_redirected_by_a_swapped_folder() {
    let tree = tree();
    let base = tree.path().to_owned();
    write(base.join("victim/keep.txt"), "keep\n");
    for (name, by_symlink) in [("link", true), ("folder", false)] {
        let doomed = base.join("doomed").join(name);
        write(doomed.join("file"), "x");
        let step = {
            let (base, doomed) = (base.clone(), doomed.clone());
            // Between the look at the folder and opening it.
            at(Step::Open, &doomed.clone(), move |_| {
                fs::rename(&doomed, base.join("aside")).unwrap();
                if by_symlink {
                    symlink(base.join("victim"), &doomed).unwrap();
                } else {
                    write(doomed.join("theirs"), "theirs");
                }
            })
        };
        let p = run_with(Job::Delete { sources: vec![doomed.clone()] }, step);
        assert_eq!(p.state, TaskState::Failed, "{name}");
        assert_eq!(read(base.join("victim/keep.txt")), "keep\n");
        assert!(exists(&doomed));
        fs::remove_dir_all(base.join("aside")).unwrap();
    }
    assert_eq!(read(base.join("doomed/folder/theirs")), "theirs");
}

/// Makes "d/d/d/…" with a file at the bottom, through open folders since the path is too long for the kernel.
fn deep(base: &Path, depth: usize) -> PathBuf {
    let top = base.join("deep");
    fs::create_dir(&top).unwrap();
    let mut folder = sys::open_path(&top).unwrap();
    let mut path = top.clone();
    for _ in 1..depth {
        rustix::fs::mkdirat(&folder, "dddddddd", Mode::RWXU).unwrap();
        folder = sys::open_folder(&folder, "dddddddd").unwrap();
        path.push("dddddddd");
    }
    let file = rustix::fs::openat(&folder, "bottom", OFlags::WRONLY | OFlags::CREATE, Mode::RUSR | Mode::WUSR).unwrap();
    sys::write_all(&file, b"deep down").unwrap();
    top
}

/// The depth of such a tree and what the file at the bottom says.
fn bottom(top: &Path) -> (usize, String) {
    let mut folder = sys::open_path(top).unwrap();
    let mut depth = 1;
    while let Ok(below) = sys::open_folder(&folder, "dddddddd") {
        folder = below;
        depth += 1;
    }
    let file = rustix::fs::openat(&folder, "bottom", OFlags::RDONLY, Mode::empty()).unwrap();
    let text = std::io::read_to_string(fs::File::from(file)).unwrap();
    (depth, text)
}

#[test]
fn very_deep_trees() {
    let tree = tree();
    let beta = tree.path().join("beta");
    // Deeper than the longest path, the usual limit of open files, and what fits on a thread's stack.
    const DEPTH: usize = 5000;
    let top = deep(tree.path(), DEPTH);
    let p = run(copy(std::slice::from_ref(&top), beta.clone()));
    assert_eq!((p.state, p.errors), (TaskState::Done, vec![]));
    assert_eq!(bottom(&beta.join("deep")), (DEPTH, "deep down".into()));
    let p = run(Job::Delete { sources: vec![top.clone()] });
    assert_eq!((p.state, p.errors), (TaskState::Done, vec![]));
    assert!(!exists(&top));

    let mut at = beta.join("deep");
    if let Some(other) = other_device(&tree) {
        let p = run(move_to(std::slice::from_ref(&at), other.path().to_owned()));
        assert_eq!((p.state, p.errors), (TaskState::Done, vec![]));
        assert_eq!(names(&beta), [""; 0]);
        let far = other.path().join("deep");
        assert_eq!(bottom(&far), (DEPTH, "deep down".into()));
        at = tree.path().join("back");
        let cancelled = run_with(copy(std::slice::from_ref(&far), beta.clone()), |step, _, cancel| {
            if step == Step::Bytes {
                cancel.cancel();
            }
        });
        assert_eq!(cancelled.state, TaskState::Cancelled);
        assert_eq!(names(&beta), [""; 0]);
        assert_eq!(run(Job::Restore { moves: vec![(far, at.clone())] }).state, TaskState::Done);
    }
    // The temporary folder's own cleanup can't go this deep.
    assert_eq!(run(Job::Delete { sources: vec![at] }).state, TaskState::Done);
}

#[test]
fn a_delete_stops_when_the_tree_moves_away_under_it() {
    let tree = tree();
    let base = tree.path().to_owned();
    let top = deep(&base, 100);
    // Level 10 is no longer open once the walk is at the bottom, and has to be found again through "..".
    let below = |levels: usize| (1..levels).fold(top.clone(), |path, _| path.join("dddddddd"));
    // By then, ".." leads to a folder with the same names that level 9 still has to lose.
    let elsewhere = base.join("elsewhere");
    let same: Vec<String> = (0..30).map(|i| format!("{i}")).collect();
    for name in &same {
        write(elsewhere.join(name), "keep");
        write(below(9).join(name), "x");
    }
    let step = {
        let (from, to) = (below(10), elsewhere.join("dddddddd"));
        at(Step::Remove, &below(100).join("bottom"), move |_| fs::rename(&from, &to).unwrap())
    };
    let p = run_with(Job::Delete { sources: vec![top.clone()] }, step);
    assert_eq!(p.state, TaskState::Failed);
    assert_eq!(names(&elsewhere).len(), same.len() + 1);
    assert!(same.iter().all(|name| read(elsewhere.join(name)) == "keep"));
    assert!(exists(below(9)));
}

#[test]
fn a_copy_is_not_redirected_by_a_swapped_folder() {
    let tree = tree();
    let base = tree.path().to_owned();
    write(base.join("private/secret"), "secret");
    let inner = base.join("alpha/inner");
    let step = {
        let (base, inner) = (base.clone(), inner.clone());
        at(Step::Open, &inner.clone(), move |_| {
            fs::rename(&inner, base.join("aside")).unwrap();
            symlink(base.join("private"), &inner).unwrap();
        })
    };
    let p = run_with(copy(&[base.join("alpha")], base.join("beta")), step);
    assert_eq!(p.errors, [format!("{}: Not a directory", inner.display())]);
    assert_eq!(names(base.join("beta")), [""; 0]);
}

#[test]
fn a_copy_never_descends_into_itself() {
    let tree = tree();
    let base = tree.path().to_owned();
    write(base.join("src/a/file"), "x");
    fs::create_dir(base.join("src/b")).unwrap();
    // Whichever folder comes second gets the destination moved into it while the first one is copied.
    let step = {
        let base = base.clone();
        let first = Mutex::new(None);
        move |step: Step, path: &Path, _: &Cancel| {
            if step != Step::Copy || path.parent() != Some(&base.join("src")) || !path.is_dir() {
                return;
            }
            let mut first = first.lock().unwrap();
            if first.is_none() {
                *first = Some(path.to_owned());
                let second = if path.ends_with("a") { "src/b" } else { "src/a" };
                fs::rename(base.join("beta"), base.join(second).join("beta")).unwrap();
            }
        }
    };
    let p = run_with(copy(&[base.join("src")], base.join("beta")), step);
    assert_eq!(p.state, TaskState::Failed);
    assert!(p.errors.len() == 1 && p.created.is_empty());
    // It stops at the copy itself, not some levels further down.
    let stopped_at = Path::new(p.errors[0].strip_suffix(": cannot put a folder inside itself").unwrap());
    assert!(stopped_at.ends_with("beta/src"), "{}", stopped_at.display());
    assert_eq!(stopped_at.components().filter(|part| part.as_os_str() == "src").count(), 2);
    let beta = ["a", "b"].map(|name| base.join("src").join(name).join("beta")).into_iter().find(|beta| exists(beta)).unwrap();
    assert_eq!(names(beta), [""; 0]);
}

/// "caf\xe9 N", which is Latin-1 and not UTF-8.
fn latin1(n: u8) -> OsString {
    OsString::from_vec(vec![b'c', b'a', b'f', 0xe9, b' ', n])
}

#[test]
fn names_that_are_not_utf8() {
    let tree = tree();
    let base = tree.path();
    let folder = base.join(latin1(b'd'));
    create(&folder.join(latin1(b'f')), false).unwrap();
    fs::write(folder.join(latin1(b'f')), "x").unwrap();
    let there = |path: &Path| assert_eq!(read(path.join(latin1(b'f'))), "x");

    let copied = run(copy(&[folder.clone(), folder.clone()], base.join("beta")));
    assert_eq!(copied.errors, [""; 0]);
    let mut second = latin1(b'd');
    second.push(" (2)");
    assert_eq!(copied.created, [base.join("beta").join(latin1(b'd')), base.join("beta").join(second)]);
    copied.created.iter().for_each(|path| there(path));

    let trash = base.join("Trash");
    let trashed = run(Job::Trash { sources: vec![folder.clone()], trash });
    assert_eq!(trash_original_path(&trashed.moved[0].1), Some(folder.clone()));
    let restored = run(Job::restore_trashed(&[trashed.moved[0].1.clone()]).unwrap());
    assert_eq!(restored.created, [folder.as_path()]);
    there(&folder);

    let renamed = base.join(latin1(b'r'));
    assert_eq!(rename_all(&[(folder.clone(), renamed.clone())]).1, [""; 0]);
    there(&renamed);
    let linked = run(Job::Link { sources: vec![renamed.clone()], into: base.join("beta") });
    assert_eq!(fs::read_link(&linked.created[0]).unwrap(), renamed);
    if let Some(other) = other_device(&tree) {
        let moved = run(move_to(std::slice::from_ref(&renamed), other.path().to_owned()));
        assert_eq!((moved.state, moved.errors), (TaskState::Done, vec![]));
        there(&other.path().join(latin1(b'r')));
        assert!(!exists(&renamed));
    }
    assert_eq!(run(Job::Delete { sources: copied.created }).state, TaskState::Done);
    let failed = run(Job::Delete { sources: vec![folder.clone()] });
    assert!(failed.errors[0].contains("caf\u{fffd} d: No such file"), "{:?}", failed.errors);
}

/// Trashes `sources` on another file system than `home`. `top` stands in for the top of that mount.
fn trash_on(top: &Path, sources: &[PathBuf], home: &Path) -> Progress {
    let top = top.to_owned();
    let host = Host { mount_top: Box::new(move |_| Some(top.clone())), ..host(|_, _, _| {}) };
    run_on(host, Job::Trash { sources: sources.to_vec(), trash: home.to_owned() })
}

#[test]
fn other_file_systems_have_their_own_trash() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let (top, home) = (other.path(), tree.path().join("Trash"));
    let user = rustix::process::getuid().as_raw();
    let shared = top.join(".Trash");
    let (file, folder) = (top.join("sub/a b"), top.join("sub/folder"));
    let fill = || {
        write(&file, "file");
        write(folder.join("x"), "x");
    };
    // A valid home trash that would show any attempt to use it first.
    let used = |home: &Path| [home.to_owned(), home.join("files"), home.join("info")].map(|folder| times(&folder)[1]);
    run(Job::Trash { sources: vec![tree.path().join("notes.md")], trash: home.clone() });
    let unused = used(&home);
    let round = |trash: &Path| {
        fill();
        let p = trash_on(top, &[file.clone(), folder.clone()], &home);
        assert_eq!((p.state, p.errors), (TaskState::Done, vec![]));
        assert_eq!(p.moved, [(file.clone(), trash.join("files/a b")), (folder.clone(), trash.join("files/folder"))]);
        assert_eq!(names(top.join("sub")), [""; 0]);
        // The info gives the path below the mount, so it holds wherever that is mounted.
        assert!(read(trash.join("info/a b.trashinfo")).contains("\nPath=sub/a%20b\n"));
        assert_eq!(trash_original_path(&p.moved[0].1), Some(file.clone()));
        let back = p.moved.into_iter().map(|(from, to)| (to, from)).collect();
        assert_eq!(run(Job::Restore { moves: back }).state, TaskState::Done);
        assert_eq!((read(&file), read(folder.join("x"))), ("file".into(), "x".into()));
        assert!(!exists(trash.join("info/a b.trashinfo")) && !exists(trash.join("info/folder.trashinfo")));
    };
    let own = top.join(format!(".Trash-{user}"));
    round(&own);

    // Nothing opens what it trashes, which would wait for a writer here.
    fifo(&top.join("pipe"));
    let p = trash_on(top, &[top.join("pipe")], &home);
    assert_eq!(p.moved, [(top.join("pipe"), own.join("files/pipe"))]);

    // The administrator's shared trash comes first, but only if it is a real folder with the sticky bit.
    fs::create_dir(&shared).unwrap();
    chmod(&shared, 0o777);
    round(&own);
    assert_eq!(names(&shared), [""; 0]);
    chmod(&shared, 0o1777);
    round(&shared.join(user.to_string()));
    // Users need no right to list it, or to add to it once their own folder is there.
    chmod(&shared, 0o1333);
    round(&shared.join(user.to_string()));
    chmod(&shared, 0o1111);
    round(&shared.join(user.to_string()));
    chmod(&shared, 0o1777);
    fs::remove_dir_all(&shared).unwrap();

    // A symlink would do in every other way: same mount, sticky, and owned by the user.
    let trap = top.join("trap");
    fs::create_dir(&trap).unwrap();
    chmod(&trap, 0o1777);
    symlink(&trap, &shared).unwrap();
    round(&own);
    assert_eq!(names(&trap), [""; 0]);

    // Without a place to go, the file stays.
    let refused = || {
        let p = trash_on(top, std::slice::from_ref(&file), &home);
        let own = own.display();
        assert_eq!(p.errors, [format!("{}: can't trash it on this disk: {own}: Not a directory", file.display())]);
        assert_eq!(read(&file), "file");
        assert_eq!(names(&trap), [""; 0]);
    };
    for inside in ["files", "info"] {
        fs::remove_dir_all(own.join(inside)).unwrap();
        symlink(&trap, own.join(inside)).unwrap();
        refused();
        fs::remove_file(own.join(inside)).unwrap();
        fs::create_dir(own.join(inside)).unwrap();
    }
    fs::remove_dir_all(&own).unwrap();
    symlink(&trap, &own).unwrap();
    refused();
    assert_eq!(used(&home), unused);
}

/// The same device, so only the mount's own number tells it apart, and the home trash can't take anything from it.
#[test]
fn a_bind_mount_has_its_own_trash() {
    if let Some(root) = child_root() {
        let (mnt, file) = (root.join("mnt"), root.join("mnt/inner/deep.txt"));
        let dev = |path: &Path| path.metadata().unwrap().dev();
        assert_eq!(dev(&mnt), dev(&root));
        assert_eq!(trash::mount_top(&root.join("mnt/inner")), Some(mnt.clone()));
        // The real search for the top is safe here, since the top is in the test's own folder.
        let host = Host { mount_top: Box::new(trash::mount_top), ..host(|_, _, _| {}) };
        let p = run_on(host, Job::Trash { sources: vec![file.clone()], trash: root.join("Trash") });
        let own = mnt.join(format!(".Trash-{}", rustix::process::getuid().as_raw()));
        assert_eq!((p.errors, p.moved), (vec![], vec![(file.clone(), own.join("files/deep.txt"))]));
        assert!(!exists(root.join("Trash")));
        return assert_eq!(trash_original_path(&own.join("files/deep.txt")), Some(file));
    }
    let tree = tree();
    let base = tree.path();
    fs::create_dir(base.join("mnt")).unwrap();
    with_mounts("faults::a_bind_mount_has_its_own_trash", base, &[(Mount::Again(&base.join("alpha")), &base.join("mnt"))]);
}

#[test]
fn a_broken_home_trash_does_not_block_other_mounts() {
    if is_root() {
        return;
    }
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let locked = tree.path().join("locked");
    fs::create_dir_all(locked.join("Trash/files")).unwrap();
    for (home, name) in [("Trash", "a"), ("missing/Trash", "b")] {
        let file = other.path().join(name);
        write(&file, name);
        chmod(locked.join("Trash"), 0o500);
        chmod(&locked, 0o500);
        let p = trash_on(other.path(), std::slice::from_ref(&file), &locked.join(home));
        chmod(&locked, 0o700);
        chmod(locked.join("Trash"), 0o700);
        assert_eq!(p.errors, [""; 0], "{home}");
        assert_eq!(read(&p.moved[0].1), name);
        assert!(p.moved[0].1.starts_with(other.path()));
    }
}

#[test]
fn trashing_never_copies_to_another_mount() {
    if is_root() {
        return;
    }
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let file = other.path().join("sub/file");
    write(&file, "file");
    let home = tree.path().join("Trash");
    let refused = |p: Progress, why: &str| {
        assert_eq!(p.errors, [format!("{}: can't trash it on this disk: {why}", file.display())]);
        assert_eq!((read(&file), exists(&home), names(other.path())), ("file".into(), false, vec!["sub".into()]));
    };
    // Nobody can make a trash at the top of this mount.
    chmod(other.path(), 0o500);
    let p = trash_on(other.path(), std::slice::from_ref(&file), &home);
    chmod(other.path(), 0o700);
    let own = other.path().join(format!(".Trash-{}", rustix::process::getuid().as_raw()));
    refused(p, &format!("{}: Permission denied", own.display()));
    // Or find it.
    refused(run(Job::Trash { sources: vec![file.clone()], trash: home.clone() }), "its mount wasn't found");
    // A top that the file isn't below can't be the right one.
    let elsewhere = tree.path().join("alpha");
    let p = trash_on(&elsewhere, std::slice::from_ref(&file), &home);
    refused(p, &format!("it isn't below {}", elsewhere.display()));
}

#[test]
fn a_full_disk_fails_cleanly() {
    if let Some(root) = child_root() {
        return on_a_small_disk(&root);
    }
    let tree = tree();
    write(tree.path().join("src/small"), "small");
    fs::write(tree.path().join("src/zbig"), vec![1; 3 << 20]).unwrap();
    let disk = tree.path().join("small-disk");
    fs::create_dir(&disk).unwrap();
    with_mounts("faults::a_full_disk_fails_cleanly", tree.path(), &[(Mount::Small, &disk)]);
}

fn on_a_small_disk(root: &Path) {
    let disk = root.join("small-disk");
    assert_ne!(disk.metadata().unwrap().dev(), root.metadata().unwrap().dev());
    let source = root.join("src");
    for job in [
        copy(std::slice::from_ref(&source), disk.clone()),
        move_to(std::slice::from_ref(&source), disk.clone()),
        Job::Restore { moves: vec![(source.clone(), disk.join("new/src"))] },
    ] {
        let p = run(job);
        assert_eq!(p.state, TaskState::Failed);
        assert_eq!(p.errors, [format!("{}: No space left on device", source.join("zbig").display())]);
        assert_eq!(names(&disk), [""; 0]);
    }
    assert_eq!(read(source.join("small")), "small");
    assert_eq!(fs::read(source.join("zbig")).unwrap(), vec![1; 3 << 20]);
}

pub(super) enum Mount<'a> {
    /// This folder, a second time.
    Again(&'a Path),
    /// A file system of 1 MiB.
    Small,
    /// A file system without attributes and access lists.
    Bare,
    /// The same folder, which stays writable while everything outside such folders becomes read-only.
    OnlyWritable,
}

/// Runs one test again in a process of its own, with something mounted at each of these folders. False after saying
/// why that isn't possible here.
pub(super) fn with_mounts(test: &str, root: &Path, mounts: &[(Mount<'_>, &Path)]) -> bool {
    let mut child = Command::new(std::env::current_exe().unwrap());
    child.args(["--exact", &format!("fileops::tests::{test}"), "--nocapture"]).env(CHILD_ROOT, root);
    namespace::mount_in_child(&mut child, mounts);
    match child.output() {
        Err(error) => {
            skipped!("can't mount anything without privileges: {error}");
            false
        }
        Ok(output) => {
            let text = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && text.contains("ran in the child"),
                "{text}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            true
        }
    }
}

const CHILD_ROOT: &str = "SCOUT_TEST_CHILD";

/// The folder to work in, when this is the process that [`with_mounts`] started.
pub(super) fn child_root() -> Option<PathBuf> {
    let root = std::env::var_os(CHILD_ROOT)?;
    println!("ran in the child");
    Some(root.into())
}

mod namespace {
    use std::ffi::{CStr, CString};
    use std::os::unix::process::CommandExt;

    use rustix::mount::MountFlags;
    use rustix::thread::UnshareFlags;

    use super::*;

    #[allow(unsafe_code)]
    pub fn mount_in_child(child: &mut Command, mounts: &[(Mount<'_>, &Path)]) {
        let c_path = |path: &Path| CString::new(path.as_os_str().as_bytes()).unwrap();
        let writable: Vec<_> =
            mounts.iter().filter(|(what, _)| matches!(what, Mount::OnlyWritable)).map(|(_, at)| c_path(at)).collect();
        let mounts: Vec<_> = mounts
            .iter()
            .map(|(what, at)| match what {
                Mount::Again(from) => (c_path(from), None, c_path(at)),
                Mount::OnlyWritable => (c_path(at), None, c_path(at)),
                Mount::Small => (c"tmpfs".to_owned(), Some((c"tmpfs", c"size=1m")), c_path(at)),
                Mount::Bare => (c"ramfs".to_owned(), Some((c"ramfs", c"")), c_path(at)),
            })
            .collect();
        let ids = [
            ("/proc/self/setgroups", "deny".to_owned()),
            ("/proc/self/uid_map", format!("{0} {0} 1", rustix::process::getuid().as_raw())),
            ("/proc/self/gid_map", format!("{0} {0} 1", rustix::process::getgid().as_raw())),
        ];
        let setup = move || {
            // SAFETY: the child has one thread between fork and exec, and shares nothing that this takes away.
            unsafe { rustix::thread::unshare_unsafe(UnshareFlags::NEWUSER | UnshareFlags::NEWNS)? };
            for (file, text) in &ids {
                let file = rustix::fs::open(*file, OFlags::WRONLY | OFlags::CLOEXEC, Mode::empty())?;
                rustix::io::write(&file, text.as_bytes())?;
            }
            for (from, kind, at) in &mounts {
                match kind {
                    None => rustix::mount::mount_bind(from.as_c_str(), at.as_c_str())?,
                    Some((kind, data)) => {
                        rustix::mount::mount(from.as_c_str(), at.as_c_str(), *kind, MountFlags::empty(), *data)?
                    }
                }
            }
            if !writable.is_empty() {
                set_read_only(c"/", true)?;
                writable.iter().try_for_each(|folder| set_read_only(folder, false))?;
            }
            Ok(())
        };
        // SAFETY: the closure only makes system calls, on data that was prepared before the fork.
        unsafe { child.pre_exec(setup) };
    }

    /// For the mount at `top` and all below it.
    #[allow(unsafe_code)]
    fn set_read_only(top: &CStr, read_only: bool) -> std::io::Result<()> {
        // SAFETY: the structure is plain numbers.
        let mut change: libc::mount_attr = unsafe { std::mem::zeroed() };
        *(if read_only { &mut change.attr_set } else { &mut change.attr_clr }) = libc::MOUNT_ATTR_RDONLY;
        let flags = libc::AT_RECURSIVE;
        // SAFETY: both pointers are good for the call, and the size is that of the structure.
        let done = unsafe {
            libc::syscall(libc::SYS_mount_setattr, libc::AT_FDCWD, top.as_ptr(), flags, &raw const change, size_of_val(&change))
        };
        if done == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
    }
}
