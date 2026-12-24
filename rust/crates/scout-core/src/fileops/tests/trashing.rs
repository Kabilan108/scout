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
    let Some(crate::undo::UndoAction::Run(undo)) = stack.undo().unwrap().action else { panic!("nothing to run") };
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

#[test]
fn trashing_never_overwrites_what_is_in_the_trash() {
    let tree = tree();
    let base = tree.path();
    let trash = base.join("Trash");
    let mut trashed = Vec::new();
    for text in ["first", "second", "third"] {
        write(base.join("same"), text);
        trashed.push(run(Job::Trash { sources: vec![base.join("same")], trash: trash.clone() }).moved[0].1.clone());
    }
    assert_eq!(trashed.iter().map(read).collect::<Vec<_>>(), ["first", "second", "third"]);
    assert_eq!(names(trash.join("info")).len(), 3);

    // A file without its info, left by a program that crashed, stays too.
    write(trash.join("files/orphan"), "old");
    write(base.join("orphan"), "new");
    let moved = run(Job::Trash { sources: vec![base.join("orphan")], trash: trash.clone() }).moved;
    assert_eq!(read(trash.join("files/orphan")), "old");
    assert_eq!(read(&moved[0].1), "new");
    assert_eq!(trash_info_path(&trash.join("files/orphan")), None);
}

#[test]
fn failed_trashing_leaves_no_trace() {
    let tree = tree();
    let base = tree.path();
    let trash = base.join("alpha/Trash");
    let failed = run(Job::Trash { sources: vec![base.join("missing"), base.join("alpha")], trash: trash.clone() });
    let error = |name| format!("{}: could not move to trash", base.join(name).display());
    assert_eq!(failed.errors, [error("missing"), error("alpha")]);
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
}

#[test]
fn a_new_profile_gets_a_home_trash() {
    let tree = tree();
    let base = tree.path();
    let trash = base.join("new/share/Trash");
    let p = run(Job::Trash { sources: vec![base.join("notes.md")], trash: trash.clone() });
    assert_eq!(p.moved, [(base.join("notes.md"), trash.join("files/notes.md"))]);
    let mode = |path: &Path| path.metadata().unwrap().mode() & 0o777;
    for folder in ["new", "new/share", "new/share/Trash", "new/share/Trash/files", "new/share/Trash/info"] {
        assert_eq!(mode(&base.join(folder)), 0o700, "{folder}");
    }
    // Names and places of trashed files are nobody else's business.
    assert_eq!(mode(&trash.join("info/notes.md.trashinfo")), 0o600);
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
