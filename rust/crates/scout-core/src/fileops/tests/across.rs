//! Moves to another file system: what goes along, what stays, and when the source is removed.

use std::os::fd::BorrowedFd;
use std::sync::atomic::AtomicUsize;

use rustix::fs::{FileType, XattrFlags, getxattr, setxattr};

use super::faults::{Mount, child_root, with_mounts};
use super::other_jobs::during;
use super::*;

/// A host whose disk answers with `sync`, which gets the number of the call.
fn with_disk(sync: impl Fn(usize) -> rustix::io::Result<()> + Send + 'static) -> Host {
    let calls = AtomicUsize::new(0);
    Host { sync: Box::new(move |_| sync(calls.fetch_add(1, Ordering::Relaxed) + 1)), ..host(|_, _, _| {}) }
}

#[test]
fn the_source_goes_only_once_the_copy_is_on_the_disk() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let (pkg, beta) = (other.path().join("pkg"), tree.path().join("beta"));
    write(pkg.join("a/one"), "one");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let disk = {
        let (pkg, beta, seen) = (pkg.clone(), beta.clone(), Arc::clone(&seen));
        with_disk(move |_| {
            let [name] = &names(&beta)[..] else { panic!("one entry") };
            seen.lock().unwrap().push((
                name.starts_with(".pkg.scout-partial-"),
                read(beta.join(name).join("a/one")),
                exists(pkg.join("a/one")),
            ));
            Ok(())
        })
    };
    let messages = std::cell::RefCell::new(Vec::new());
    let p =
        run_unqueued(disk, move_to(std::slice::from_ref(&pkg), beta.clone()), |p| messages.borrow_mut().push(p.current.clone()));
    assert_eq!((p.state, p.errors), (TaskState::Done, vec![]));
    // First the contents while they are hidden, then the new name.
    assert_eq!(*seen.lock().unwrap(), [(true, "one".into(), true), (false, "one".into(), true)]);
    assert!(!exists(&pkg));
    assert_eq!(messages.borrow().iter().filter(|m| *m == "writing to the disk…").count(), 2);
}

#[test]
fn a_disk_that_fails_costs_nothing() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let (one, two) = (other.path().join("one"), other.path().join("two"));
    write(&one, "one");
    write(&two, "two");
    let beta = tree.path().join("beta");
    let sources = [one.clone(), two.clone()];
    let intact = || assert_eq!((read(&one), read(&two)), ("one".into(), "two".into()));
    let errors = |text: &str| sources.each_ref().map(|source| format!("{}: {text}: Input/output error", source.display()));

    // Before the copies are in place, they are worth nothing.
    let p = run_on(with_disk(|_| Err(Errno::IO)), move_to(&sources, beta.clone()));
    assert_eq!((p.state, p.created, p.moved), (TaskState::Failed, vec![], vec![]));
    assert_eq!(p.errors, errors("not moved, because the copy could not be written to the disk"));
    assert_eq!(names(&beta), [""; 0]);
    intact();

    // Afterwards they stay, and so do the originals.
    let second = |call| if call == 2 { Err(Errno::IO) } else { Ok(()) };
    let p = run_on(with_disk(second), move_to(&sources, beta.clone()));
    assert_eq!((p.state, p.moved), (TaskState::Failed, vec![]));
    assert_eq!(p.created, [beta.join("one"), beta.join("two")]);
    assert_eq!(p.errors, errors("copied, but the original was kept: the copy could not be written to the disk"));
    intact();

    // Folders that were made for several items go once the last of them is gone.
    let new = tree.path().join("new/folder");
    let moves = vec![(one.clone(), new.join("one")), (two.clone(), new.join("two"))];
    assert_eq!(run_on(with_disk(|_| Err(Errno::IO)), Job::Restore { moves }).state, TaskState::Failed);
    assert!(!exists(tree.path().join("new")));
    intact();

    // A trashed item stays in the trash, listed.
    let trash = other.path().join("Trash");
    let trashed = run(Job::Trash { sources: vec![one.clone()], trash: trash.clone() }).moved[0].1.clone();
    for failing in [1, 2] {
        let to = tree.path().join("new/one");
        let p = run_on(
            with_disk(move |call| if call == failing { Err(Errno::IO) } else { Ok(()) }),
            Job::Restore { moves: vec![(trashed.clone(), to.clone())] },
        );
        assert_eq!((p.state, exists(&to)), (TaskState::Failed, failing == 2));
        assert_eq!(exists(tree.path().join("new")), failing == 2);
        assert!(exists(&trashed) && trash_info_path(&trashed).is_some());
    }
}

#[test]
fn the_disk_is_asked_through_a_file_that_was_written() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    // Only a descriptor from before the writes tells that one of them has failed, and the link has none.
    let (link, file) = (other.path().join("a-link"), other.path().join("file"));
    symlink("anywhere", &link).unwrap();
    write(&file, "x");
    let asked = Arc::new(Mutex::new(Vec::new()));
    let disk = {
        let asked = Arc::clone(&asked);
        Host {
            sync: Box::new(move |file| {
                asked.lock().unwrap().push(Stat::of(file)?.kind);
                Ok(())
            }),
            ..host(|_, _, _| {})
        }
    };
    let beta = tree.path().join("beta");
    assert_eq!(run_on(disk, move_to(&[link.clone(), file], beta.clone())).state, TaskState::Done);
    assert_eq!(*asked.lock().unwrap(), [FileType::RegularFile; 2]);
    // A link alone is synced through the folder that it is in.
    symlink("anywhere", &link).unwrap();
    assert_eq!(run(move_to(&[link], beta.clone())).state, TaskState::Done);
    assert_eq!(names(beta), ["a-link", "a-link (2)", "file"]);
}

#[test]
fn cancelling_while_the_disk_is_busy_keeps_the_source() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let pkg = other.path().join("pkg");
    write(pkg.join("file"), "x");
    let step = |step: Step, _: &Path, cancel: &Cancel| {
        if step == Step::Sync {
            cancel.cancel();
        }
    };
    let p = run_with(move_to(std::slice::from_ref(&pkg), tree.path().join("beta")), step);
    assert_eq!((p.state, p.errors, p.created), (TaskState::Cancelled, vec![], vec![]));
    assert_eq!(read(pkg.join("file")), "x");
    assert_eq!(names(tree.path().join("beta")), [""; 0]);
}

#[test]
fn many_files_wait_for_the_disk_together() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let beta = tree.path().join("beta");
    let sources: Vec<PathBuf> = (0..200).map(|i| other.path().join(format!("{i:03}"))).collect();
    sources.iter().for_each(|source| write(source, "x"));
    let calls = Arc::new(AtomicUsize::new(0));
    let disk = {
        let calls = Arc::clone(&calls);
        with_disk(move |call| {
            calls.store(call, Ordering::Relaxed);
            Ok(())
        })
    };
    let p = run_on(disk, move_to(&sources, beta.clone()));
    let expected: Vec<_> = sources.iter().map(|source| (source.clone(), beta.join(source.file_name().unwrap()))).collect();
    assert_eq!((p.state, p.done_items), (TaskState::Done, 200));
    assert_eq!(p.moved, expected);
    assert_eq!((names(other.path()).len(), names(&beta).len()), (0, 200));
    // Twice for each group. On a busy computer, a group can be over before it is full.
    let calls = calls.load(Ordering::Relaxed);
    assert!((8..=200).contains(&calls), "{calls}");

    // Only what is done counts as done.
    (0..5).for_each(|i| write(&sources[i], "x"));
    let cancel = |step: Step, _: &Path, cancel: &Cancel| {
        if step == Step::Sync {
            cancel.cancel()
        }
    };
    let p = run_with(move_to(&sources[..5], beta.clone()), cancel);
    assert_eq!((p.state, p.done_items, p.created.len()), (TaskState::Cancelled, 0, 0));
    let p = run_on(with_disk(|_| Err(Errno::IO)), move_to(&sources[..5], beta.clone()));
    assert_eq!((p.done_items, p.errors.len()), (5, 5));

    // Sources that depend on each other are still taken one after the other.
    write(other.path().join("pkg/inner"), "x");
    let pkg = other.path().join("pkg");
    let p = run(move_to(&[pkg.clone(), pkg.join("inner"), pkg.clone()], beta.clone()));
    assert_eq!(p.moved, [(pkg.clone(), beta.join("pkg"))]);
    assert_eq!(p.errors.len(), 2);
    // One of them is reached through a symlink to the other.
    write(other.path().join("real/inner"), "x");
    symlink(other.path().join("real"), other.path().join("alias")).unwrap();
    let p = run(move_to(&["real", "alias/inner"].map(|name| other.path().join(name)), tree.path().join("alpha")));
    assert_eq!((p.moved.len(), p.errors.len()), (1, 1), "{:?}", p.errors);
    assert_eq!(names(tree.path().join("alpha")), ["inner", "one.md", "real"]);
    let (there, further) = (tree.path().join("there"), other.path().join("further"));
    let p = run(Job::Restore {
        moves: vec![(beta.join("pkg"), pkg.clone()), (pkg.clone(), there.clone()), (there, further.clone())],
    });
    assert_eq!((p.state, p.errors), (TaskState::Done, vec![]));
    assert_eq!(read(further.join("inner")), "x");
}

#[test]
fn restoring_folders_and_what_belongs_in_them() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let (near, far) = (|name: &str| tree.path().join(name), |name: &str| other.path().join(name));
    let restore = |moves: Vec<(PathBuf, PathBuf)>| run(Job::Restore { moves });
    // A folder, and then a file into it.
    write(far("dir/first"), "first");
    write(far("file"), "second");
    let p = restore(vec![(far("dir"), near("dir")), (far("file"), near("dir/file"))]);
    assert_eq!((p.state, p.errors), (TaskState::Done, vec![]));
    assert_eq!(names(near("dir")), ["file", "first"]);
    // A folder, and then something out of where it has gone.
    write(near("pkg/inner"), "inner");
    let p = restore(vec![(near("pkg"), far("mid")), (far("mid/inner"), near("out/inner"))]);
    assert_eq!((p.state, p.errors), (TaskState::Done, vec![]));
    assert_eq!((read(near("out/inner")), names(far("mid"))), ("inner".into(), vec![]));
    // Two into the same new folder, of which only the second needs no disk.
    write(far("a"), "a");
    write(near("b"), "b");
    let moves = vec![(far("a"), near("new/a")), (near("b"), near("new/b"))];
    let p = run_on(with_disk(|_| Err(Errno::IO)), Job::Restore { moves });
    assert_eq!((p.errors.len(), p.moved), (1, vec![(near("b"), near("new/b"))]));
    assert_eq!((names(near("new")), read(far("a"))), (vec!["b".into()], "a".into()));

    // The undo of a big move is one group again.
    let calls = Arc::new(AtomicUsize::new(0));
    let disk = {
        let calls = Arc::clone(&calls);
        with_disk(move |call| {
            calls.store(call, Ordering::Relaxed);
            Ok(())
        })
    };
    let moves = (0..60).map(|i| (far(&format!("many/{i}")), near(&format!("back/{i}")))).collect::<Vec<_>>();
    moves.iter().for_each(|(from, _)| write(from, "x"));
    let p = run_on(disk, Job::Restore { moves: moves.clone() });
    assert_eq!((p.state, p.moved), (TaskState::Done, moves));
    assert!(calls.load(Ordering::Relaxed) <= 60);
}

/// An access list of these entries: what each is for, its rights, and the user or group.
fn list_of(entries: &[(u16, u16, u32)]) -> Vec<u8> {
    let entry =
        |&(tag, rights, id): &(u16, u16, u32)| [&tag.to_le_bytes()[..], &rights.to_le_bytes(), &id.to_le_bytes()].concat();
    [2u32.to_le_bytes().to_vec(), entries.iter().flat_map(entry).collect()].concat()
}

const NO_ID: u32 = u32::MAX;

/// An access list: the owner, one user, the group, the most that any of these may do, and everybody else.
fn access_list(user: u32, [owner, one, group, mask, others]: [u16; 5]) -> Vec<u8> {
    list_of(&[(0x01, owner, NO_ID), (0x02, one, user), (0x04, group, NO_ID), (0x10, mask, NO_ID), (0x20, others, NO_ID)])
}

fn attribute(path: &Path, name: &str) -> Option<Vec<u8>> {
    let mut value = vec![0; 1024];
    let length = getxattr(path, name, &mut value[..]).ok()?;
    value.truncate(length);
    Some(value)
}

const ACCESS: &str = "system.posix_acl_access";
const DEFAULT: &str = "system.posix_acl_default";

#[test]
fn copies_keep_exact_modes_and_attributes() {
    let near = tree();
    let Some(far) = other_device(&near) else { return };
    for (from, to) in [(near.path(), far.path()), (far.path(), near.path())] {
        let pkg = from.join("pkg");
        let mut special = true;
        for (name, mode) in [("open", 0o666), ("group", 0o664), ("suid", 0o4755), ("sgid", 0o2755), ("private", 0o600)] {
            write(pkg.join(name), "x");
            special &= chmod_special(pkg.join(name), mode);
        }
        for name in ["tagged", "shared/file", "readonly"] {
            write(pkg.join(name), "x");
        }
        fs::create_dir(pkg.join("locked")).unwrap();
        let set = |name: &str, attribute: &str, value: &[u8]| setxattr(pkg.join(name), attribute, value, XattrFlags::empty());
        let (list, default) = (access_list(65534, [6, 4, 0, 4, 0]), access_list(65534, [7, 5, 5, 5, 0]));
        let supported = set("tagged", "user.scout.test", b"keep\0me")
            .and_then(|()| set("shared", "user.scout.test", b"folder"))
            .and_then(|()| set("tagged", ACCESS, &list))
            .and_then(|()| set("shared", DEFAULT, &default))
            // Downloads have one like this, and may be write-protected, by their mode or by a list.
            .and_then(|()| set("readonly", "user.xdg.origin.url", b"https://example.org"))
            .and_then(|()| set("locked", "user.scout.test", b"locked"))
            .and_then(|()| set("locked", ACCESS, &access_list(65534, [5, 5, 0, 5, 0])));
        special &= chmod_special(pkg.join("shared"), 0o2775);
        chmod(pkg.join("readonly"), 0o444);
        for job in [copy(std::slice::from_ref(&pkg), to.join("copied")), move_to(std::slice::from_ref(&pkg), to.join("moved"))] {
            let (Job::Copy { into, .. } | Job::Move { into, .. }) = &job else { unreachable!() };
            let into = into.clone();
            let moved = matches!(job, Job::Move { .. });
            fs::create_dir(&into).unwrap();
            assert_eq!(run(job).errors, [""; 0]);
            let mode = |name: &str| mode(into.join("pkg").join(name));
            // Nothing is lost to the umask, and no copy runs as its owner. A moved file stays what it was.
            let modes = ["open", "group", "suid", "sgid", "private", "shared"].map(mode);
            let [suid, sgid] = if moved && special { [0o4755, 0o2755] } else { [0o755; 2] };
            assert_eq!(modes, [0o666, 0o664, suid, sgid, 0o600, if special { 0o2775 } else { 0o775 }]);
            if let Err(error) = supported {
                skipped!("attributes and access lists on {}: {error}", from.display());
                continue;
            }
            let copied = |name: &str, key: &str| attribute(&into.join("pkg").join(name), key);
            assert_eq!(copied("tagged", "user.scout.test").unwrap(), b"keep\0me");
            assert_eq!(copied("shared", "user.scout.test").unwrap(), b"folder");
            assert_eq!(copied("tagged", ACCESS), Some(list.clone()));
            assert_eq!(copied("shared", DEFAULT), Some(default.clone()));
            assert_eq!(copied("readonly", "user.xdg.origin.url").unwrap(), b"https://example.org");
            assert_eq!(copied("locked", "user.scout.test").unwrap(), b"locked");
            assert_eq!((mode("readonly"), mode("locked")), (0o444, 0o550));
            // The default list is for what is made there later.
            assert_eq!(copied("shared/file", ACCESS), None);
        }
    }
}

#[test]
fn nobody_else_can_read_a_copy_before_it_is_finished() {
    let tree = tree();
    let beta = tree.path().join("beta");
    write(tree.path().join("pkg/file"), "x");
    chmod(tree.path().join("pkg/file"), 0o666);
    chmod(tree.path().join("pkg"), 0o777);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let step = {
        let (beta, seen) = (beta.clone(), Arc::clone(&seen));
        move |step: Step, _: &Path, _: &Cancel| {
            if step == Step::Bytes {
                let [hidden] = &names(&beta)[..] else { panic!("one entry") };
                let folder = beta.join(hidden);
                *seen.lock().unwrap() =
                    [folder.join("file"), folder].map(|path| path.metadata().unwrap().mode() & 0o777).to_vec();
            }
        }
    };
    assert_eq!(run_with(copy(&[tree.path().join("pkg")], beta.clone()), step).errors, [""; 0]);
    assert_eq!(*seen.lock().unwrap(), [0o600, 0o700]);
    assert_eq!(beta.join("pkg/file").metadata().unwrap().mode() & 0o777, 0o666);
    assert_eq!(beta.join("pkg").metadata().unwrap().mode() & 0o777, 0o777);

    // A single file has no private folder around it.
    let (single, seen) = (tree.path().join("single"), Arc::new(Mutex::new(0)));
    write(&single, "x");
    chmod(&single, 0o644);
    let into = tree.path().join("alpha/inner");
    fs::remove_file(into.join("deep.txt")).unwrap();
    let step = {
        let (into, seen) = (into.clone(), Arc::clone(&seen));
        move |step: Step, _: &Path, _: &Cancel| {
            if step == Step::Bytes {
                let [hidden] = &names(&into)[..] else { panic!("one entry") };
                *seen.lock().unwrap() = mode(into.join(hidden));
            }
        }
    };
    assert_eq!(run_with(copy(&[single], into.clone()), step).errors, [""; 0]);
    assert_eq!((*seen.lock().unwrap(), mode(into.join("single"))), (0o600, 0o644));
}

/// A destination that refuses every attribute whose name begins like this.
fn refusing(start: &'static [u8]) -> Host {
    let real = Host::default().set_attribute;
    let set = move |file: BorrowedFd<'_>, name: &[u8], value: &[u8]| {
        // Nobody else gets in until everything is there.
        assert_eq!(Stat::of(file)?.mode & (Mode::RWXG | Mode::RWXO), Mode::empty());
        if name.starts_with(start) { Err(Errno::OPNOTSUPP) } else { real(file, name, value) }
    };
    Host { set_attribute: Box::new(set), ..host(|_, _, _| {}) }
}

/// False, after saying so, where the file system has none.
fn give(path: &Path, name: &str, value: &[u8]) -> bool {
    let given = setxattr(path, name, value, XattrFlags::empty());
    if let Err(error) = given {
        skipped!("no {name} on {}: {error}", path.display());
    }
    given.is_ok()
}

#[test]
fn copies_report_what_the_destination_cannot_keep() {
    let tree = tree();
    let (src, beta) = (tree.path().join("src"), tree.path().join("beta"));
    let names = ["tagged", "listed", "both", "plain"];
    names.iter().for_each(|name| write(src.join(name), name));
    write(src.join("folder/inside"), "inside");
    if !give(&src.join("tagged"), "user.scout.test", b"keep") {
        return;
    }
    // Only this user may read and write; the group may do nothing, although the mode looks as if it could.
    let me = rustix::process::getuid().as_raw();
    for name in ["listed", "both"] {
        chmod(src.join(name), 0o660);
        if !give(&src.join(name), ACCESS, &access_list(me, [6, 6, 0, 6, 0])) {
            return;
        }
    }
    assert!(give(&src.join("both"), "user.one", b"1") && give(&src.join("both"), "user.two", b"2"));
    assert!(give(&src.join("folder"), DEFAULT, &access_list(me, [7, 5, 5, 5, 0])));
    chmod(src.join("folder"), 0o755);

    let sources = ["tagged", "listed", "both", "plain", "folder"].map(|name| src.join(name));
    let p = run_on(refusing(b""), copy(&sources, beta.clone()));
    let lost = |name: &str, what: &str| format!("{}: copied without {what} (Operation not supported)", src.join(name).display());
    let errors = p.errors;
    let expected = [
        lost("tagged", "user.scout.test"),
        lost("listed", "its access control list, so only its owner has access"),
        lost("both", "user.one, user.two, its access control list, so only its owner has access"),
        lost("folder", "its default access control list"),
    ];
    assert_eq!((p.state, errors, p.created.len()), (TaskState::Failed, expected.to_vec(), 5));
    names.iter().for_each(|name| assert_eq!(&read(beta.join(name)), name));
    // Without its list, the group bits would let in everyone the list kept out.
    assert_eq!(["listed", "both", "folder"].map(|name| mode(beta.join(name))), [0o600, 0o600, 0o755]);
    assert_eq!(attribute(&src.join("tagged"), "user.scout.test").unwrap(), b"keep");
}

/// Removing the original would lose it for good.
#[test]
fn cross_device_move_keeps_what_the_destination_cannot_hold() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let (from, into) = (tree.path().join("from"), other.path());
    ["tagged", "plain", "pkg/inner", "pkg/other"].iter().for_each(|name| write(from.join(name), name));
    if !give(&from.join("tagged"), "user.scout.test", b"keep") || !give(&from.join("pkg/inner"), "user.scout.test", b"keep") {
        return;
    }
    let sources = ["tagged", "plain", "pkg"].map(|name| from.join(name));
    let p = run_on(refusing(b"user."), move_to(&sources, into.to_owned()));
    let kept = |name: &str| {
        let why = "copied, but the original was kept: the copy lacks some of its metadata";
        format!("{}: {why}", from.join(name).display())
    };
    let lost = |name: &str| format!("{}: copied without user.scout.test (Operation not supported)", from.join(name).display());
    assert_eq!(p.errors, [kept("tagged"), lost("tagged"), kept("pkg"), lost("pkg/inner")]);
    assert_eq!((p.state, p.done_items), (TaskState::Failed, 3));
    assert_eq!(p.moved, [(from.join("plain"), into.join("plain"))]);
    assert!(["tagged", "plain", "pkg"].iter().all(|name| p.created.contains(&into.join(name))), "{:?}", p.created);
    assert!(!exists(from.join("plain")) && exists(from.join("pkg/other")));
    for name in ["tagged", "pkg/inner"] {
        assert_eq!(attribute(&from.join(name), "user.scout.test").unwrap(), b"keep");
        assert_eq!(read(into.join(name)), name);
    }

    // A trashed item stays in the trash, listed.
    let trash = tree.path().join("Trash");
    let trashed = run(Job::Trash { sources: vec![from.join("tagged")], trash }).moved[0].1.clone();
    let p = run_on(refusing(b"user."), Job::Restore { moves: vec![(trashed.clone(), into.join("back"))] });
    assert_eq!((p.errors.len(), p.moved), (2, vec![]));
    assert!(exists(&trashed) && trash_info_path(&trashed).is_some() && exists(into.join("back")));
}

/// On a real one, which has neither attributes nor access lists. Where a download came from counts like any other attribute.
#[test]
fn a_move_to_a_disk_without_attributes_keeps_what_has_any() {
    let names = ["download", "listed", "pkg", "plain"];
    if let Some(root) = child_root() {
        let (from, bare) = (root.join("from"), root.join("bare"));
        let p = run(move_to(&names.map(|name| from.join(name)), bare.clone()));
        let kept = |name: &str, lost: &str, what: &str| {
            let why = "copied, but the original was kept: the copy lacks some of its metadata";
            let lost = from.join(lost).display().to_string();
            [format!("{}: {why}", from.join(name).display()), format!("{lost}: copied without {what} (Operation not supported)")]
        };
        let expected = [
            kept("download", "download", "user.xdg.origin.url, user.xdg.referrer.url"),
            kept("listed", "listed", "its access control list, so only its owner has access"),
            kept("pkg", "pkg/inner", "user.xdg.origin.url"),
        ];
        assert_eq!((p.state, p.errors), (TaskState::Failed, expected.concat()));
        assert_eq!(p.moved, [(from.join("plain"), bare.join("plain"))]);
        for name in ["download", "listed", "pkg/inner", "plain"] {
            assert_eq!(read(bare.join(name)), name);
        }
        return;
    }
    let tree = tree();
    let (base, from) = (tree.path(), tree.path().join("from"));
    ["download", "listed", "pkg/inner", "plain"].iter().for_each(|name| write(from.join(name), name));
    fs::create_dir(base.join("bare")).unwrap();
    let (origin, referrer) = ("user.xdg.origin.url", "user.xdg.referrer.url");
    let list = access_list(rustix::process::getuid().as_raw(), [6, 6, 0, 6, 0]);
    let given = [("download", origin, &b"https://example.org/a"[..]), ("download", referrer, b"https://example.org/")]
        .into_iter()
        .chain([("pkg/inner", origin, &b"https://example.org/b"[..]), ("listed", ACCESS, &list)]);
    for (name, attribute, value) in given.clone() {
        if !give(&from.join(name), attribute, value) {
            return;
        }
    }
    let test = "across::a_move_to_a_disk_without_attributes_keeps_what_has_any";
    if !with_mounts(test, base, &[(Mount::Bare, &base.join("bare"))]) {
        return;
    }
    for (name, attribute_name, value) in given {
        assert_eq!(read(from.join(name)), name);
        assert_eq!(attribute(&from.join(name), attribute_name).unwrap(), value);
    }
    assert!(!exists(from.join("plain")));
}

#[test]
fn cross_device_move_keeps_setuid_only_where_the_owner_stays() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let (from, into) = (tree.path().join("from"), other.path());
    let mut sources = ["suid", "sgid"].map(|name| from.join(name)).to_vec();
    for (path, mode) in sources.iter().zip([0o4755, 0o2755]) {
        write(path, "x");
        if !chmod_special(path, mode) {
            return;
        }
    }
    // The copy gets the user's own group first, and then the original's if the user is in it.
    let Some(group) = second_group() else { return };
    let (stays, foreign) = (from.join("stays"), from.join("foreign"));
    for path in [&stays, &foreign] {
        write(path, "x");
        give_to(path, group);
        assert!(chmod_special(path, 0o2755));
    }
    sources.push(stays);
    let p = run(move_to(&sources, into.to_owned()));
    assert_eq!(p.errors, [""; 0]);
    assert_eq!(["suid", "sgid", "stays"].map(|name| mode(into.join(name))), [0o4755, 0o2755, 0o2755]);
    assert_eq!(group_of(into.join("stays")), group);
    assert!(sources.iter().all(|source| !exists(source)));

    let p = run_on(without_group(group), move_to(std::slice::from_ref(&foreign), into.to_owned()));
    let shown = foreign.display();
    let expected = [
        format!("{shown}: copied, but the original was kept: the copy lacks some of its metadata"),
        format!("{shown}: copied without its setgid bit (Operation not permitted)"),
    ];
    assert_eq!(p.errors, expected);
    assert_eq!((mode(&foreign), mode(into.join("foreign"))), (0o2755, 0o755));
}

/// A group that the user is in besides their own, which files can be given to.
fn second_group() -> Option<u32> {
    let own = rustix::process::getegid();
    let group = rustix::process::getgroups().unwrap().into_iter().find(|group| *group != own);
    if group.is_none() {
        skipped!("needs a second group that this user is in");
    }
    group.map(|group| group.as_raw())
}

fn give_to(path: &Path, group: u32) {
    std::os::unix::fs::chown(path, None, Some(group)).unwrap();
}

fn group_of(path: impl AsRef<Path>) -> u32 {
    path.as_ref().symlink_metadata().unwrap().gid()
}

fn group_name(group: u32) -> String {
    crate::entry::owner_group(0, group).1
}

/// As if the user weren't in this group, like the one of a system file.
fn without_group(group: u32) -> Host {
    let real = Host::default().set_group;
    let set = move |file: BorrowedFd<'_>, wanted: u32| if wanted == group { Err(Errno::PERM) } else { real(file, wanted) };
    Host { set_group: Box::new(set), ..host(|_, _, _| {}) }
}

fn without_its_group(source: &Path, copy: &Path, group: u32) -> String {
    let (was, is) = (group_name(group), group_name(group_of(copy)));
    let why = "Operation not permitted";
    format!("{}: copied without its group {was}, so group {is} gets only what others get ({why})", source.display())
}

/// Files with these names and modes, or folders where the name ends with a slash, that belong to `group`.
fn fill(folder: &Path, group: u32, modes: &[(&str, u32)]) {
    for (name, mode) in modes {
        let path = folder.join(name.trim_end_matches('/'));
        if !name.ends_with('/') {
            write(&path, name);
        }
        give_to(&path, group);
        chmod_special(&path, *mode);
    }
}

#[test]
fn copies_keep_their_group_where_the_user_is_in_it() {
    let Some(group) = second_group() else { return };
    let tree = tree();
    let (src, beta, team) = (tree.path().join("src"), tree.path().join("beta"), tree.path().join("team"));
    let modes = [("secret", 0o640), ("shared", 0o664), ("pkg/inner", 0o640), ("pkg/", 0o770)];
    fill(&src, group, &modes);
    let p = run(copy(&["secret", "shared", "pkg"].map(|name| src.join(name)), beta.clone()));
    assert_eq!((p.state, p.errors), (TaskState::Done, vec![]));
    for (name, expected) in modes {
        assert_eq!((group_of(beta.join(name)), mode(beta.join(name))), (group, expected), "{name}");
    }
    // A folder's setgid bit would give the copy its own group instead.
    fs::create_dir(&team).unwrap();
    give_to(&team, group);
    chmod_special(&team, 0o2775);
    let mine = src.join("mine");
    write(&mine, "x");
    chmod(&mine, 0o640);
    assert_eq!(run(copy(std::slice::from_ref(&mine), team.clone())).errors, [""; 0]);
    assert_eq!((group_of(team.join("mine")), mode(team.join("mine"))), (group_of(&mine), 0o640));
}

#[test]
fn copies_without_their_group_give_their_new_group_no_more_than_others() {
    let Some(group) = second_group() else { return };
    let tree = tree();
    let (src, beta) = (tree.path().join("src"), tree.path().join("beta"));
    // The last one's setgid bit would hand the new group on.
    let modes = [
        ("secret", 0o640),
        ("shared", 0o664),
        ("public", 0o644),
        ("shunned", 0o604),
        ("pkg/inner", 0o644),
        ("pkg/", 0o770),
        ("tools/inner", 0o644),
        ("tools/", 0o2755),
    ];
    fill(&src, group, &modes);
    write(src.join("mine"), "x");
    chmod(src.join("mine"), 0o640);
    let sources = ["secret", "shared", "public", "shunned", "pkg", "tools", "mine"].map(|name| src.join(name));
    let p = run_on(without_group(group), copy(&sources, beta.clone()));
    let lost = ["secret", "shared", "pkg"].map(|name| without_its_group(&src.join(name), &beta.join(name), group));
    assert_eq!((p.state, p.errors, p.created.len()), (TaskState::Failed, lost.to_vec(), 7));
    let copied = [0o600, 0o644, 0o644, 0o604, 0o644, 0o700, 0o644, 0o755];
    for ((name, _), expected) in modes.into_iter().zip(copied) {
        assert_ne!(group_of(beta.join(name)), group);
        assert_eq!(mode(beta.join(name)), expected, "{name}");
    }
    assert_eq!((group_of(beta.join("mine")), mode(beta.join("mine"))), (group_of(src.join("mine")), 0o640));
}

#[test]
fn cross_device_move_keeps_the_original_where_its_group_cannot_stay() {
    let Some(group) = second_group() else { return };
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let (from, into) = (tree.path().join("from"), other.path());
    fill(&from, group, &[("secret", 0o640), ("public", 0o644), ("pkg/inner", 0o644), ("pkg/", 0o770)]);
    let sources = ["secret", "public", "pkg"].map(|name| from.join(name));
    let p = run_on(without_group(group), move_to(&sources, into.to_owned()));
    let kept = "copied, but the original was kept: the copy lacks some of its metadata";
    let expected = ["secret", "pkg"].map(|name| {
        let (source, copy) = (from.join(name), into.join(name));
        [format!("{}: {kept}", source.display()), without_its_group(&source, &copy, group)]
    });
    assert_eq!(p.errors, expected.concat());
    assert_eq!(p.moved, [(from.join("public"), into.join("public"))]);
    assert_eq!((mode(from.join("secret")), group_of(from.join("secret"))), (0o640, group));
    assert_eq!([mode(into.join("secret")), mode(into.join("public")), mode(into.join("pkg"))], [0o600, 0o644, 0o700]);
    assert!(exists(from.join("pkg/inner")) && !exists(from.join("public")));

    // A group that the user is in stays, so nothing is lost. The bit goes with it, for the folder too.
    let stays = tree.path().join("stays");
    fill(&stays, group, &[("file", 0o640), ("tools/inner", 0o644)]);
    give_to(&stays.join("tools"), group);
    let special = chmod_special(stays.join("tools"), 0o2755);
    let sources = ["file", "tools"].map(|name| stays.join(name));
    let p = run(move_to(&sources, into.to_owned()));
    assert_eq!((&p.errors, names(&stays)), (&vec![], vec![]));
    assert_eq!((group_of(into.join("file")), mode(into.join("file"))), (group, 0o640));
    assert_eq!((group_of(into.join("tools")), mode(into.join("tools"))), (group, if special { 0o2755 } else { 0o755 }));

    // Undo knows both again, though they changed hands on the way.
    let stamps = p.moved.iter().map(|(_, to)| crate::undo::FileStamp::of(to).unwrap()).collect();
    let moves = p.moved.into_iter().map(|(from, to)| (to, from)).collect();
    let back = Task::start_recorded(host(|_, _, _| {}), Job::Restore { moves }, Some(stamps), || {}).wait(LIMIT).unwrap();
    assert_eq!((back.errors, group_of(stays.join("file"))), (vec![], group));
}

/// Where a folder's setgid bit can't stay, neither may the folder that has it.
#[test]
fn cross_device_move_keeps_a_setgid_folder_whose_group_cannot_stay() {
    let Some(group) = second_group() else { return };
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let tools = tree.path().join("from/tools");
    fill(&tree.path().join("from"), group, &[("tools/inner", 0o644)]);
    give_to(&tools, group);
    if !chmod_special(&tools, 0o2755) {
        return;
    }
    let p = run_on(without_group(group), move_to(std::slice::from_ref(&tools), other.path().to_owned()));
    let kept = "copied, but the original was kept: the copy lacks some of its metadata";
    let lost = "copied without its setgid bit (Operation not permitted)";
    assert_eq!(p.errors, [kept, lost].map(|why| format!("{}: {why}", tools.display())));
    assert_eq!((mode(&tools), mode(other.path().join("tools"))), (0o2755, 0o755));
    assert!(exists(tools.join("inner")));
}

/// A disk that answers each mode with `answer`: `Ok(true)` takes it, and `Ok(false)` changes nothing and reports success, as
/// vfat does with a mode that it can't show.
fn with_modes(answer: impl FnMut(u32) -> rustix::io::Result<bool> + Send + 'static, host: Host) -> Host {
    let (real, answer) = (Host::default().set_mode, Mutex::new(answer));
    let set = move |file: BorrowedFd<'_>, mode: Mode| {
        let takes = (*answer.lock().unwrap())(mode.bits() & 0o7777)?;
        if takes { real(file, mode) } else { Ok(()) }
    };
    Host { set_mode: Box::new(set), ..host }
}

const KEPT: &str = "copied, but the original was kept: the copy lacks some of its metadata";

/// On a disk that doesn't keep modes, every file gets the access that the mount options give, and a group's bits mean nothing.
/// There a group that can't stay isn't lost, but any other failure to set the mode is.
#[test]
fn a_move_counts_the_group_only_where_modes_hold() {
    #[derive(Clone, Copy, PartialEq)]
    enum Outcome {
        Moves,
        ForItsGroup,
        ForItsMode(Errno),
        ForItsBit(&'static str),
    }
    use Outcome::*;
    type Answer = Box<dyn FnMut(u32) -> rustix::io::Result<bool> + Send>;
    // Takes this many modes, and then answers differently.
    let takes = |mut count: u32, then: rustix::io::Result<bool>| -> Answer {
        Box::new(move |_| {
            let left = count > 0;
            count = count.saturating_sub(1);
            if left { Ok(true) } else { then }
        })
    };
    let always = |answer| takes(0, answer);
    let fails_once = |at: u32| -> Answer {
        let mut asked = 0;
        Box::new(move |_| {
            asked += 1;
            if asked == at { Err(Errno::IO) } else { Ok(true) }
        })
    };
    let without_special = |rest| -> Answer { Box::new(move |mode| if mode & 0o7000 != 0 { Err(Errno::PERM) } else { Ok(rest) }) };
    let Some(group) = second_group() else { return };
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let (from, into) = (tree.path().join("from"), other.path());
    // Files are made 0600 and folders 0700, which 0640 and 0750 narrow to, so a disk that ignores modes can show the right one.
    let items = [
        ("held", 0o640, always(Ok(true)), ForItsGroup, 0o600),
        ("folder/", 0o750, always(Ok(true)), ForItsGroup, 0o700),
        ("ignored", 0o640, always(Ok(false)), Moves, 0o600),
        ("shared", 0o664, always(Ok(false)), Moves, 0o600),
        ("unsupported", 0o640, always(Err(Errno::OPNOTSUPP)), Moves, 0o600),
        ("unknown", 0o640, always(Err(Errno::NOSYS)), Moves, 0o600),
        // One that takes modes and then stops is failing, whatever it shows.
        ("fickle", 0o640, takes(2, Ok(false)), ForItsMode(Errno::OPNOTSUPP), 0o200),
        // A disk that fails otherwise may keep modes.
        ("refused", 0o640, always(Err(Errno::PERM)), ForItsMode(Errno::PERM), 0o600),
        ("broken", 0o640, always(Err(Errno::IO)), ForItsMode(Errno::IO), 0o600),
        ("full", 0o640, always(Err(Errno::NOSPC)), ForItsMode(Errno::NOSPC), 0o600),
        ("readonly", 0o640, always(Err(Errno::ROFS)), ForItsMode(Errno::ROFS), 0o600),
        // Nothing says that this one ignores modes: it only failed to answer when asked about that.
        ("hiccup", 0o640, fails_once(2), ForItsGroup, 0o600),
        // And never leaves a folder so that its owner can't open it.
        ("stuck/", 0o750, takes(1, Err(Errno::IO)), ForItsMode(Errno::IO), 0o700),
        // Without the sticky bit, anyone could remove what others put there.
        ("sticky/", 0o1777, without_special(true), ForItsBit("its sticky bit"), 0o755),
        // vfat refuses setuid bits and the like, and ignores the rest.
        ("setuid", 0o4750, without_special(false), ForItsBit("its setuid bit"), 0o600),
    ];
    for (name, had, mut answer, outcome, copied) in items {
        if name.ends_with('/') {
            fs::create_dir_all(from.join(name)).unwrap();
        }
        fill(&from, group, &[(name, had)]);
        let name = name.trim_end_matches('/');
        let (source, copy) = (from.join(name), into.join(name));
        if mode(&source) != had {
            continue;
        }
        let asked = Arc::new(Mutex::new(Vec::new()));
        let host = {
            let asked = Arc::clone(&asked);
            let answer = move |mode| {
                asked.lock().unwrap().push(mode);
                answer(mode)
            };
            with_modes(answer, without_group(group))
        };
        let p = run_on(host, move_to(std::slice::from_ref(&source), into.to_owned()));
        let shown = source.display();
        let kept = format!("{shown}: {KEPT}");
        let without = |what: &str, why: Errno| format!("{shown}: copied without {what} ({})", crate::os_message(&why.into()));
        let expected = match outcome {
            Moves => vec![],
            ForItsGroup => vec![kept, without_its_group(&source, &copy, group)],
            ForItsMode(why) => vec![kept, without("its mode", why), without_its_group(&source, &copy, group)],
            ForItsBit(bit) => vec![kept, without(bit, Errno::PERM)],
        };
        assert_eq!(p.errors, expected, "{name}");
        assert_eq!((exists(&source), mode(&copy)), (outcome != Moves, copied), "{name}");
        if outcome != Moves {
            assert_eq!(mode(&source), had, "{name}");
        }
        // Finding out gives nobody more than the copy gets, but the owner the right to read where nobody may read or run it.
        let most = (had & !0o070) | (had & ((had & 0o007) << 3));
        let allowed = if most & 0o555 == 0 { most | 0o400 } else { most };
        let asked = asked.lock().unwrap();
        assert!(!asked.is_empty(), "{name}");
        for mode in asked.iter() {
            assert_eq!(mode & !allowed, 0, "{name} asked for {mode:o}");
        }
    }
}

/// A copy gets no setuid bit, nor a setgid bit for another group, but a folder's setgid and sticky bits are its own.
#[test]
fn copies_say_which_special_bits_the_disk_refuses() {
    let tree = tree();
    let (src, beta) = (tree.path().join("src"), tree.path().join("beta"));
    let sources = ["sticky", "shared"].map(|name| src.join(name));
    for (path, mode) in sources.iter().zip([0o1777, 0o2775]) {
        fs::create_dir_all(path).unwrap();
        if !chmod_special(path, mode) {
            return;
        }
    }
    let [sticky, shared] = sources.each_ref().map(|path| path.display());
    let lost_sticky = format!("{sticky}: copied without its sticky bit (Operation not permitted)");
    let refuses = with_modes(|mode| if mode & 0o7000 != 0 { Err(Errno::PERM) } else { Ok(true) }, host(|_, _, _| {}));
    let p = run_on(refuses, copy(&sources, beta.clone()));
    let lost_group = format!("{shared}: copied without its setgid bit (Operation not permitted)");
    assert_eq!(p.errors, [lost_sticky.clone(), lost_group]);
    assert_eq!(["sticky", "shared"].map(|name| mode(beta.join(name))), [0o755, 0o775]);

    // Some take the mode and only leave that bit out.
    let real = Host::default().set_mode;
    let drops = Host { set_mode: Box::new(move |file, mode| real(file, mode - Mode::SVTX)), ..host(|_, _, _| {}) };
    let into = tree.path().join("alpha");
    let p = run_on(drops, copy(&sources[..1], into.clone()));
    assert_eq!((p.errors, mode(into.join("sticky"))), (vec![lost_sticky], 0o755));
}

/// As on a USB stick with vfat: one group, no modes and no attributes. Losing the group doesn't count there, the others do.
#[test]
fn a_move_to_a_disk_without_modes_keeps_what_has_attributes() {
    let Some(group) = second_group() else { return };
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let (from, into) = (tree.path().join("from"), other.path());
    fill(&from, group, &[("tagged", 0o640), ("listed", 0o640), ("plain", 0o640)]);
    let list = access_list(rustix::process::getuid().as_raw(), [6, 4, 4, 4, 0]);
    let origin = ("user.xdg.origin.url", &b"https://example.org/download"[..]);
    if !give(&from.join("tagged"), origin.0, origin.1) || !give(&from.join("listed"), ACCESS, &list) {
        return;
    }
    let set_group = without_group(group).set_group;
    let host = with_modes(|_| Ok(false), Host { set_group, ..refusing(b"") });
    let sources = ["tagged", "listed", "plain"].map(|name| from.join(name));
    let p = run_on(host, move_to(&sources, into.to_owned()));
    let kept = |name: &str, what: &str| {
        let shown = from.join(name).display().to_string();
        [format!("{shown}: {KEPT}"), format!("{shown}: copied without {what} (Operation not supported)")]
    };
    let expected = [kept("tagged", origin.0), kept("listed", "its access control list, so only its owner has access")];
    assert_eq!(p.errors, expected.concat());
    assert_eq!(p.moved, [(from.join("plain"), into.join("plain"))]);
    assert_eq!(attribute(&from.join("tagged"), origin.0).unwrap(), origin.1);
    assert_eq!(attribute(&from.join("listed"), ACCESS), Some(list));
    assert!(!exists(from.join("plain")));
}

/// A list that the disk keeps says who gets in, also where modes mean nothing.
#[test]
fn a_group_narrowed_through_a_list_counts_where_modes_are_ignored() {
    let Some(group) = second_group() else { return };
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let (from, into) = (tree.path().join("from"), other.path());
    fs::create_dir_all(from.join("team")).unwrap();
    // The folder's mode gives the group no more than others; its default list does.
    fill(&from, group, &[("listed", 0o660), ("team/", 0o755), ("plain", 0o640)]);
    let listed = give(&from.join("listed"), ACCESS, &access_list(65534, [6, 6, 6, 6, 0]));
    if !listed || !give(&from.join("team"), DEFAULT, &access_list(65534, [7, 5, 7, 7, 0])) {
        return;
    }
    let sources = ["listed", "team", "plain"].map(|name| from.join(name));
    let p = run_on(with_modes(|_| Ok(false), without_group(group)), move_to(&sources, into.to_owned()));
    let expected = ["listed", "team"].map(|name| {
        let source = from.join(name);
        [format!("{}: {KEPT}", source.display()), without_its_group(&source, &into.join(name), group)]
    });
    assert_eq!(p.errors, expected.concat());
    assert_eq!(p.moved, [(from.join("plain"), into.join("plain"))]);
    assert_eq!(attribute(&into.join("listed"), ACCESS), Some(access_list(65534, [6, 6, 0, 6, 0])));
    assert_eq!(attribute(&into.join("team"), DEFAULT), Some(access_list(65534, [7, 5, 0, 5, 0])));
    assert!(exists(from.join("listed")) && exists(from.join("team")));
}

/// What the group and the users named in the list may really do.
fn list_rights(list: &[u8]) -> [u16; 5] {
    let at = |i: usize| u16::from_le_bytes([list[4 + 8 * i + 2], list[4 + 8 * i + 3]]);
    std::array::from_fn(at)
}

/// The list's mask shows as the group's bits, and the list is there before the final mode is.
#[test]
fn a_list_never_lets_the_new_group_in() {
    let Some(group) = second_group() else { return };
    let tree = tree();
    let (src, beta) = (tree.path().join("src"), tree.path().join("beta"));
    let me = rustix::process::getuid().as_raw();
    write(src.join("listed"), "x");
    write(src.join("folder/inner"), "x");
    for (name, rights) in [("listed", [6, 6, 4, 6, 0]), ("folder", [7, 7, 5, 7, 1])] {
        give_to(&src.join(name), group);
        if !give(&src.join(name), ACCESS, &access_list(me, rights)) {
            return;
        }
    }
    let seen = Arc::new(Mutex::new(Vec::new()));
    let set = {
        let (real, seen) = (Host::default().set_attribute, Arc::clone(&seen));
        move |file: BorrowedFd<'_>, name: &[u8], value: &[u8]| {
            real(file, name, value)?;
            seen.lock().unwrap().push(Stat::of(file)?.mode.bits() & 0o777);
            Ok(())
        }
    };
    let host = Host { set_attribute: Box::new(set), ..without_group(group) };
    let sources = ["listed", "folder"].map(|name| src.join(name));
    let p = run_on(host, copy(&sources, beta.clone()));
    let lost = ["listed", "folder"].map(|name| without_its_group(&src.join(name), &beta.join(name), group));
    assert_eq!(p.errors, lost);
    // The mode shows the most anyone but the owner may do, which the named user still needs.
    assert_eq!(*seen.lock().unwrap(), [0o660, 0o771]);
    assert_eq!([mode(beta.join("listed")), mode(beta.join("folder"))], [0o660, 0o771]);
    // The group's own entry is what others get, from the moment the list is there.
    let list = |name: &str| list_rights(&attribute(&beta.join(name), ACCESS).unwrap());
    assert_eq!([list("listed"), list("folder")], [[6, 6, 0, 6, 0], [7, 7, 1, 7, 1]]);

    // With its group, a copy keeps the list as it is.
    let kept = tree.path().join("kept");
    fs::create_dir(&kept).unwrap();
    assert_eq!(run(copy(&sources, kept.clone())).errors, [""; 0]);
    assert_eq!(attribute(&kept.join("listed"), ACCESS), attribute(&src.join("listed"), ACCESS));
    assert_eq!((mode(kept.join("listed")), group_of(kept.join("listed"))), (0o660, group));
}

/// Without any stand-in: in a process that has only the user's own group, the kernel says no.
#[test]
fn a_group_that_is_really_out_of_reach() {
    if let Some(root) = child_root() {
        let p = run(copy(&[root.join("secret")], root.join("beta")));
        let copy = root.join("beta/secret");
        assert_eq!(p.errors.len(), 1);
        assert!(
            p.errors[0].contains(": copied without its group ") && p.errors[0].contains(" gets only what others get ("),
            "{:?}",
            p.errors
        );
        return assert_eq!(mode(copy), 0o600);
    }
    let Some(group) = second_group() else { return };
    let tree = tree();
    let (secret, bare) = (tree.path().join("secret"), tree.path().join("bare"));
    write(&secret, "x");
    give_to(&secret, group);
    chmod(&secret, 0o640);
    fs::create_dir(&bare).unwrap();
    with_mounts("across::a_group_that_is_really_out_of_reach", tree.path(), &[(Mount::Bare, &bare)]);
}

#[test]
fn losing_an_access_list_gives_nobody_more_rights() {
    // For the last two, the child process has no such user.
    let names = ["plain", "listed", "foreign", "denied"];
    if let Some(root) = child_root() {
        for (into, expected, first_lost) in [("bare", [0o660, 0o600, 0o600, 0o600], 1), ("near", [0o660, 0o660, 0o600, 0o600], 2)]
        {
            let p = run(copy(&names.map(|name| root.join(name)), root.join(into)));
            let what = "copied without its access control list, so only its owner has access";
            // The kernel looks for the users before it asks the file system.
            let why = |name| if name == "listed" { "Operation not supported" } else { "Invalid argument" };
            let lost = names[first_lost..].iter().map(|name| format!("{}: {what} ({})", root.join(name).display(), why(*name)));
            assert_eq!(p.errors, lost.collect::<Vec<_>>(), "{into}");
            let modes = p.created.iter().map(|copy| copy.metadata().unwrap().mode() & 0o777).collect::<Vec<_>>();
            assert_eq!(modes, expected, "{into}");
        }
        return;
    }
    let tree = tree();
    let base = tree.path();
    let me = rustix::process::getuid().as_raw();
    // One user may read and write, and the group may do nothing, although the mode looks as if it could.
    let shared = [6, 6, 0, 6, 0];
    // Everybody may read, but not this user.
    let denied = [6, 0, 0, 0, 4];
    let lists = [None, Some(access_list(me, shared)), Some(access_list(65534, shared)), Some(access_list(65534, denied))];
    for (name, list) in names.into_iter().zip(lists) {
        write(base.join(name), "x");
        chmod(base.join(name), 0o660);
        if let Some(Err(error)) = list.map(|list| setxattr(base.join(name), ACCESS, &list, XattrFlags::empty())) {
            return skipped!("no access lists here: {error}");
        }
    }
    let modes = names.map(|name| base.join(name).metadata().unwrap().mode() & 0o777);
    assert_eq!(modes, [0o660, 0o660, 0o660, 0o604]);
    fs::create_dir(base.join("near")).unwrap();
    fs::create_dir(base.join("bare")).unwrap();
    with_mounts("across::losing_an_access_list_gives_nobody_more_rights", base, &[(Mount::Bare, &base.join("bare"))]);
}

#[test]
fn mounted_folders_are_never_emptied() {
    if let Some(root) = child_root() {
        return below_a_mount(&root);
    }
    let tree = tree();
    let base = tree.path();
    for name in ["one", "two"] {
        write(base.join(name).join("deep/before"), "x");
        write(base.join(name).join("zafter"), "x");
        fs::create_dir(base.join(name).join("deep/mnt")).unwrap();
    }
    write(base.join("victim/folder/keep"), "keep");
    let mounts = ["one", "two"].map(|name| base.join(name).join("deep/mnt"));
    let victim = base.join("victim");
    with_mounts(
        "across::mounted_folders_are_never_emptied",
        base,
        &[(Mount::Again(&victim), &mounts[0]), (Mount::Again(&victim), &mounts[1])],
    );
    assert_eq!(read(base.join("victim/folder/keep")), "keep");
}

fn below_a_mount(base: &Path) {
    let mount = base.join("one/deep/mnt");
    assert_eq!(read(mount.join("folder/keep")), "keep");
    let stays = format!("{}: is a mount point", mount.display());
    for source in [base.join("one"), mount.clone()] {
        let p = run(Job::Delete { sources: vec![source] });
        assert_eq!((p.state, p.errors), (TaskState::Failed, vec![stays.clone()]));
    }
    // Only the way there is left.
    assert_eq!((names(base.join("one")), names(base.join("one/deep"))), (vec!["deep".into()], vec!["mnt".into()]));
    assert_eq!(names(&mount), ["folder"]);
    // Inside the mount, everything is as usual.
    write(mount.join("doomed/x"), "x");
    assert_eq!(run(Job::Delete { sources: vec![mount.join("doomed")] }).state, TaskState::Done);

    // A copy goes on into the mount, but the move that follows only empties its own file system.
    let tree = tempfile::tempdir_in(base).unwrap();
    let Some(other) = other_device(&tree) else { return };
    let two = base.join("two");
    let p = run(move_to(std::slice::from_ref(&two), other.path().to_owned()));
    let expected = [
        format!("{}: is a mount point", two.join("deep/mnt").display()),
        format!("{}: copied, but the original could not be fully removed", two.display()),
    ];
    assert_eq!(p.errors, expected);
    assert_eq!(read(other.path().join("two/deep/mnt/folder/keep")), "keep");
    assert_eq!(read(two.join("deep/mnt/folder/keep")), "keep");
    assert_eq!(names(two.join("deep")), ["mnt"]);
}

const CHANGED: &str = "copied, but the original was kept: it changed during the move";

/// Runs `change` once the copy is made, and before the original goes.
fn changing(change: impl Fn() + Send + 'static) -> Host {
    with_disk(move |call| {
        if call == 1 {
            change();
        }
        Ok(())
    })
}

/// The copy doesn't have what was changed, so it can't replace the original.
#[test]
fn an_original_whose_metadata_changed_is_kept() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let from = tree.path().join("from");
    type Change = fn(&Path) -> bool;
    let changes: [(&str, Change); 4] = [
        ("group", |path| {
            let Some(group) = second_group() else { return false };
            give_to(path, group);
            true
        }),
        ("mode", |path| {
            chmod(path, 0o700);
            true
        }),
        ("attribute", |path| give(path, "user.scout.test", b"late")),
        ("list", |path| give(path, ACCESS, &access_list(rustix::process::getuid().as_raw(), [7, 5, 0, 5, 0]))),
    ];
    for (name, change) in changes {
        for folder in [false, true] {
            let (source, into) = (from.join(name), other.path().join(format!("{name} {folder}")));
            fs::create_dir(&into).unwrap();
            let inside = if folder { source.join("x") } else { source.clone() };
            write(&inside, "x");
            chmod(&source, 0o755);
            let changed = Arc::new(AtomicBool::new(false));
            let host = {
                let (source, changed) = (source.clone(), Arc::clone(&changed));
                changing(move || changed.store(change(&source), Ordering::Relaxed))
            };
            let p = run_on(host, move_to(std::slice::from_ref(&source), into.clone()));
            if changed.load(Ordering::Relaxed) {
                assert_eq!(p.errors, [format!("{}: {CHANGED}", source.display())], "{name} {folder}");
                assert_eq!((p.moved, p.created), (vec![], vec![into.join(name)]));
                assert_eq!((read(&inside), exists(into.join(name))), ("x".into(), true));
            }
            fs::remove_dir_all(&from).unwrap();
        }
    }
}

/// Inside a folder, only what changed stays.
#[test]
fn an_entry_whose_mode_changed_is_left_in_place() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let pkg = tree.path().join("pkg");
    ["one", "two"].iter().for_each(|name| write(pkg.join(name), name));
    let host = {
        let one = pkg.join("one");
        changing(move || chmod(&one, 0o600))
    };
    let p = run_on(host, move_to(std::slice::from_ref(&pkg), other.path().to_owned()));
    assert_eq!(p.errors[0], format!("{}: changed during the move, so it was left in place", pkg.join("one").display()));
    assert_eq!((names(&pkg), mode(pkg.join("one"))), (vec!["one".into()], 0o600));
}

/// Removing one name changes the time of the others, and nothing else about them.
#[test]
fn two_names_of_one_file_are_moved_together() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let pkg = tree.path().join("pkg");
    write(pkg.join("one"), "x");
    let tagged = give(&pkg.join("one"), "user.scout.test", b"keep");
    fs::hard_link(pkg.join("one"), pkg.join("two")).unwrap();
    fs::hard_link(pkg.join("one"), tree.path().join("beside")).unwrap();
    let sources = [pkg.clone(), tree.path().join("beside")];
    let p = run(move_to(&sources, other.path().to_owned()));
    assert_eq!((p.errors, p.moved.len()), (vec![], 2));
    assert!(!exists(&pkg) && !exists(&sources[1]));
    if tagged {
        assert_eq!(attribute(&other.path().join("pkg/two"), "user.scout.test").unwrap(), b"keep");
    }
}

/// Everything that kept the original is said, not only the first thing.
#[test]
fn a_failing_disk_does_not_hide_lost_metadata() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let source = tree.path().join("tagged");
    write(&source, "x");
    if !give(&source, "user.scout.test", b"keep") {
        return;
    }
    let calls = AtomicUsize::new(0);
    let failing =
        Box::new(move |_: BorrowedFd<'_>| if calls.fetch_add(1, Ordering::Relaxed) == 1 { Err(Errno::IO) } else { Ok(()) });
    let p = run_on(Host { sync: failing, ..refusing(b"user.") }, move_to(std::slice::from_ref(&source), other.path().to_owned()));
    let source = source.display();
    let disk = "copied, but the original was kept: the copy could not be written to the disk: Input/output error";
    let lost = "copied without user.scout.test (Operation not supported)";
    assert_eq!(p.errors, [format!("{source}: {disk}"), format!("{source}: {lost}")]);
}

#[test]
fn a_partly_restored_item_stays_listed() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let pkg = other.path().join("pkg");
    write(pkg.join("one"), "one");
    let trashed = run(Job::Trash { sources: vec![pkg], trash: other.path().join("Trash") }).moved[0].1.clone();
    let host = {
        let late = trashed.join("late");
        changing(move || write(&late, "late"))
    };
    let p = run_on(host, Job::Restore { moves: vec![(trashed.clone(), tree.path().join("back"))] });
    assert_eq!((p.state, names(&trashed)), (TaskState::Failed, vec!["late".into()]));
    assert!(trash_info_path(&trashed).is_some());
    assert_eq!(read(tree.path().join("back/one")), "one");
}

/// Copying on without them would lose them silently.
#[test]
fn unreadable_attributes_stop_the_copy() {
    let tree = tree();
    let beta = tree.path().join("beta");
    let sources = ["notes.md", "alpha"].map(|name| tree.path().join(name));
    if !sources.iter().all(|source| give(source, "user.scout.test", b"keep")) {
        return;
    }
    let get = |_: BorrowedFd<'_>, _: &[u8], _: &mut [u8]| Err(Errno::IO);
    let p = run_on(Host { get_attribute: Box::new(get), ..host(|_, _, _| {}) }, copy(&sources, beta.clone()));
    let error = "its extended attributes could not be copied: Input/output error";
    assert_eq!(p.errors, sources.each_ref().map(|source| format!("{}: {error}", source.display())));
    assert_eq!(names(beta), [""; 0]);
    // One that was removed meanwhile is no reason to stop.
    let get = |_: BorrowedFd<'_>, _: &[u8], _: &mut [u8]| Err(Errno::NODATA);
    let p = run_on(Host { get_attribute: Box::new(get), ..host(|_, _, _| {}) }, copy(&sources[..1], tree.path().join("beta")));
    assert_eq!(p.errors, [""; 0]);
}

/// The folder was as it had been copied when its turn came, and changed while what is in it was removed.
#[test]
fn a_folder_that_changes_while_it_is_emptied_stays() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    for (round, nested) in [("one", false), ("two", true)] {
        for tagged in [false, true] {
            let name = format!("{round} {tagged}");
            let top = tree.path().join(&name);
            let folder = if nested { top.join("deep/er") } else { top.clone() };
            write(folder.join("file"), "x");
            chmod(&folder, 0o755);
            let changed = Arc::new(AtomicBool::new(false));
            let step = {
                let (folder, changed) = (folder.clone(), Arc::clone(&changed));
                during(Step::Remove, folder.clone(), 1, move || {
                    let done = tagged || {
                        chmod(&folder, 0o700);
                        true
                    };
                    let done = done && (!tagged || give(&folder, "user.scout.test", b"late"));
                    changed.store(done, Ordering::Relaxed);
                })
            };
            let p = run_with(move_to(std::slice::from_ref(&top), other.path().to_owned()), step);
            if changed.load(Ordering::Relaxed) {
                let left = "changed during the move, so it was left in place";
                assert_eq!(p.errors[0], format!("{}: {left}", folder.display()), "{name}");
                assert_eq!((names(&folder), mode(&folder)), (vec![], if tagged { 0o755 } else { 0o700 }));
            }
        }
    }
}

/// Where the clock is coarse, a change right after the copy leaves the same time behind.
#[test]
fn attributes_are_compared_whatever_the_time_says() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let source = tree.path().join("tagged");
    write(&source, "x");
    if !give(&source, "user.scout.test", b"before") {
        return;
    }
    // Stands in for the change: the file's times stay as they are.
    let changed = Arc::new(AtomicBool::new(false));
    let get = {
        let (real, changed) = (Host::default().get_attribute, Arc::clone(&changed));
        move |file: BorrowedFd<'_>, name: &[u8], buffer: &mut [u8]| {
            let length = real(file, name, buffer)?;
            if changed.load(Ordering::Relaxed) && !buffer.is_empty() {
                buffer[..length].copy_from_slice(b"behind");
            }
            Ok(length)
        }
    };
    let host = Host { get_attribute: Box::new(get), ..changing(move || changed.store(true, Ordering::Relaxed)) };
    let p = run_on(host, move_to(std::slice::from_ref(&source), other.path().to_owned()));
    assert_eq!(p.errors, [format!("{}: {CHANGED}", source.display())]);
    assert!(exists(&source));
}

/// Taking an attribute away and giving it back can change where it is in the list.
#[test]
fn the_order_of_attributes_is_no_change() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let source = tree.path().join("tagged");
    write(&source, "x");
    if !give(&source, "user.one", b"1") || !give(&source, "user.two", b"2") {
        return;
    }
    let host = {
        let source = source.clone();
        changing(move || {
            rustix::fs::removexattr(&source, "user.one").unwrap();
            assert!(give(&source, "user.one", b"1"));
        })
    };
    let p = run_on(host, move_to(std::slice::from_ref(&source), other.path().to_owned()));
    assert_eq!((p.errors, exists(&source)), (vec![], false));
}

/// There the only time that could tell one file from the next changes when another name of the file goes, and for a
/// folder when something in it does.
#[test]
fn moves_from_a_disk_without_birth_times_are_complete() {
    if let Some(root) = child_root() {
        let near = tempfile::tempdir_in(&root).unwrap();
        let Some(other) = other_device(&near) else { return };
        let bare = root.join("bare");
        write(bare.join("pkg/deep/one"), "x");
        assert!(bare.metadata().unwrap().created().is_err(), "it has birth times");
        for name in ["pkg/deep/two", "pkg/three", "beside"] {
            fs::hard_link(bare.join("pkg/deep/one"), bare.join(name)).unwrap();
        }
        let slowly = host(|step, _, _| {
            if step == Step::Remove {
                super::random::let_a_tick_pass();
            }
        });
        let p = run_on(slowly, move_to(&[bare.join("pkg"), bare.join("beside")], other.path().to_owned()));
        assert_eq!((p.errors, p.moved.len()), (vec![], 2));
        assert_eq!(names(&bare), [""; 0]);
        // A change of the mode is noticed there too.
        let changed = bare.join("changed");
        write(&changed, "x");
        chmod(&changed, 0o644);
        let host = {
            let changed = changed.clone();
            changing(move || chmod(&changed, 0o600))
        };
        let p = run_on(host, move_to(std::slice::from_ref(&changed), other.path().to_owned()));
        assert_eq!(p.errors, [format!("{}: {CHANGED}", changed.display())]);
        return assert_eq!(names(other.path().join("pkg/deep")), ["one", "two"]);
    }
    let tree = tree();
    let bare = tree.path().join("bare");
    fs::create_dir(&bare).unwrap();
    with_mounts("across::moves_from_a_disk_without_birth_times_are_complete", tree.path(), &[(Mount::Bare, &bare)]);
}

/// What the copy lacks is the more useful thing to say, as the user can't see it.
#[test]
fn lost_metadata_is_said_before_a_change() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let source = tree.path().join("tagged");
    write(&source, "x");
    chmod(&source, 0o644);
    if !give(&source, "user.scout.test", b"keep") {
        return;
    }
    let change = {
        let source = source.clone();
        changing(move || chmod(&source, 0o600))
    };
    let host = Host { sync: change.sync, ..refusing(b"user.") };
    let p = run_on(host, move_to(std::slice::from_ref(&source), other.path().to_owned()));
    let source = source.display();
    let expected = [
        format!("{source}: copied, but the original was kept: the copy lacks some of its metadata"),
        format!("{source}: copied without user.scout.test (Operation not supported)"),
    ];
    assert_eq!(p.errors, expected);
}

/// Nothing is said about a change, as nobody looked at it before.
#[test]
fn a_missing_source_is_called_that_across_disks() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let gone = tree.path().join("gone");
    let to = other.path().join("new/gone");
    for job in [move_to(std::slice::from_ref(&gone), other.path().to_owned()), Job::Restore { moves: vec![(gone.clone(), to)] }] {
        let p = run(job);
        assert_eq!(p.errors, [format!("{}: No such file or directory", gone.display())]);
        assert_eq!(names(other.path()), [""; 0]);
    }
}

/// What is made in the folder later would give the new group the old one's rights.
#[test]
fn a_default_list_gives_the_new_group_no_more_than_others() {
    let Some(group) = second_group() else { return };
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let me = rustix::process::getuid().as_raw();
    let from = tree.path().join("from");
    // The group's and everybody else's own rights are the same, so the mode says nothing about it.
    for (name, rights) in [("wide", [7, 7, 7, 7, 0]), ("same", [7, 5, 5, 5, 5])] {
        fs::create_dir_all(from.join(name)).unwrap();
        give_to(&from.join(name), group);
        chmod(from.join(name), 0o755);
        if !give(&from.join(name), DEFAULT, &access_list(me, rights)) {
            return;
        }
    }
    let sources = ["wide", "same"].map(|name| from.join(name));
    let p = run_on(without_group(group), move_to(&sources, other.path().to_owned()));
    let kept = "copied, but the original was kept: the copy lacks some of its metadata";
    let wide = other.path().join("wide");
    assert_eq!(p.errors, [format!("{}: {kept}", sources[0].display()), without_its_group(&sources[0], &wide, group)]);
    assert_eq!(p.moved, [(sources[1].clone(), other.path().join("same"))]);
    assert!(exists(&sources[0]) && !exists(&sources[1]));
    // Nothing else about it changed.
    assert_eq!((list_rights(&attribute(&wide, DEFAULT).unwrap()), mode(&wide)), ([7, 7, 0, 7, 0], 0o755));
    write(wide.join("later"), "x");
    let [_, _, group_gets, _, others_get] = list_rights(&attribute(&wide.join("later"), ACCESS).unwrap());
    assert_eq!((group_gets, others_get), (0, 0));
    assert_eq!(attribute(&other.path().join("same"), DEFAULT), Some(access_list(me, [7, 5, 5, 5, 5])));

    // With its group, it keeps the list.
    let p = run(move_to(&sources[..1], tree.path().join("beta")));
    assert_eq!(p.errors, [""; 0]);
    let p = run(move_to(&[tree.path().join("beta/wide")], other.path().to_owned()));
    assert_eq!((p.errors, list_rights(&attribute(&other.path().join("wide (2)"), DEFAULT).unwrap())), (vec![], [7, 7, 7, 7, 0]));
}

/// The cases of the Qt build's listsGiveACopysNewGroupNoMoreThanOthers.
#[test]
fn lists_give_a_copys_new_group_no_more_than_others() {
    let Some(group) = second_group() else { return };
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let (src, beta) = (tree.path().join("src"), tree.path().join("beta"));
    // The rights of the owner, of nobody, of the group, the most of these, and of others.
    let with_user = |rights| access_list(65534, rights);
    let with_group = |[owner, one, group, most, others]: [u16; 5]| {
        list_of(&[(1, owner, NO_ID), (4, group, NO_ID), (8, one, 65534), (0x10, most, NO_ID), (0x20, others, NO_ID)])
    };
    let short = |[owner, group, others]: [u16; 3]| list_of(&[(1, owner, NO_ID), (4, group, NO_ID), (0x20, others, NO_ID)]);
    let items = [
        ("named", 0o660, ACCESS, with_user([6, 6, 6, 6, 0]), with_user([6, 6, 0, 6, 0]), 0o660, true),
        ("grouped", 0o660, ACCESS, with_group([6, 4, 6, 6, 0]), with_group([6, 4, 0, 4, 0]), 0o640, true),
        ("nothing", 0o660, ACCESS, with_user([6, 6, 0, 6, 0]), with_user([6, 6, 0, 6, 0]), 0o660, false),
        // The mask takes from the group what others don't get, until it is widened.
        ("masked", 0o644, ACCESS, with_user([6, 4, 6, 4, 4]), with_user([6, 4, 4, 4, 4]), 0o644, false),
        // Then nobody may do less, so the mask and the mode stay.
        ("hidden", 0o644, ACCESS, with_user([6, 0, 2, 4, 4]), with_user([6, 0, 0, 4, 4]), 0o644, false),
        ("team", 0o2755, DEFAULT, with_user([7, 5, 7, 7, 0]), with_user([7, 5, 0, 5, 0]), 0o755, true),
        ("bare", 0o2755, DEFAULT, short([7, 7, 0]), short([7, 0, 0]), 0o755, true),
        ("plain", 0o755, DEFAULT, with_user([7, 5, 7, 7, 0]), with_user([7, 5, 0, 5, 0]), 0o755, true),
    ];
    for (name, before, kind, had, ..) in &items {
        let path = src.join(name);
        if *kind == ACCESS {
            write(&path, "x")
        } else {
            fs::create_dir_all(&path).unwrap()
        }
        give_to(&path, group);
        if !chmod_special(&path, *before) || !give(&path, kind, had) {
            return;
        }
        assert_eq!(mode(&path), *before, "{name}");
    }
    let sources: Vec<_> = items.iter().map(|(name, ..)| src.join(name)).collect();
    let check = |into: &Path| {
        for (name, _, kind, _, copied, after, _) in &items {
            assert_eq!((attribute(&into.join(name), kind).as_ref(), mode(into.join(name))), (Some(copied), *after), "{name}");
        }
    };
    let p = run_on(without_group(group), copy(&sources, beta.clone()));
    check(&beta);
    let less = |into: &Path, name: &str| without_its_group(&src.join(name), &into.join(name), group);
    let lost: Vec<_> = items.iter().filter(|item| item.6).map(|(name, ..)| less(&beta, name)).collect();
    assert_eq!(p.errors, lost);

    let p = run_on(without_group(group), move_to(&sources, other.path().to_owned()));
    check(other.path());
    let (mut errors, mut moved) = (Vec::new(), Vec::new());
    for (name, before, kind, had, _, _, is_less) in &items {
        let path = src.join(name);
        if !is_less {
            assert!(!exists(&path), "{name}");
            moved.push((path, other.path().join(name)));
            continue;
        }
        errors.push(format!("{}: copied, but the original was kept: the copy lacks some of its metadata", path.display()));
        if before & 0o2000 != 0 {
            errors.push(format!("{}: copied without its setgid bit (Operation not permitted)", path.display()));
        }
        errors.push(less(other.path(), name));
        assert_eq!((attribute(&path, kind).as_ref(), mode(&path)), (Some(had), *before), "{name}");
    }
    assert_eq!((p.errors, p.moved), (errors, moved));
}

#[test]
fn a_list_in_an_unknown_form_is_narrowed_through_the_mode() {
    let Some(group) = second_group() else { return };
    let tree = tree();
    let (secret, beta) = (tree.path().join("secret"), tree.path().join("beta"));
    write(&secret, "x");
    give_to(&secret, group);
    chmod(&secret, 0o660);
    let unknown = [&3u32.to_le_bytes()[..], &access_list(0, [6, 6, 6, 6, 0])[4..]].concat();
    let (given, seen) = (unknown.clone(), Arc::new(Mutex::new(Vec::new())));
    let host = Host {
        list_attributes: Box::new(|_, buffer| {
            let names = b"system.posix_acl_access\0";
            if !buffer.is_empty() {
                buffer[..names.len()].copy_from_slice(names);
            }
            Ok(names.len())
        }),
        get_attribute: Box::new(move |_, _, buffer| {
            if !buffer.is_empty() {
                buffer[..given.len()].copy_from_slice(&given);
            }
            Ok(given.len())
        }),
        set_attribute: {
            let seen = Arc::clone(&seen);
            Box::new(move |_, _, value| {
                seen.lock().unwrap().push(value.to_vec());
                Ok(())
            })
        },
        ..without_group(group)
    };
    let p = run_on(host, copy(std::slice::from_ref(&secret), beta.clone()));
    assert_eq!(p.errors, [without_its_group(&secret, &beta.join("secret"), group)]);
    assert_eq!((seen.lock().unwrap().as_slice(), mode(beta.join("secret"))), (&[unknown][..], 0o600));
}

/// Some network disks say yes and do nothing.
#[test]
fn a_group_that_only_seems_to_change_did_not() {
    let Some(group) = second_group() else { return };
    let tree = tree();
    let (secret, beta) = (tree.path().join("secret"), tree.path().join("beta"));
    write(&secret, "x");
    give_to(&secret, group);
    chmod(&secret, 0o640);
    let p = run_on(
        Host { set_group: Box::new(|_, _| Ok(())), ..host(|_, _, _| {}) },
        copy(std::slice::from_ref(&secret), beta.clone()),
    );
    assert_eq!(p.errors, [without_its_group(&secret, &beta.join("secret"), group)]);
    assert_eq!(mode(beta.join("secret")), 0o600);
}

/// Another program can swap a file between the look at it and opening it.
#[test]
fn attributes_belong_to_the_file_that_was_looked_at() {
    let tree = tree();
    let place = sys::Place::find(&tree.path().join("notes.md")).unwrap();
    let stat = |name: &str| Stat::at(&place.folder, name).unwrap();
    let progress = Mutex::new(Progress::default());
    let job = Job::Delete { sources: Vec::new() };
    let (cancel, ended) = (Cancel::default(), Condvar::new());
    let shared = Shared { id: TaskId(0), job, stamps: Vec::new(), recorded: None, cancel, progress, ended };
    let run = Run::new(&shared, host(|_, _, _| {}), &|| {});
    let of =
        |now: Stat, name: &str| crate::fileops::copy::attributes_of(&run, place.folder.as_fd(), name.as_ref(), &now).map(|_| ());
    assert_eq!(of(stat("notes.md"), "notes.md"), Ok(()));
    assert_eq!(of(stat("notes.md"), "file2.txt"), Err(Errno::STALE));
    assert_eq!(of(stat("alpha"), "beta"), Err(Errno::STALE));
}

/// They are never copied, as they lend rights, so a move would lose them for good.
#[test]
fn a_move_says_that_file_capabilities_are_lost() {
    let tree = tree();
    let Some(other) = other_device(&tree) else { return };
    let source = tree.path().join("notes.md");
    let host = || {
        let real = Host::default().list_attributes;
        let list = move |file: BorrowedFd<'_>, buffer: &mut [u8]| {
            const NAME: &[u8] = b"security.capability\0";
            let of_folder = Stat::of(file)?.is_folder();
            let own = match real(file, buffer) {
                // As in the Nix sandbox.
                Err(Errno::OPNOTSUPP) => 0,
                other => other?,
            };
            if of_folder {
                return Ok(own);
            }
            if !buffer.is_empty() {
                buffer[own..own + NAME.len()].copy_from_slice(NAME);
            }
            Ok(own + NAME.len())
        };
        Host { list_attributes: Box::new(list), ..host(|_, _, _| {}) }
    };
    // A copy never had them.
    assert_eq!(run_on(host(), copy(std::slice::from_ref(&source), tree.path().join("beta"))).errors, [""; 0]);
    let p = run_on(host(), move_to(std::slice::from_ref(&source), other.path().to_owned()));
    let shown = source.display();
    let expected = [
        format!("{shown}: copied, but the original was kept: the copy lacks some of its metadata"),
        format!("{shown}: copied without its file capabilities (Operation not permitted)"),
    ];
    assert_eq!((p.errors, exists(&source)), (expected.to_vec(), true));
}
