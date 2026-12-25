//! Moves to another file system: what goes along, what stays, and when the source is removed.

use std::sync::atomic::AtomicUsize;

use rustix::fs::{FileType, XattrFlags, getxattr, setxattr};

use super::faults::{Mount, child_root, with_mounts};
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
    assert_eq!(p.errors, errors("copied, but the original was kept, because the copy could not be written to the disk"));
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
    let calls = calls.load(Ordering::Relaxed);
    assert!((8..=20).contains(&calls), "{calls}");

    // Sources that depend on each other are still taken one after the other.
    write(other.path().join("pkg/inner"), "x");
    let pkg = other.path().join("pkg");
    let p = run(move_to(&[pkg.clone(), pkg.join("inner"), pkg.clone()], beta.clone()));
    assert_eq!(p.moved, [(pkg.clone(), beta.join("pkg"))]);
    assert_eq!(p.errors.len(), 2);
    let (there, further) = (tree.path().join("there"), other.path().join("further"));
    let p = run(Job::Restore {
        moves: vec![(beta.join("pkg"), pkg.clone()), (pkg.clone(), there.clone()), (there, further.clone())],
    });
    assert_eq!((p.state, p.errors), (TaskState::Done, vec![]));
    assert_eq!(read(further.join("inner")), "x");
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
        for (name, mode) in [("open", 0o666), ("group", 0o664), ("suid", 0o4755), ("sgid", 0o2755), ("private", 0o600)] {
            write(pkg.join(name), "x");
            chmod(pkg.join(name), mode);
        }
        for name in ["tagged", "shared/file"] {
            write(pkg.join(name), "x");
        }
        let set = |name: &str, attribute: &str, value: &[u8]| setxattr(pkg.join(name), attribute, value, XattrFlags::empty());
        let (list, default) = (access_list(65534, [6, 4, 0, 4, 0]), access_list(65534, [7, 5, 5, 5, 0]));
        let supported = set("tagged", "user.scout.test", b"keep\0me")
            .and_then(|()| set("shared", "user.scout.test", b"folder"))
            .and_then(|()| set("tagged", ACCESS, &list))
            .and_then(|()| set("shared", DEFAULT, &default));
        chmod(pkg.join("shared"), 0o2775);
        for job in [copy(std::slice::from_ref(&pkg), to.join("copied")), move_to(std::slice::from_ref(&pkg), to.join("moved"))] {
            let (Job::Copy { into, .. } | Job::Move { into, .. }) = &job else { unreachable!() };
            let into = into.clone();
            fs::create_dir(&into).unwrap();
            assert_eq!(run(job).errors, [""; 0]);
            let mode = |name: &str| into.join("pkg").join(name).metadata().unwrap().mode() & 0o7777;
            // Nothing is lost to the umask, and no copy runs as its owner.
            let modes = ["open", "group", "suid", "sgid", "private", "shared"].map(mode);
            assert_eq!(modes, [0o666, 0o664, 0o755, 0o755, 0o600, 0o2775]);
            if let Err(error) = supported {
                println!("skipped attributes and access lists on {}: {error}", from.display());
                continue;
            }
            let copied = |name: &str, key: &str| attribute(&into.join("pkg").join(name), key);
            assert_eq!(copied("tagged", "user.scout.test").unwrap(), b"keep\0me");
            assert_eq!(copied("shared", "user.scout.test").unwrap(), b"folder");
            assert_eq!(copied("tagged", ACCESS), Some(list.clone()));
            assert_eq!(copied("shared", DEFAULT), Some(default.clone()));
            // The default list is for what is made there later.
            assert_eq!(copied("shared/file", ACCESS), None);
        }
    }
}

#[test]
fn losing_an_access_list_gives_nobody_more_rights() {
    // For the third one, the child process has no such user.
    let names = ["plain", "listed", "foreign"];
    if let Some(root) = child_root() {
        for (into, expected) in [("bare", [0o660, 0o600, 0o600]), ("near", [0o660, 0o660, 0o600])] {
            let p = run(copy(&names.map(|name| root.join(name)), root.join(into)));
            assert_eq!((p.state, p.errors), (TaskState::Done, vec![]));
            let modes = p.created.iter().map(|copy| copy.metadata().unwrap().mode() & 0o777).collect::<Vec<_>>();
            assert_eq!(modes, expected, "{into}");
        }
        return;
    }
    let tree = tree();
    let base = tree.path();
    for (name, user) in names.into_iter().zip([None, Some(rustix::process::getuid().as_raw()), Some(65534)]) {
        write(base.join(name), "x");
        chmod(base.join(name), 0o660);
        // The user may read and write, and the group may do nothing, although the mode looks as if it could.
        let list = user.map(|user| access_list(user, [6, 6, 0, 6, 0]));
        if let Some(Err(error)) = list.map(|list| setxattr(base.join(name), ACCESS, &list, XattrFlags::empty())) {
            return println!("skipped: no access lists here: {error}");
        }
        assert_eq!(base.join(name).metadata().unwrap().mode() & 0o777, 0o660);
    }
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
