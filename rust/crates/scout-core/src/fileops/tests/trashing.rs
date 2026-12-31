//! Trashing and restoring on one file system. Other mounts are in `faults`.

use super::*;

#[test]
fn restore_from_trash_folder() {
    let tree = tree();
    let base = tree.path();
    let trash = base.join("Trash");
    let trashed = run(Job::Trash { sources: vec![base.join("file2.txt")], trash: trash.clone() });
    let in_trash = trashed.moved[0].1.clone();
    assert_eq!(trash_original_path(&in_trash), Some(base.join("file2.txt")));
    let info = trash_info_path(&in_trash).unwrap();
    let text = read(&info);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[..2], ["[Trash Info]", &format!("Path={}", base.join("file2.txt").display())]);
    let date = lines[2].strip_prefix("DeletionDate=").unwrap();
    assert!(jiff::civil::DateTime::strptime("%Y-%m-%dT%H:%M:%S", date).is_ok(), "{date}");

    let job = Job::restore_trashed(std::slice::from_ref(&in_trash)).unwrap();
    assert_eq!(job, Job::Restore { moves: vec![(in_trash.clone(), base.join("file2.txt"))] });
    let restored = run(job.clone());
    assert_eq!(restored.state, TaskState::Done);
    assert_eq!(read(base.join("file2.txt")), "two\n");
    assert!(!exists(&in_trash) && !exists(&info));
    assert_eq!(trash_info_path(&in_trash), None);

    // Undoing the restore trashes it again.
    let mut stack = crate::undo::UndoStack::with_trash(trash.clone());
    stack.record_task(TaskId(0), &job, &restored);
    let Some(crate::undo::UndoAction::Run(undo, _)) = stack.undo().unwrap().action else { panic!("nothing to run") };
    assert_eq!(run(undo).state, TaskState::Done);
    assert!(!exists(base.join("file2.txt")));
    assert_eq!(names(trash.join("files")), ["file2.txt"]);

    assert_eq!(Job::restore_trashed(&[]), Err("nothing to restore".into()));
    assert_eq!(
        Job::restore_trashed(&[base.join("notes.md"), base.join("alpha")]),
        Err("not in the trash: notes.md, alpha".into())
    );
}

#[test]
fn trash_info_is_read_as_the_specification_says() {
    let tree = tree();
    let base = tree.path();
    let original = |trash: &str, info: &str| {
        write(base.join(trash).join("files/x"), "");
        write(base.join(trash).join("info/x.trashinfo"), info);
        trash_original_path(&base.join(trash).join("files/x"))
    };
    assert_eq!(original("Trash", "[Trash Info]\nPath=/a%20b/../c\n"), Some("/c".into()));
    assert_eq!(original("Trash", "Path=/no\n[Other]\nPath=/no\n[Trash Info]\r\n Path=/yes\r\n"), Some("/yes".into()));
    assert_eq!(original("Trash", "[Trash Info]\nPath=\n"), None);
    assert_eq!(original("Trash", "[Trash Info]\nPath=relative\n"), None);
    assert_eq!(original(".Trash-1000", "[Trash Info]\nPath=a/b\n"), Some(base.join("a/b")));
    assert_eq!(original(".Trash/1000", "[Trash Info]\nPath=a/b\n"), Some(base.join("a/b")));
    // Restoring these would lead out of the mount, or to another name than the one shown.
    assert_eq!(original(".Trash-1000", "[Trash Info]\nPath=a/../../b\n"), None);
    assert_eq!(original("Trash", "[Trash Info]\nPath=/a%00b\n"), None);
    assert_eq!(trash_original_path(&base.join("notes.md")), None);
}

const LONE: &str = "[Trash Info]\nPath=/elsewhere/lone.txt\nDeletionDate=2020-01-01T00:00:00\n";

#[test]
fn trashing_never_replaces_what_is_in_the_trash() {
    let tree = tree();
    let base = tree.path();
    let trash = base.join("data/Trash");
    // An entry without its info, as a program that crashed leaves it, and an info without its entry.
    write(trash.join("files/orphan.txt"), "old");
    write(trash.join("info/lone.txt.trashinfo"), LONE);
    let sources = ["orphan.txt", "lone.txt", "alpha/same.tar.gz", "beta/same.tar.gz", "beta/.hidden", "alpha/.hidden"];
    let sources = sources.map(|name| base.join(name));
    sources.iter().for_each(|source| write(source, &source.display().to_string()));

    let p = run(Job::Trash { sources: sources.to_vec(), trash: trash.clone() });
    assert_eq!(p.errors, [""; 0]);
    let places = ["orphan (2).txt", "lone (2).txt", "same.tar.gz", "same (2).tar.gz", ".hidden", ".hidden (2)"];
    let expected: Vec<_> = sources.iter().cloned().zip(places.map(|name| trash.join("files").join(name))).collect();
    assert_eq!(p.moved, expected);
    for (from, to) in &p.moved {
        assert_eq!((read(to), trash_original_path(to)), (from.display().to_string(), Some(from.clone())));
    }
    let theirs_are_there = || {
        assert_eq!(read(trash.join("files/orphan.txt")), "old");
        assert_eq!(read(trash.join("info/lone.txt.trashinfo")), LONE);
        assert_eq!(trash_info_path(&trash.join("files/orphan.txt")), None);
    };
    theirs_are_there();
    assert_eq!((names(trash.join("files")).len(), names(trash.join("info")).len()), (7, 7));

    let back = p.moved.iter().map(|(from, to)| (to.clone(), from.clone())).collect();
    assert_eq!(run(Job::Restore { moves: back }).errors, [""; 0]);
    sources.iter().for_each(|source| assert_eq!(read(source), source.display().to_string()));
    theirs_are_there();
    assert_eq!(
        (names(trash.join("files")), names(trash.join("info"))),
        (vec!["orphan.txt".into()], vec!["lone.txt.trashinfo".into()])
    );
}

#[test]
fn trashing_at_the_same_time_keeps_everything() {
    let tree = tree();
    let base = tree.path();
    let trash = base.join("Trash");
    // Another program's leftovers under names scout is going to try.
    write(trash.join("files/same.txt"), "theirs");
    write(trash.join("info/same (2).txt.trashinfo"), LONE);
    let source = |thread: usize, i: usize| base.join(format!("src/{thread}-{i}/same.txt"));
    (0..8).for_each(|thread| (0..25).for_each(|i| write(source(thread, i), &format!("{thread} {i}"))));
    let start = std::sync::Barrier::new(8);
    let mut places: Vec<PathBuf> = std::thread::scope(|scope| {
        let trash_own = |thread: usize| {
            let (start, trash) = (&start, &trash);
            move || {
                start.wait();
                let one = |i: usize| {
                    let job = Job::Trash { sources: vec![source(thread, i)], trash: trash.clone() };
                    let p = run_unqueued(host(|_, _, _| {}), job, |_| {});
                    assert_eq!(p.errors, [""; 0]);
                    let (from, to) = p.moved[0].clone();
                    assert_eq!((read(&to), trash_original_path(&to)), (format!("{thread} {i}"), Some(from)));
                    to
                };
                (0..25).map(one).collect::<Vec<_>>()
            }
        };
        let threads: Vec<_> = (0..8).map(|thread| scope.spawn(trash_own(thread))).collect();
        threads.into_iter().flat_map(|thread| thread.join().unwrap()).collect()
    });
    places.sort();
    places.dedup();
    assert_eq!(places.len(), 200);
    assert_eq!(read(trash.join("files/same.txt")), "theirs");
    assert_eq!(read(trash.join("info/same (2).txt.trashinfo")), LONE);
    assert_eq!((names(trash.join("files")).len(), names(trash.join("info")).len()), (201, 201));
}

/// Another program puts an entry without info there after scout's info claimed the name.
#[test]
fn a_name_taken_while_trashing_stays_with_its_owner() {
    for replaces_the_info in [false, true] {
        let tree = tree();
        let base = tree.path();
        let trash = base.join("Trash");
        write(base.join("racer.txt"), "ours");
        let (taken, info) = (trash.join("files/racer.txt"), trash.join("info/racer.txt.trashinfo"));
        let claimed_first = Arc::new(AtomicBool::new(false));
        let step = {
            let (taken, info, claimed_first) = (taken.clone(), info.clone(), Arc::clone(&claimed_first));
            move |step: Step, path: &Path, _: &Cancel| {
                if step == Step::Rename && path == taken {
                    claimed_first.store(exists(&info), Ordering::Relaxed);
                    write(&taken, "theirs");
                    if replaces_the_info {
                        write(info.with_extension("new"), LONE);
                        fs::rename(info.with_extension("new"), &info).unwrap();
                    }
                }
            }
        };
        let p = run_with(Job::Trash { sources: vec![base.join("racer.txt")], trash: trash.clone() }, step);
        assert!(claimed_first.load(Ordering::Relaxed));
        let second = trash.join("files/racer (2).txt");
        assert_eq!((p.errors, p.moved), (vec![], vec![(base.join("racer.txt"), second.clone())]));
        assert_eq!((read(&taken), read(&second)), ("theirs".into(), "ours".into()));
        assert_eq!(trash_original_path(&second), Some(base.join("racer.txt")));
        // The claim on the first name went with the attempt, unless it is somebody else's by now.
        if replaces_the_info {
            assert_eq!(read(&info), LONE);
        } else {
            assert_eq!(names(trash.join("info")), ["racer (2).txt.trashinfo"]);
        }
    }
}

/// If scout is killed between its two steps, an info file it had made for a name that is taken would say that the file
/// already there came from elsewhere.
#[test]
fn a_taken_name_never_gets_an_info_file() {
    let tree = tree();
    let trash = tree.path().join("Trash");
    write(trash.join("files/notes.md"), "old");
    let tried = Arc::new(Mutex::new(Vec::new()));
    let step = {
        let tried = Arc::clone(&tried);
        move |step: Step, path: &Path, _: &Cancel| {
            if step == Step::Rename {
                tried.lock().unwrap().push(base_name(path));
            }
        }
    };
    let p = run_with(Job::Trash { sources: vec![tree.path().join("notes.md")], trash: trash.clone() }, step);
    assert_eq!((p.errors, tried.lock().unwrap().clone()), (vec![], vec!["notes (2).md".to_owned()]));
}

/// Cleaned up, these would name the folder itself. Relative ones are given to a process that is in a folder of the test.
#[test]
fn names_that_mean_a_folder_are_not_trashed() {
    const ODD: &str = "SCOUT_TEST_ODD_NAMES";
    if let Some(base) = std::env::var_os(ODD).map(PathBuf::from) {
        let inside = |name: &str| base.join("alpha").join(name);
        for odd in
            [PathBuf::new(), ".".into(), "./".into(), "..".into(), "/".into(), inside("."), inside("./"), inside("inner/..")]
        {
            let shown: PathBuf = odd.components().collect();
            let p = run(Job::Trash { sources: vec![odd], trash: base.join("Trash") });
            assert_eq!((p.errors, p.moved), (vec![format!("{}: Invalid argument", shown.display())], vec![]));
        }
        return println!("refused them all");
    }
    let tree = tree();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child.args(["--exact", "fileops::tests::trashing::names_that_mean_a_folder_are_not_trashed", "--nocapture"]);
    let output = child.env(ODD, tree.path()).current_dir(tree.path().join("beta")).output().unwrap();
    let said = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
    assert!(said.contains("refused them all"), "{said}");
    assert!(exists(tree.path().join("beta")) && exists(tree.path().join("alpha/inner/deep.txt")));

    // A slash at the end only says that it is a folder.
    let p = run(Job::Trash { sources: vec![tree.path().join("alpha/")], trash: tree.path().join("Trash") });
    assert_eq!(p.errors, [""; 0]);
    assert_eq!(names(tree.path().join("Trash/files")), ["alpha"]);
    let recorded = format!("\nPath={}\n", tree.path().join("alpha").display());
    assert!(read(tree.path().join("Trash/info/alpha.trashinfo")).contains(&recorded));
}

#[test]
fn failed_trashing_leaves_no_trace() {
    let tree = tree();
    let base = tree.path();
    let trash = base.join("alpha/Trash");
    let failed = run(Job::Trash { sources: vec![base.join("missing"), base.join("alpha")], trash: trash.clone() });
    let error = |name, why| format!("{}: {why}", base.join(name).display());
    let inside_itself = "could not move to trash: Invalid argument";
    assert_eq!(failed.errors, [error("missing", "No such file or directory"), error("alpha", inside_itself)]);
    assert_eq!(names(trash.join("files")), [""; 0]);
    assert_eq!(names(trash.join("info")), [""; 0]);
    assert!(exists(base.join("alpha/one.md")));
}

#[test]
fn restoring_never_replaces_and_makes_missing_folders() {
    let tree = tree();
    let base = tree.path();
    let trash = base.join("Trash");
    let sources = vec![base.join("alpha/inner/deep.txt"), base.join("notes.md")];
    let moved = run(Job::Trash { sources, trash: trash.clone() }).moved;
    let back: Vec<_> = moved.iter().map(|(from, to)| (to.clone(), from.clone())).collect();
    fs::remove_dir_all(base.join("alpha")).unwrap();
    write(base.join("notes.md"), "newer\n");
    let restored = run(Job::Restore { moves: back.clone() });
    assert_eq!(restored.created, [base.join("alpha/inner/deep.txt")]);
    let taken = base.join("notes.md");
    assert_eq!(restored.errors, [format!("{}: {} already exists", back[1].0.display(), taken.display())]);
    assert_eq!(read(taken), "newer\n");
    assert_eq!(names(trash.join("info")), ["notes.md.trashinfo"]);

    // Folders made for something that then can't be restored go away again.
    let gone = run(Job::Restore { moves: vec![(base.join("missing"), base.join("new/folder/x"))] });
    assert_eq!(gone.errors, [format!("{}: No such file or directory", base.join("missing").display())]);
    assert!(!exists(base.join("new")));
    let nowhere = run(Job::Restore { moves: vec![(base.join("file2.txt"), PathBuf::new())] });
    assert_eq!(nowhere.errors, [format!("{}: no destination", base.join("file2.txt").display())]);
}

#[test]
fn the_top_of_a_mount() {
    assert_eq!(trash::mount_top(Path::new("/")), Some("/".into()));
    if Path::new("/proc/self/mountinfo").exists() {
        assert_eq!(trash::mount_top(Path::new("/proc/self")), Some("/proc".into()));
    }
    let tree = tree();
    assert_eq!(trash::mount_top(&tree.path().join("missing")), None);
    if let Some(other) = other_device(&tree)
        && Path::new("/dev").metadata().unwrap().dev() != other.path().metadata().unwrap().dev()
    {
        assert_eq!(trash::mount_top(other.path()), Some("/dev/shm".into()));
    }
}

#[test]
fn a_new_profile_gets_a_home_trash() {
    let tree = tree();
    let base = tree.path();
    let trash = base.join("new/share/Trash");
    let source = base.join("a b%ü.txt");
    write(&source, "odd");
    let p = run(Job::Trash { sources: vec![source.clone()], trash: trash.clone() });
    assert_eq!(p.moved, [(source.clone(), trash.join("files/a b%ü.txt"))]);
    let mode = |path: &Path| path.metadata().unwrap().mode() & 0o777;
    for folder in ["new", "new/share", "new/share/Trash", "new/share/Trash/files", "new/share/Trash/info"] {
        assert_eq!(mode(&base.join(folder)), 0o700, "{folder}");
    }
    // Names and places of trashed files are nobody else's business.
    let info = trash.join("info/a b%ü.txt.trashinfo");
    assert_eq!(mode(&info), 0o600);
    assert!(read(info).contains("/a%20b%25%C3%BC.txt\nDeletionDate="));
    assert_eq!(trash_original_path(&p.moved[0].1), Some(source));
}

#[test]
fn recorded_paths_never_climb() {
    let tree = tree();
    let base = tree.path();
    symlink(base.join("alpha/inner"), base.join("alias")).unwrap();
    // "alias/.." is alpha, not the folder that alias is in.
    let source = base.join("alias/../one.md");
    let p = run(Job::Trash { sources: vec![source.clone()], trash: base.join("Trash") });
    let real = base.canonicalize().unwrap().join("alpha/one.md");
    assert_eq!(p.moved[0].0, source);
    assert!(read(base.join("Trash/info/one.md.trashinfo")).contains(&format!("\nPath={}\n", real.display())));
    assert_eq!(trash_original_path(&p.moved[0].1), Some(real));
}
