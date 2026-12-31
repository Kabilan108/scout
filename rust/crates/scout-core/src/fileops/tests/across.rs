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

/// An access list: the owner, one user, the group, the most that any of these may do, and everybody else.
fn access_list(user: u32, [owner, one, group, mask, others]: [u16; 5]) -> Vec<u8> {
    const NOBODY: u32 = u32::MAX;
    let entries = [(0x01, owner, NOBODY), (0x02, one, user), (0x04, group, NOBODY), (0x10, mask, NOBODY), (0x20, others, NOBODY)];
    let mut bytes = 2u32.to_le_bytes().to_vec();
    for (tag, rights, id) in entries {
        bytes.extend([u16::to_le_bytes(tag), rights.to_le_bytes()].concat());
        bytes.extend(id.to_le_bytes());
    }
    bytes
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
    // The copy gets the user's own group, so another one can't stay.
    let own = rustix::process::getegid();
    let foreign = from.join("foreign");
    let group = rustix::process::getgroups().unwrap().into_iter().find(|group| *group != own);
    if let Some(group) = group {
        write(&foreign, "x");
        std::os::unix::fs::chown(&foreign, None, Some(group.as_raw())).unwrap();
        assert!(chmod_special(&foreign, 0o2755));
        sources.push(foreign.clone());
    } else {
        skipped!("no second group for a bit that can't stay");
    }
    let p = run(move_to(&sources, into.to_owned()));
    assert_eq!([mode(into.join("suid")), mode(into.join("sgid"))], [0o4755, 0o2755]);
    assert!(!exists(&sources[0]) && !exists(&sources[1]));
    if group.is_some() {
        let foreign = foreign.display();
        let expected = [
            format!("{foreign}: copied, but the original was kept: the copy lacks some of its metadata"),
            format!("{foreign}: copied without its setgid bit (Operation not permitted)"),
        ];
        assert_eq!(p.errors, expected);
        assert_eq!((mode(from.join("foreign")), mode(into.join("foreign"))), (0o2755, 0o755));
    } else {
        assert_eq!(p.errors, [""; 0]);
    }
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
    let changes: [(&str, Change); 3] = [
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
        return assert_eq!(names(other.path().join("pkg/deep")), ["one", "two"]);
    }
    let tree = tree();
    let bare = tree.path().join("bare");
    fs::create_dir(&bare).unwrap();
    with_mounts("across::moves_from_a_disk_without_birth_times_are_complete", tree.path(), &[(Mount::Bare, &bare)]);
}
