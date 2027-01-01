//! `scout --service` on a dbus-daemon of its own, with its real windows and no display.
//! Nothing here knows the session bus.

mod common;

use std::collections::HashMap;
use std::io::{BufRead, BufReader, ErrorKind};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use common::{CTRL, Window, places, root};
use rune::{Env, Key, Mods, Runtime};
use scout_app::service::{self, Opening, Service};
use scout_app::window::SIZE;
use scout_core::fileops::{self, Job, Task, TaskState};
use scout_service::ServiceHandle;
use zbus::blocking::{Connection, connection::Builder};
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

const FILE_MANAGER: &str = "org.freedesktop.FileManager1";
const PORTAL: &str = "org.freedesktop.impl.portal.desktop.scout";
/// Only a broken build waits this long.
const LIMIT: Duration = Duration::from_secs(20);
const NEVER: Duration = Duration::from_secs(3600);

type Response = (u32, HashMap<String, OwnedValue>);

struct Daemon {
    process: Child,
    address: String,
    _folder: tempfile::TempDir,
}

impl Daemon {
    /// `None`, with the reason printed, where dbus-daemon isn't installed.
    fn new() -> Option<Self> {
        let folder = tempfile::tempdir().unwrap();
        let (config, socket) = (folder.path().join("bus.conf"), folder.path().join("bus"));
        let text = format!(
            "<busconfig><type>session</type><listen>unix:path={}</listen><policy context=\"default\">\
             <allow send_destination=\"*\"/><allow receive_sender=\"*\"/><allow own=\"*\"/><allow user=\"*\"/>\
             </policy></busconfig>",
            socket.display()
        );
        std::fs::write(&config, text).unwrap();
        let mut command = Command::new("dbus-daemon");
        command.arg("--config-file").arg(&config).args(["--nofork", "--print-address"]).stdout(Stdio::piped());
        let mut process = match command.spawn() {
            Err(e) if e.kind() == ErrorKind::NotFound => {
                eprintln!("skipped: no dbus-daemon in PATH");
                return None;
            }
            process => process.unwrap(),
        };
        let mut address = String::new();
        BufReader::new(process.stdout.take().unwrap()).read_line(&mut address).unwrap();
        let address = address.trim().to_owned();
        assert!(address.contains(socket.to_str().unwrap()), "not our own bus: {address}");
        Some(Self { process, address, _folder: folder })
    }

    fn client(&self) -> Connection {
        Builder::address(self.address.as_str()).unwrap().method_timeout(LIMIT).build().unwrap()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.process.kill().ok();
        self.process.wait().ok();
    }
}

/// The service with this test as its display.
struct Desktop {
    rt: Runtime<Service>,
    opened: Receiver<Opening>,
    status: Arc<AtomicU8>,
    service: Option<ServiceHandle>,
    client: Connection,
    root: tempfile::TempDir,
}

impl Desktop {
    fn new(daemon: &Daemon, idle: Duration) -> Self {
        let root = root();
        for file in ["a.md", "b.txt", "c.md"] {
            std::fs::write(root.path().join("home").join(file), file).unwrap();
        }
        let (open, opened) = channel();
        let (app, desk, status) = service::app(places(root.path()), Box::new(move |opening| open.send(opening).unwrap()));
        let rt = app.headless_runtime((1.0, 1.0), Env::default());
        let service = scout_service::start(desk, Some(&daemon.address), idle).unwrap();
        let desktop = Self { rt, opened, status, service: Some(service), client: daemon.client(), root };
        wait_until("the names are owned", || desktop.owned(FILE_MANAGER) && desktop.owned(PORTAL));
        desktop
    }

    fn owned(&self, name: &str) -> bool {
        let bus = "org.freedesktop.DBus";
        let reply = self.client.call_method(Some(bus), "/org/freedesktop/DBus", Some(bus), "NameHasOwner", &name);
        reply.unwrap().body().deserialize().unwrap()
    }

    /// The next window the service opens.
    fn window(&mut self) -> (Window, Shown) {
        let Opening { key, app, activation_token } = self.opening();
        (Window::of(tempfile::tempdir().unwrap(), app), Shown { key, activation_token })
    }

    fn opening(&mut self) -> Opening {
        let deadline = Instant::now() + LIMIT;
        loop {
            self.rt.frame(0.016);
            if let Ok(opening) = self.opened.try_recv() {
                return opening;
            }
            assert!(Instant::now() < deadline, "no window opened");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn dialog(&self, method: &'static str, handle: &str, title: &str) -> JoinHandle<zbus::Result<Response>> {
        let (client, handle, title) = (self.client.clone(), handle.to_owned(), title.to_owned());
        let folder = [self.root.path().join("home").as_os_str().as_encoded_bytes(), b"\0"].concat();
        std::thread::spawn(move || {
            let options = HashMap::from([("current_folder", Value::from(folder)), ("current_name", Value::from("a.md"))]);
            let body = (ObjectPath::try_from(handle).unwrap(), "app", "", title, options);
            let chooser = "org.freedesktop.impl.portal.FileChooser";
            client
                .call_method(Some(PORTAL), "/org/freedesktop/portal/desktop", Some(chooser), method, &body)?
                .body()
                .deserialize()
        })
    }

    fn withdraw(&self, handle: &str) {
        let request = "org.freedesktop.impl.portal.Request";
        self.client.call_method(Some(PORTAL), handle, Some(request), "Close", &()).unwrap();
    }

    fn show(&self, method: &str, items: &[&str]) {
        let uris: Vec<String> = items.iter().map(|item| format!("file://{}/home/{item}", self.root.path().display())).collect();
        let path = "/org/freedesktop/FileManager1";
        self.client.call_method(Some(FILE_MANAGER), path, Some(FILE_MANAGER), method, &(uris, "a-token")).unwrap();
    }

    fn uri(&self, name: &str) -> String {
        format!("file://{}/home/{name}", self.root.path().display())
    }

    fn quits(&mut self) -> bool {
        self.rt.frame(0.016);
        self.rt.take_shell_request() == Some(rune::Shell::Quit) || self.rt.quitted()
    }
}

struct Shown {
    key: String,
    activation_token: String,
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "gave up waiting: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn uris(response: &Response) -> Vec<String> {
    response.1["uris"].try_clone().unwrap().try_into().unwrap()
}

/// As the display does once a window asked to close.
fn close(mut window: Window) {
    window.rt.request_close();
}

#[test]
fn two_dialogs_at_once_get_their_own_answers() {
    let Some(daemon) = Daemon::new() else { return };
    let mut desktop = Desktop::new(&daemon, NEVER);
    let open = desktop.dialog("OpenFile", "/request/1", "Open one");
    let (mut first, first_opening) = desktop.window();
    let save = desktop.dialog("SaveFile", "/request/2", "Save one");
    let (mut second, second_opening) = desktop.window();
    assert_ne!(first_opening.key, second_opening.key);
    assert_eq!((first.rt.window_title(), second.rt.window_title()), (Some("Open one"), Some("Save one")));

    first.keys("j");
    second.ctrl('a');
    second.keys("new.md");
    second.press(Key::Enter, Mods::NONE);
    let answer = save.join().unwrap().unwrap();
    assert_eq!((answer.0, uris(&answer)), (0, vec![desktop.uri("new.md")]));
    close(second);
    assert_eq!(first.under_cursor(), "b.txt", "the other one goes on");
    first.press(Key::Enter, Mods::NONE);
    let answer = open.join().unwrap().unwrap();
    assert_eq!((answer.0, uris(&answer)), (0, vec![desktop.uri("b.txt")]));
    close(first);
    desktop.service.take().unwrap().stop();
}

#[test]
fn a_withdrawn_dialog_closes_even_with_a_question_open() {
    let Some(daemon) = Daemon::new() else { return };
    let mut desktop = Desktop::new(&daemon, NEVER);
    let save = desktop.dialog("SaveFile", "/request/1", "Save");
    let (mut window, _) = desktop.window();
    let other = desktop.dialog("OpenFile", "/request/2", "Stays");
    let (mut stays, _) = desktop.window();
    window.press(Key::Enter, Mods::NONE);
    assert!(window.shows("card", "Replace a.md?"));
    desktop.withdraw("/request/1");
    assert_eq!(save.join().unwrap().unwrap().0, 1);
    let deadline = Instant::now() + LIMIT;
    while window.rt.take_shell_request() != Some(rune::Shell::Close) {
        assert!(Instant::now() < deadline, "the window stays open");
        desktop.rt.frame(0.016);
        window.frame();
    }
    close(window);
    desktop.rt.frame(0.016);
    stays.settle();
    assert_eq!(stays.rt.take_shell_request(), None, "only the one withdrawn closes");
    stays.press(Key::Escape, Mods::NONE);
    assert_eq!(other.join().unwrap().unwrap().0, 1);
}

#[test]
fn a_request_withdrawn_before_its_window_opens_opens_none() {
    let Some(daemon) = Daemon::new() else { return };
    let mut desktop = Desktop::new(&daemon, Duration::from_millis(200));
    let open = desktop.dialog("OpenFile", "/request/1", "Gone");
    wait_until("the service has it", || {
        let peer = "org.freedesktop.DBus.Introspectable";
        let reply = desktop.client.call_method(Some(PORTAL), "/request", Some(peer), "Introspect", &()).unwrap();
        reply.body().deserialize::<String>().unwrap().contains("node name=\"1\"")
    });
    desktop.withdraw("/request/1");
    assert_eq!(open.join().unwrap().unwrap().0, 1);
    wait_until("it quits, idle", || desktop.quits());
    assert!(desktop.opened.try_recv().is_err(), "a window opened");
}

#[test]
fn a_window_that_cannot_open_answers_failed() {
    let Some(daemon) = Daemon::new() else { return };
    let mut desktop = Desktop::new(&daemon, NEVER);
    let open = desktop.dialog("OpenFile", "/request/1", "Nope");
    let opening = loop {
        desktop.rt.frame(0.016);
        if let Ok(opening) = desktop.opened.try_recv() {
            break opening;
        }
    };
    drop(opening);
    assert_eq!(open.join().unwrap().unwrap().0, 2);
}

#[test]
fn show_in_folder_selects_and_marks() {
    let Some(daemon) = Daemon::new() else { return };
    let mut desktop = Desktop::new(&daemon, NEVER);
    let home = desktop.root.path().join("home");
    desktop.show("ShowItems", &["b.txt"]);
    let (one, opening) = desktop.window();
    assert_eq!((one.under_cursor(), opening.activation_token.as_str()), ("b.txt".into(), "a-token"));
    assert_eq!((one.rt.window_title(), one.rt.state.marks.len()), (Some("scout — ~"), 0));
    assert!(one.rect("dialog-bar").is_none());

    desktop.show("ShowItems", &["b.txt", "c.md"]);
    let (mut two, _) = desktop.window();
    assert_eq!((two.under_cursor(), two.rt.state.marks.paths()), ("b.txt".into(), vec![home.join("b.txt"), home.join("c.md")]));
    two.press(Key::Enter, CTRL);
    assert_eq!(two.rt.take_shell_request(), None, "it is no dialog");

    desktop.show("ShowFolders", &[""]);
    let (folder, _) = desktop.window();
    assert_eq!((folder.rt.state.current.path.as_path(), folder.under_cursor().as_str()), (home.as_path(), "a.md"));

    desktop.show("ShowItemProperties", &["c.md"]);
    let (properties, _) = desktop.window();
    assert_eq!(properties.under_cursor(), "c.md");
    assert!(properties.rt.state.shelf.is_open() && !one.rt.state.shelf.is_open());
}

#[test]
fn show_in_folder_scrolls_to_the_file_however_early_the_listing_comes() {
    let Some(daemon) = Daemon::new() else { return };
    let mut desktop = Desktop::new(&daemon, NEVER);
    for i in 0..500 {
        std::fs::write(desktop.root.path().join(format!("home/{i:03}")), "").unwrap();
    }
    for (method, items) in [("ShowItems", vec!["250"]), ("ShowItems", vec!["250", "499"]), ("ShowItemProperties", vec!["250"])] {
        desktop.show(method, &items);
        let app = desktop.opening().app;
        let mut window = Window::listed_first(tempfile::tempdir().unwrap(), app, SIZE);
        window.frame();
        assert_eq!(window.under_cursor(), "250");
        let [_, top, _, height] = window.rect("current").unwrap();
        let (_, y) = window.row_at("250");
        assert!((top..top + height).contains(&y), "{method} {items:?}: the row is at {y}, the list at {top} and {height} high");
        close(window);
    }
}

#[test]
fn light_and_dark_reach_open_windows_and_new_ones() {
    let Some(daemon) = Daemon::new() else { return };
    let mut desktop = Desktop::new(&daemon, NEVER);
    desktop.show("ShowFolders", &[""]);
    let (mut first, _) = desktop.window();
    assert!(first.rt.state.look.palette().dark, "until the desktop says otherwise");
    desktop.rt.update(|service, _| service.set_system_dark(false));
    first.frame();
    assert!(!first.rt.state.look.palette().dark);
    desktop.show("ShowFolders", &[""]);
    let (mut second, _) = desktop.window();
    assert!(!second.rt.state.look.palette().dark);
    desktop.rt.update(|service, _| service.set_system_dark(true));
    first.frame();
    second.frame();
    assert!(first.rt.state.look.palette().dark && second.rt.state.look.palette().dark);
}

#[test]
fn it_retires_when_idle_and_not_while_a_window_is_open() {
    let Some(daemon) = Daemon::new() else { return };
    let mut desktop = Desktop::new(&daemon, Duration::from_millis(300));
    desktop.show("ShowFolders", &[""]);
    let (window, _) = desktop.window();
    let until = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < until {
        assert!(!desktop.quits(), "it left an open window behind");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(desktop.owned(PORTAL));
    close(window);
    wait_until("it quits", || desktop.quits());
    assert_eq!(desktop.status.load(Ordering::SeqCst), 0);
    assert!(!desktop.owned(PORTAL) && !desktop.owned(FILE_MANAGER));
    desktop.service.take().unwrap().stop();
}

#[test]
fn a_bus_that_goes_away_closes_the_dialogs_and_ends_with_an_error() {
    let Some(daemon) = Daemon::new() else { return };
    let mut desktop = Desktop::new(&daemon, NEVER);
    let lost = desktop.dialog("OpenFile", "/request/1", "Lost");
    let (mut dialog, _) = desktop.window();
    desktop.show("ShowFolders", &[""]);
    let (shown, _) = desktop.window();
    drop(daemon);
    assert!(lost.join().unwrap().is_err());
    let deadline = Instant::now() + LIMIT;
    while dialog.rt.take_shell_request() != Some(rune::Shell::Close) {
        assert!(Instant::now() < deadline, "the dialog stays open");
        desktop.rt.frame(0.016);
        dialog.frame();
        std::thread::sleep(Duration::from_millis(2));
    }
    close(dialog);
    assert!(!desktop.quits(), "a window the user works in is no dialog, and stays");
    close(shown);
    wait_until("it quits", || desktop.quits());
    assert_eq!(desktop.status.load(Ordering::SeqCst), 1);
}

#[test]
fn without_a_bus_it_ends_with_an_error() {
    let root = root();
    let (app, desk, status) = service::app(places(root.path()), Box::new(|_| panic!("a window opened")));
    let mut rt = app.headless_runtime((1.0, 1.0), Env::default());
    let address = format!("unix:path={}", Path::new(root.path()).join("no-bus").display());
    let service = scout_service::start(desk, Some(&address), NEVER).unwrap();
    wait_until("it quits", || {
        rt.frame(0.016);
        rt.take_shell_request() == Some(rune::Shell::Quit) || rt.quitted()
    });
    assert_eq!(status.load(Ordering::SeqCst), 1);
    service.stop();
}

/// A file task that goes on after it was cancelled, as on a dead network mount, until the sender is dropped.
fn stuck(window: &mut Window) -> (Task, Sender<()>) {
    let (release, held) = channel::<()>();
    let (began, begun) = channel();
    let held = std::sync::Mutex::new(held);
    let sources = vec![window.path("nothing")];
    let task = Task::start(Job::Delete { sources }, move || {
        began.send(()).ok();
        held.lock().unwrap().recv().ok();
    });
    begun.recv_timeout(LIMIT).unwrap();
    assert_eq!(task.progress().state, TaskState::Running);
    window.rt.state.files.tasks.push(task.clone());
    (task, release)
}

#[test]
fn closing_waits_for_no_file_task_but_the_service_does() {
    let Some(daemon) = Daemon::new() else { return };
    let mut desktop = Desktop::new(&daemon, Duration::from_millis(200));
    let open = desktop.dialog("OpenFile", "/request/1", "Busy");
    let (mut window, _) = desktop.window();
    let (_task, release) = stuck(&mut window);
    let closing = Instant::now();
    close(window);
    assert!(closing.elapsed() < Duration::from_secs(2), "every window of the service stood still");
    assert_eq!(open.join().unwrap().unwrap().0, 1);
    let until = Instant::now() + Duration::from_secs(1);
    while Instant::now() < until {
        assert!(!desktop.quits(), "it left a task behind");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!fileops::wait_for_all(Duration::from_millis(50)), "the end of the program waits too");
    drop(release);
    assert!(fileops::wait_for_all(LIMIT));
    wait_until("it quits", || desktop.quits());
}

#[test]
fn other_windows_wait_for_their_tasks() {
    let mut window = Window::open(root(), "home");
    let (task, release) = stuck(&mut window);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        drop(release);
    });
    let closing = Instant::now();
    close(window);
    assert!(closing.elapsed() >= Duration::from_millis(300), "the process would end with the task still running");
    assert_ne!(task.progress().state, TaskState::Running);
}

#[test]
fn a_program_that_still_runs_keeps_the_service() {
    let Some(daemon) = Daemon::new() else { return };
    let mut desktop = Desktop::new(&daemon, Duration::from_millis(200));
    let go = desktop.root.path().join("go");
    let wait = format!("while [ ! -e '{}' ]; do sleep 0.05; done", go.display());
    scout_core::launcher::run(&"sh".into(), &["-c".into(), wait.into()], desktop.root.path(), |_| {});
    let until = Instant::now() + Duration::from_secs(1);
    while Instant::now() < until {
        assert!(!desktop.quits());
        std::thread::sleep(Duration::from_millis(5));
    }
    std::fs::write(go, "").unwrap();
    wait_until("it quits", || desktop.quits());
}
