//! Launches seen by a filter. Nothing here starts a program.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use scout_core::desktop::DesktopApp;
use scout_core::launcher::{self, Launch};

/// The filter belongs to the whole process, so one test at a time.
fn alone() -> MutexGuard<'static, ()> {
    static ALONE: Mutex<()> = Mutex::new(());
    ALONE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn watch() -> Arc<Mutex<Vec<Launch>>> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    launcher::set_filter(move |launch| {
        log.lock().unwrap().push(launch.clone());
        false
    });
    seen
}

#[test]
fn the_filter_sees_and_stops_every_launch() {
    let _alone = alone();
    let seen = watch();
    let program = OsString::from("scout-no-such-program");
    launcher::start_detached(&program, &["a b".into()], Path::new("/t"), Some("t1")).unwrap();
    launcher::open_url(Path::new(OsStr::from_bytes(b"/t/caf\xe9 #1")), Some("t2")).unwrap();
    launcher::run(&program, &[], Path::new("/r"), |_| panic!("it must not run"));
    assert_eq!(launcher::running_count(), 0);
    let app = DesktopApp { exec: "viewer %f".into(), ..DesktopApp::default() };
    app.launch(&["/a".into(), "/b".into()], Path::new("/f"), Some("t3")).unwrap();
    let launch = |program: &str, arguments: &[&str], folder: &str, token: Option<&str>| Launch {
        program: program.into(),
        arguments: arguments.iter().map(OsString::from).collect(),
        folder: PathBuf::from(folder),
        activation_token: token.map(str::to_owned),
        // The third is the only one `run` starts.
        awaited: folder == "/r",
    };
    let expected = [
        launch("scout-no-such-program", &["a b"], "/t", Some("t1")),
        launch("open-url", &["file:///t/caf%E9%20%231"], "", Some("t2")),
        launch("scout-no-such-program", &[], "/r", None),
        launch("viewer", &["/a"], "/f", Some("t3")),
        launch("viewer", &["/b"], "/f", Some("t3")),
    ];
    assert_eq!(*seen.lock().unwrap(), expected);
}

#[test]
fn an_app_that_cannot_start_is_named() {
    let _alone = alone();
    launcher::set_filter(|launch| launch.program == "scout-no-such-program");
    let app = |exec: &str| DesktopApp { exec: exec.into(), ..DesktopApp::default() };
    let launch = |exec: &str| app(exec).launch(&[], Path::new("/"), None);
    assert_eq!(launch("scout-no-such-program %f"), Err("could not start scout-no-such-program".into()));
    assert_eq!(launch(""), Ok(()));
}

#[test]
fn a_filter_may_launch_and_replace_itself() {
    let _alone = alone();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    launcher::set_filter(move |launch| {
        count.fetch_add(1, Ordering::SeqCst);
        if launch.program == "outer" {
            launcher::start_detached(&"inner".into(), &[], Path::new(""), None).unwrap();
            watch();
        }
        false
    });
    launcher::start_detached(&"outer".into(), &[], Path::new(""), None).unwrap();
    launcher::start_detached(&"after".into(), &[], Path::new(""), None).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn a_panicking_filter_breaks_nothing_for_others() {
    let _alone = alone();
    launcher::set_filter(|_| panic!("expected by this test"));
    let start = || launcher::start_detached(&"x".into(), &[], Path::new(""), None);
    assert!(std::thread::spawn(start).join().is_err());
    let seen = watch();
    start().unwrap();
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[test]
fn filters_and_launches_mix_across_threads() {
    let _alone = alone();
    let seen = Arc::new(AtomicUsize::new(0));
    let install = || {
        let seen = seen.clone();
        launcher::set_filter(move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
            false
        });
    };
    install();
    std::thread::scope(|scope| {
        scope.spawn(|| (0..500).for_each(|_| install()));
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..500 {
                    launcher::start_detached(&"x".into(), &[], Path::new(""), None).unwrap();
                    launcher::run(&"x".into(), &[], Path::new(""), |_| panic!("it must not run"));
                }
            });
        }
    });
    assert_eq!(seen.load(Ordering::SeqCst), 4 * 500 * 2);
}
