//! The service on a dbus-daemon of its own. Nothing here knows the session bus.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, ErrorKind};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use scout_core::chooser::{ChooserMode, ChooserRequest, ChooserResult, FilterRule};
use scout_core::logging::Level;
use scout_service::{Reply, ServiceHandle, Show, Windows, start};
use zbus::blocking::{Connection, connection::Builder};
use zbus::fdo::{RequestNameFlags, RequestNameReply};
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

const FILE_MANAGER: &str = "org.freedesktop.FileManager1";
const PORTAL: &str = "org.freedesktop.impl.portal.desktop.scout";
const FILE_MANAGER_PATH: &str = "/org/freedesktop/FileManager1";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const CHOOSER: &str = "org.freedesktop.impl.portal.FileChooser";
const REQUEST: &str = "org.freedesktop.impl.portal.Request";
/// Only a broken build waits this long.
const LIMIT: Duration = Duration::from_secs(15);
const NEVER: Duration = Duration::from_secs(3600);

type Response = (u32, HashMap<String, OwnedValue>);

struct Daemon {
    process: Child,
    address: String,
    folder: tempfile::TempDir,
}

impl Daemon {
    /// `None`, with the reason printed, where dbus-daemon isn't installed.
    fn new() -> Option<Self> {
        let folder = tempfile::tempdir().unwrap();
        let config = folder.path().join("bus.conf");
        let socket = folder.path().join("bus");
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
        Some(Self { process, address, folder })
    }

    fn client(&self) -> Client {
        Client(Builder::address(self.address.as_str()).unwrap().method_timeout(LIMIT).build().unwrap())
    }

    fn start(&self, windows: Fake, seen: &Seen, idle: Duration) -> ServiceHandle {
        let service = start(windows, Some(&self.address), idle).unwrap();
        assert_eq!(seen.started.recv_timeout(LIMIT), Ok(Ok(())));
        service
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.process.kill().ok();
        self.process.wait().ok();
    }
}

#[derive(Clone)]
struct Client(Connection);

impl Client {
    fn dialog(&self, to: &str, method: &'static str, handle: &str, title: &str) -> JoinHandle<zbus::Result<Response>> {
        let (client, to, handle, title) = (self.0.clone(), to.to_owned(), handle.to_owned(), title.to_owned());
        std::thread::spawn(move || {
            let options = HashMap::from([("current_folder", Value::from(b"/\0".to_vec()))]);
            let body = (ObjectPath::try_from(handle).unwrap(), "app", "wayland:parent", title, options);
            client.call_method(Some(to), PORTAL_PATH, Some(CHOOSER), method, &body)?.body().deserialize()
        })
    }

    /// Returns once the bus has passed the call on, so the service is sure to find it.
    fn send_dialog(&self, to: &str, title: &str) {
        let options = HashMap::<&str, Value<'_>>::new();
        let body = (ObjectPath::try_from("/late").unwrap(), "app", "", title, options);
        let call = zbus::Message::method_call(PORTAL_PATH, "OpenFile")
            .and_then(|m| m.destination(to))
            .and_then(|m| m.interface(CHOOSER))
            .and_then(|m| m.build(&body))
            .unwrap();
        self.0.send(&call).unwrap();
        self.owner(PORTAL);
    }

    fn close(&self, handle: &str) -> zbus::Result<()> {
        self.0.call_method(Some(PORTAL), handle, Some(REQUEST), "Close", &()).map(drop)
    }

    fn show(&self, method: &str, uris: &[&str]) -> zbus::Result<()> {
        let body = (uris, "token");
        self.0.call_method(Some(FILE_MANAGER), FILE_MANAGER_PATH, Some(FILE_MANAGER), method, &body).map(drop)
    }

    fn owner(&self, name: &str) -> Option<String> {
        let bus = "org.freedesktop.DBus";
        let reply = self.0.call_method(Some(bus), "/org/freedesktop/DBus", Some(bus), "GetNameOwner", &name);
        reply.ok().map(|r| r.body().deserialize().unwrap())
    }

    fn take(&self, name: &'static str) -> RequestNameReply {
        self.0.request_name_with_flags(name, RequestNameFlags::ReplaceExisting | RequestNameFlags::DoNotQueue).unwrap()
    }
}

type Look = Box<dyn FnMut() -> bool + Send>;

struct Fake {
    started: Sender<Result<(), String>>,
    chosen: Sender<(u64, ChooserRequest, Reply)>,
    withdrawn: Sender<u64>,
    shown: Sender<Show>,
    quits: Sender<u8>,
    look: Mutex<Look>,
}

struct Seen {
    started: Receiver<Result<(), String>>,
    chosen: Receiver<(u64, ChooserRequest, Reply)>,
    withdrawn: Receiver<u64>,
    shown: Receiver<Show>,
    quits: Receiver<u8>,
}

fn fake(look: impl FnMut() -> bool + Send + 'static) -> (Fake, Seen) {
    let (started, started_seen) = channel();
    let (chosen, chosen_seen) = channel();
    let (withdrawn, withdrawn_seen) = channel();
    let (shown, shown_seen) = channel();
    let (quits, quits_seen) = channel();
    let look = Mutex::new(Box::new(look) as Look);
    let seen =
        Seen { started: started_seen, chosen: chosen_seen, withdrawn: withdrawn_seen, shown: shown_seen, quits: quits_seen };
    (Fake { started, chosen, withdrawn, shown, quits, look }, seen)
}

impl Windows for Fake {
    fn started(&self, outcome: Result<(), String>) {
        self.started.send(outcome).ok();
    }
    fn choose(&self, id: u64, request: ChooserRequest, reply: Reply) {
        self.chosen.send((id, request, reply)).ok();
    }
    fn withdraw(&self, id: u64) {
        self.withdrawn.send(id).ok();
    }
    fn show(&self, show: Show) {
        self.shown.send(show).ok();
    }
    fn is_idle(&self) -> bool {
        (self.look.lock().unwrap())()
    }
    fn quit(&self, status: u8) {
        self.quits.send(status).ok();
    }
    fn log(&self, level: Level, text: &str) {
        eprintln!("{level:?}: {text}");
    }
}

impl Seen {
    fn dialog(&self, title: &str) -> (u64, ChooserRequest, Reply) {
        let dialog = self.chosen.recv_timeout(LIMIT).expect("a dialog");
        assert_eq!(dialog.1.title, title);
        dialog
    }
}

fn picked(path: &str) -> ChooserResult {
    ChooserResult { paths: vec![path.into()], ..ChooserResult::default() }
}

fn uris(response: &Response) -> Vec<String> {
    response.1["uris"].try_clone().unwrap().try_into().unwrap()
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "gave up waiting: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn dialogs_answered_in_reverse_order() {
    let Some(daemon) = Daemon::new() else { return };
    let (windows, seen) = fake(|| true);
    let service = daemon.start(windows, &seen, NEVER);
    let client = daemon.client();

    let first = client.dialog(PORTAL, "OpenFile", "/request/1", "first");
    let (first_id, request, first_reply) = seen.dialog("first");
    assert_eq!(request.mode, ChooserMode::Open);
    assert_eq!(request.current_folder, Path::new("/"));
    assert_eq!(request.parent_window, "wayland:parent");
    let second = client.dialog(PORTAL, "SaveFile", "/request/2", "second");
    let (second_id, request, second_reply) = seen.dialog("second");
    assert_eq!(request.mode, ChooserMode::Save);
    assert_ne!(first_id, second_id);

    second_reply.accept(picked("/b"));
    let response = second.join().unwrap().unwrap();
    assert_eq!((response.0, uris(&response)), (0, vec!["file:///b".into()]));
    assert!(!response.1.contains_key("writable"));
    assert!(!first.is_finished(), "one answer must not finish the other call");

    first_reply.accept(picked("/a"));
    let response = first.join().unwrap().unwrap();
    assert_eq!((response.0, uris(&response)), (0, vec!["file:///a".into()]));
    assert!(response.1.contains_key("writable"));

    let third = client.dialog(PORTAL, "SaveFiles", "/request/3", "third");
    let (_, request, reply) = seen.dialog("third");
    assert_eq!(request.mode, ChooserMode::SaveFiles);
    reply.accept(ChooserResult::default());
    assert_eq!(third.join().unwrap().unwrap().0, 0);
    service.stop();
}

#[test]
fn cancelled_withdrawn_and_dropped_dialogs() {
    let Some(daemon) = Daemon::new() else { return };
    let (windows, seen) = fake(|| true);
    let service = daemon.start(windows, &seen, NEVER);
    let client = daemon.client();

    let call = client.dialog(PORTAL, "OpenFile", "/request/1", "cancelled");
    seen.dialog("cancelled").2.cancel();
    assert_eq!(call.join().unwrap().unwrap(), (1, HashMap::new()));

    let call = client.dialog(PORTAL, "OpenFile", "/request/2", "withdrawn");
    let (id, _, reply) = seen.dialog("withdrawn");
    client.close("/request/2").unwrap();
    assert!(client.close("/request/2").is_err(), "a withdrawn request is gone at once");
    assert_eq!(seen.withdrawn.recv_timeout(LIMIT), Ok(id));
    reply.accept(picked("/too/late"));
    assert_eq!(call.join().unwrap().unwrap(), (1, HashMap::new()));

    let call = client.dialog(PORTAL, "OpenFile", "/request/3", "dropped");
    drop(seen.dialog("dropped"));
    assert_eq!(call.join().unwrap().unwrap(), (2, HashMap::new()));
    assert!(seen.withdrawn.try_recv().is_err());
    service.stop();
}

#[test]
fn a_handle_in_use_is_refused() {
    let Some(daemon) = Daemon::new() else { return };
    let (windows, seen) = fake(|| true);
    let service = daemon.start(windows, &seen, NEVER);
    let client = daemon.client();
    let call = client.dialog(PORTAL, "OpenFile", "/request/1", "first");
    let (_, _, reply) = seen.dialog("first");
    for handle in ["/request/1", PORTAL_PATH, FILE_MANAGER_PATH] {
        let error = client.dialog(PORTAL, "OpenFile", handle, "second").join().unwrap().unwrap_err();
        assert!(error.to_string().contains("InvalidArgs"), "{handle}: {error}");
    }
    assert!(seen.chosen.try_recv().is_err());
    reply.cancel();
    assert_eq!(call.join().unwrap().unwrap().0, 1);
    let call = client.dialog(PORTAL, "OpenFile", "/request/1", "again");
    seen.dialog("again").2.cancel();
    assert_eq!(call.join().unwrap().unwrap().0, 1);
    service.stop();
}

#[test]
fn options_and_results_on_the_wire() {
    type Filter = (&'static str, Vec<(u32, &'static str)>);
    let Some(daemon) = Daemon::new() else { return };
    let (windows, seen) = fake(|| true);
    let service = daemon.start(windows, &seen, NEVER);
    let client = daemon.client();
    let call = |method: &'static str, options: HashMap<&'static str, Value<'static>>| {
        let client = client.0.clone();
        std::thread::spawn(move || {
            let body = (ObjectPath::try_from("/request/1").unwrap(), "app", "", method, options);
            let reply = client.call_method(Some(PORTAL), PORTAL_PATH, Some(CHOOSER), method, &body)?;
            assert_eq!(reply.body().signature().to_string_no_parens(), "ua{sv}");
            reply.body().deserialize::<Response>()
        })
    };

    let filters: Vec<Filter> = vec![("Images", vec![(1, "image/*"), (0, "*.xcf")]), ("Text", vec![(0, "*.txt")])];
    let options = HashMap::from([
        ("multiple", Value::from(true)),
        ("accept_label", Value::from("_Upload")),
        ("filters", Value::from(filters.clone())),
        ("current_filter", Value::from(filters[1].clone())),
        (
            "choices",
            Value::from(vec![("encoding", "Encoding", vec![("utf8", "UTF-8")], "utf8"), ("ro", "Read only", vec![], "true")]),
        ),
    ]);
    let opened = call("OpenFile", options);
    let (_, request, reply) = seen.dialog("OpenFile");
    assert!(request.multiple);
    assert_eq!(request.accept_label, "_Upload");
    assert_eq!(request.current_filter, Some(1));
    let rules = [FilterRule::Mime("image/*".into()), FilterRule::Glob("*.xcf".into())];
    assert_eq!((request.filters[0].name.as_str(), request.filters[0].rules.as_slice()), ("Images", &rules[..]));
    assert_eq!(request.choices[0].options, [("utf8".into(), "UTF-8".into())]);
    assert_eq!((request.choices[1].label.as_str(), request.choices[1].selected.as_str()), ("Read only", "true"));
    let odd = PathBuf::from(OsString::from_vec(b"/a b/\xff".to_vec()));
    let choices = vec![("encoding".into(), "utf8".into()), ("ro".into(), "false".into())];
    reply.accept(ChooserResult { paths: vec!["/a".into(), odd], filter: Some(0), choices });
    let response = opened.join().unwrap().unwrap();
    assert_eq!((response.0, uris(&response)), (0, vec!["file:///a".into(), "file:///a%20b/%FF".into()]));
    assert_eq!(*response.1["current_filter"], Value::from(filters[0].clone()));
    assert_eq!(response.1["current_filter"].value_signature().to_string(), "(sa(us))");
    assert_eq!(*response.1["choices"], Value::from(vec![("encoding", "utf8"), ("ro", "false")]));
    assert_eq!(response.1["choices"].value_signature().to_string(), "a(ss)");

    let files = |names: &[&[u8]]| HashMap::from([("files", Value::from(names.iter().map(|n| n.to_vec()).collect::<Vec<_>>()))]);
    let saved = call("SaveFiles", files(&[b"a.txt\0", b"caf\xe9\0"]));
    let (_, request, reply) = seen.dialog("SaveFiles");
    assert_eq!(request.files, [OsString::from("a.txt"), OsString::from_vec(b"caf\xe9".to_vec())]);
    reply.cancel();
    assert_eq!(saved.join().unwrap().unwrap().0, 1);
    let error = call("SaveFiles", files(&[b"a.txt\0", b"..\0"])).join().unwrap().unwrap_err();
    assert!(error.to_string().contains("InvalidArgs"), "{error}");

    let properties = Some("org.freedesktop.DBus.Properties");
    for (path, interface) in [(PORTAL_PATH, CHOOSER), (FILE_MANAGER_PATH, FILE_MANAGER)] {
        let reply = client.0.call_method(Some(PORTAL), path, properties, "GetAll", &interface).unwrap();
        assert!(reply.body().deserialize::<HashMap<String, OwnedValue>>().unwrap().is_empty());
    }
    service.stop();
}

/// The service asks `is_idle` just before each step towards leaving. The test makes its calls
/// from inside that question, then holds it until the step is due: the calls always land between
/// the decision and the step.
#[test]
fn calls_that_arrive_while_retiring_are_answered() {
    let Some(daemon) = Daemon::new() else { return };
    let client = daemon.client();
    let late = client.clone();
    let idle = Duration::from_millis(100);
    let mut service_name = None;
    let mut calls_made = 0;
    let (windows, seen) = fake(move || {
        let owner = late.owner(PORTAL);
        match (calls_made, owner) {
            (0, Some(owner)) => {
                late.send_dialog(PORTAL, "before the names go");
                service_name = Some(owner);
                calls_made = 1;
                std::thread::sleep(idle);
            }
            (1, None) => {
                late.send_dialog(service_name.as_deref().unwrap(), "after the names went");
                calls_made = 2;
                std::thread::sleep(idle / 10);
            }
            _ => {}
        }
        true
    });
    let replies = zbus::blocking::MessageIterator::from(&client.0);
    let service = daemon.start(windows, &seen, idle);

    let (_, _, reply) = seen.dialog("before the names go");
    wait_until("the names are released", || client.owner(PORTAL).is_none() && client.owner(FILE_MANAGER).is_none());
    assert!(seen.quits.try_recv().is_err(), "it must not leave with a dialog open");
    reply.accept(picked("/one"));
    let (_, _, reply) = seen.dialog("after the names went");
    assert!(seen.quits.try_recv().is_err(), "it must not leave with a dialog open");
    reply.accept(picked("/two"));

    assert_eq!(seen.quits.recv_timeout(LIMIT), Ok(0));
    let answers: Vec<String> = replies
        .filter_map(|m| m.unwrap().body().deserialize::<Response>().ok())
        .take(2)
        .flat_map(|response| uris(&response))
        .collect();
    assert_eq!(answers, ["file:///one", "file:///two"]);
    service.stop();
}

#[test]
fn it_stays_while_something_is_open_and_leaves_when_idle() {
    let Some(daemon) = Daemon::new() else { return };
    let busy_looks = Arc::new(Mutex::new(0));
    let looks = busy_looks.clone();
    let (windows, seen) = fake(move || {
        let mut looks = looks.lock().unwrap();
        *looks += 1;
        *looks > 30
    });
    // Thirty looks take three times the idle time.
    let service = daemon.start(windows, &seen, Duration::from_millis(50));
    assert_eq!(seen.quits.recv_timeout(LIMIT), Ok(0));
    assert!(*busy_looks.lock().unwrap() > 30);
    let client = daemon.client();
    assert_eq!((client.owner(PORTAL), client.owner(FILE_MANAGER)), (None, None));
    service.stop();
}

#[test]
fn names_owned_by_other_programs() {
    let Some(daemon) = Daemon::new() else { return };
    let other = daemon.client();

    assert_eq!(other.take(FILE_MANAGER), RequestNameReply::PrimaryOwner);
    let (windows, seen) = fake(|| true);
    let service = daemon.start(windows, &seen, NEVER);
    let call = other.dialog(PORTAL, "OpenFile", "/request/1", "portal only");
    seen.dialog("portal only").2.cancel();
    assert_eq!(call.join().unwrap().unwrap().0, 1);
    let owner = other.owner(PORTAL).unwrap();
    let direct = other.0.call_method(Some(owner), FILE_MANAGER_PATH, Some(FILE_MANAGER), "ShowItems", &(vec!["/a"], ""));
    assert!(direct.is_err(), "the Qt service doesn't answer for a name it never had");
    service.stop();

    assert_eq!(other.take(PORTAL), RequestNameReply::PrimaryOwner);
    let (windows, seen) = fake(|| true);
    let service = start(windows, Some(&daemon.address), NEVER).unwrap();
    let error = seen.started.recv_timeout(LIMIT).unwrap().expect_err("neither name is free");
    assert!(error.contains(FILE_MANAGER) && error.contains(PORTAL), "{error}");
    drop(service);
    assert!(seen.quits.try_recv().is_err());

    assert!(other.0.release_name(FILE_MANAGER).unwrap());
    let (windows, seen) = fake(|| true);
    let service = daemon.start(windows, &seen, NEVER);
    daemon.client().show("ShowFolders", &["/"]).unwrap();
    assert_eq!(seen.shown.recv_timeout(LIMIT).unwrap().folder, Path::new("/"));
    service.stop();
}

#[test]
fn no_bus_at_all() {
    let folder = tempfile::tempdir().unwrap();
    let nowhere = format!("unix:path={}", folder.path().join("none").display());
    for address in [nowhere.as_str(), "nonsense"] {
        let (windows, seen) = fake(|| true);
        let _service = start(windows, Some(address), NEVER).unwrap();
        let error = seen.started.recv_timeout(LIMIT).unwrap().expect_err("there is no bus");
        assert!(error.starts_with("no session bus"), "{error}");
        assert!(seen.quits.try_recv().is_err(), "the caller decides what a failed start means");
    }
}

#[test]
fn stopping_answers_the_open_dialog() {
    let Some(daemon) = Daemon::new() else { return };
    let (windows, seen) = fake(|| true);
    let service = daemon.start(windows, &seen, NEVER);
    let client = daemon.client();
    let call = client.dialog(PORTAL, "OpenFile", "/request/1", "open");
    let (_, _, reply) = seen.dialog("open");
    service.stop();
    assert_eq!(call.join().unwrap().unwrap(), (2, HashMap::new()));
    assert_eq!((client.owner(PORTAL), client.owner(FILE_MANAGER)), (None, None));
    assert!(seen.quits.try_recv().is_err());
    reply.accept(picked("/too/late"));
}

#[test]
fn a_name_taken_by_another_program() {
    let Some(daemon) = Daemon::new() else { return };
    let (windows, seen) = fake(|| true);
    let service = daemon.start(windows, &seen, NEVER);
    let client = daemon.client();
    let owner = client.owner(PORTAL).unwrap();
    let call = client.dialog(PORTAL, "OpenFile", "/request/1", "open");
    let (_, _, reply) = seen.dialog("open");

    let other = daemon.client();
    assert_eq!(other.take(PORTAL), RequestNameReply::PrimaryOwner);
    reply.accept(picked("/a"));
    assert_eq!(call.join().unwrap().unwrap().0, 0);
    client.show("ShowItems", &["file:///nowhere/a"]).unwrap();
    assert_eq!(seen.shown.recv_timeout(LIMIT).unwrap().items, [PathBuf::from("/nowhere/a")]);
    let call = client.dialog(&owner, "OpenFile", "/request/2", "by its own address");
    seen.dialog("by its own address").2.cancel();
    assert_eq!(call.join().unwrap().unwrap().0, 1);
    service.stop();
    assert_eq!(client.owner(PORTAL), other.0.unique_name().map(ToString::to_string), "the new owner keeps the name");
}

#[test]
fn a_bus_that_dies() {
    let Some(mut daemon) = Daemon::new() else { return };
    let busy = Arc::new(Mutex::new(true));
    let still_busy = busy.clone();
    let (looked, looks) = channel();
    let (windows, seen) = fake(move || {
        looked.send(()).ok();
        !*still_busy.lock().unwrap()
    });
    let service = daemon.start(windows, &seen, NEVER);
    let call = daemon.client().dialog(PORTAL, "OpenFile", "/request/1", "open");
    let (id, _, reply) = seen.dialog("open");
    daemon.process.kill().unwrap();
    assert!(call.join().unwrap().is_err());
    assert_eq!(seen.withdrawn.recv_timeout(LIMIT), Ok(id));
    reply.cancel();
    looks.recv_timeout(LIMIT).expect("a look at once, long before the next one is due");
    assert!(seen.quits.try_recv().is_err(), "open windows outlive the bus");
    *busy.lock().unwrap() = false;
    assert_eq!(seen.quits.recv_timeout(LIMIT), Ok(1));
    service.stop();
    assert!(daemon.folder.path().exists());
}

#[test]
fn show_in_folder_and_calls_it_does_not_know() {
    let Some(daemon) = Daemon::new() else { return };
    let (windows, seen) = fake(|| true);
    let service = daemon.start(windows, &seen, NEVER);
    let client = daemon.client();

    client.show("ShowItemProperties", &["file:///nowhere/a%20b", "file:///nowhere/c", "file:///other/d"]).unwrap();
    let window = seen.shown.recv_timeout(LIMIT).unwrap();
    assert_eq!(window.folder, Path::new("/nowhere"));
    assert_eq!(window.items, [PathBuf::from("/nowhere/a b"), PathBuf::from("/nowhere/c")]);
    assert_eq!((window.properties, window.activation_token.as_str()), (true, "token"));
    assert_eq!(seen.shown.recv_timeout(LIMIT).unwrap().folder, Path::new("/other"));
    client.show("ShowFolders", &["file:///nowhere"]).unwrap();
    let window = seen.shown.recv_timeout(LIMIT).unwrap();
    assert_eq!((window.folder.as_path(), window.items.len(), window.properties), (Path::new("/nowhere"), 0, false));

    let error = |path: &str, interface: &str, method: &str| match client.0.call_method(
        Some(PORTAL),
        path,
        Some(interface),
        method,
        &(),
    ) {
        Err(zbus::Error::MethodError(name, _, _)) => name.to_string(),
        other => panic!("{method}: {other:?}"),
    };
    assert_eq!(error(PORTAL_PATH, CHOOSER, "Nonsense"), "org.freedesktop.DBus.Error.UnknownMethod");
    assert_eq!(error(PORTAL_PATH, CHOOSER, "OpenFile"), "org.freedesktop.DBus.Error.InvalidArgs");
    assert_eq!(error("/nowhere", CHOOSER, "OpenFile"), "org.freedesktop.DBus.Error.UnknownObject");

    let text = |path: &str| -> String {
        let interface = Some("org.freedesktop.DBus.Introspectable");
        client.0.call_method(Some(PORTAL), path, interface, "Introspect", &()).unwrap().body().deserialize().unwrap()
    };
    assert!(text("/").contains("<node name=\"org\"/>"));
    assert!(text("/org/freedesktop").contains("<node name=\"FileManager1\"/>"));
    assert!(text(PORTAL_PATH).contains("SaveFiles"));
    service.stop();
}
