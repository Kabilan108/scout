//! The bus thread against a scripted daemon, for orders of events a real one can't be made to produce.

use std::os::unix::net::UnixListener;
use std::sync::mpsc::channel;

use super::*;
use crate::{ServiceHandle, Show, start};

/// Only a broken build waits this long.
const LIMIT: Duration = Duration::from_secs(10);
const NEVER: Duration = Duration::from_secs(3600);

struct Seen {
    started: Receiver<Result<(), String>>,
    quits: Receiver<u8>,
}

struct Closed {
    started: Sender<Result<(), String>>,
    quits: Sender<u8>,
}

/// Windows that are gone as soon as they open.
fn closed_windows() -> (Closed, Seen) {
    let (started, started_seen) = channel();
    let (quits, quits_seen) = channel();
    (Closed { started, quits }, Seen { started: started_seen, quits: quits_seen })
}

impl Windows for Closed {
    fn started(&self, outcome: Result<(), String>) {
        self.started.send(outcome).ok();
    }
    fn choose(&self, _: u64, _: ChooserRequest, reply: Reply) {
        reply.cancel();
    }
    fn withdraw(&self, _: u64) {}
    fn show(&self, _: Show) {}
    fn is_idle(&self) -> bool {
        true
    }
    fn quit(&self, status: u8) {
        self.quits.send(status).ok();
    }
    fn log(&self, level: Level, text: &str) {
        eprintln!("{level:?}: {text}");
    }
}

struct Socket {
    listener: UnixListener,
    address: String,
    _folder: tempfile::TempDir,
}

impl Socket {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("bus");
        let listener = UnixListener::bind(&path).unwrap();
        Self { listener, address: format!("unix:path={}", path.display()), _folder: folder }
    }

    /// Takes the service's connection and answers its greeting.
    fn daemon(&self) -> Daemon {
        let (stream, _) = self.listener.accept().unwrap();
        let server = Builder::async_io_unix_stream(stream).server(zbus::Guid::generate()).unwrap().p2p();
        let messages = server.build_message_iterator().unwrap();
        let connection = Connection::from(&messages);
        let (sender, inbox) = channel();
        std::thread::spawn(move || {
            for message in messages.map_while(Result::ok) {
                if sender.send(message).is_err() {
                    break;
                }
            }
        });
        let daemon = Daemon { connection, inbox };
        daemon.answer("Hello", &":1.1");
        daemon
    }

    fn start(&self, idle: Duration) -> (ServiceHandle, Seen, Daemon) {
        let (windows, seen) = closed_windows();
        let service = start(windows, Some(&self.address), idle).unwrap();
        let daemon = self.daemon();
        daemon.answer("RequestName", &1u32);
        daemon.answer("RequestName", &1u32);
        seen.started.recv_timeout(LIMIT).unwrap().unwrap();
        (service, seen, daemon)
    }
}

struct Daemon {
    connection: Connection,
    inbox: Receiver<Message>,
}

impl Daemon {
    fn next(&self) -> Message {
        self.inbox.recv_timeout(LIMIT).expect("another message")
    }

    fn expect(&self, member: &str) -> Message {
        let message = self.next();
        assert_eq!(message.header().member().map(|m| m.as_str()), Some(member), "{message:?}");
        message
    }

    fn answer(&self, member: &str, body: &(impl serde::Serialize + DynamicType)) {
        self.connection.reply(&self.expect(member).header(), body).unwrap();
    }

    fn call(&self, path: &str, interface: &str, member: &str, body: &(impl serde::Serialize + DynamicType)) -> NonZeroU32 {
        let call = Message::method_call(path, member)
            .and_then(|m| m.sender(":1.9"))
            .and_then(|m| m.interface(interface))
            .and_then(|m| m.build(body))
            .unwrap();
        self.connection.send(&call).unwrap();
        call.primary_header().serial_num()
    }

    fn open_dialog(&self) -> NonZeroU32 {
        let body = (ObjectPath::try_from("/late").unwrap(), "app", "", "late", HashMap::<&str, Value<'_>>::new());
        self.call(PORTAL_PATH, CHOOSER, "OpenFile", &body)
    }

    fn expect_reply_to(&self, call: NonZeroU32) -> Message {
        let message = self.next();
        assert_eq!(message.header().reply_serial(), Some(call), "{message:?}");
        message
    }

    fn expect_the_end(&self) {
        assert!(matches!(self.inbox.recv_timeout(LIMIT), Err(RecvTimeoutError::Disconnected)));
    }
}

#[test]
fn leaving_starts_over_after_a_late_call() {
    let socket = Socket::new();
    let (service, seen, daemon) = socket.start(Duration::from_millis(20));
    daemon.answer("ReleaseName", &1u32);
    daemon.answer("ReleaseName", &1u32);

    let show = |daemon: &Daemon| daemon.call(FILE_MANAGER_PATH, FILE_MANAGER, "ShowItems", &(vec!["/x/y"], ""));
    for late_call in [show, Daemon::open_dialog] {
        let ping = daemon.expect("Ping");
        let call = late_call(&daemon);
        daemon.expect_reply_to(call);
        daemon.connection.reply(&ping.header(), &()).unwrap();
    }
    let ping = daemon.expect("Ping");
    assert!(seen.quits.try_recv().is_err(), "the last answer isn't confirmed yet");
    daemon.connection.reply(&ping.header(), &()).unwrap();
    assert_eq!(seen.quits.recv_timeout(LIMIT), Ok(0));
    daemon.expect_the_end();
    drop(service);
}

#[test]
fn stopping_confirms_answers_to_late_calls() {
    let socket = Socket::new();
    let (service, _seen, daemon) = socket.start(NEVER);
    let stopping = std::thread::spawn(move || service.stop());
    daemon.answer("ReleaseName", &1u32);
    let release = daemon.expect("ReleaseName");
    let before = daemon.open_dialog();
    let response: (u32, Options) = daemon.expect_reply_to(before).body().deserialize().unwrap();
    assert_eq!(response, (2, Options::new()));
    daemon.connection.reply(&release.header(), &1u32).unwrap();

    let ping = daemon.expect("Ping");
    let late = daemon.open_dialog();
    daemon.expect_reply_to(late);
    daemon.connection.reply(&ping.header(), &()).unwrap();
    daemon.answer("Ping", &());
    daemon.expect_the_end();
    stopping.join().unwrap();
}

#[test]
fn calls_wait_until_both_names_are_settled() {
    let socket = Socket::new();
    let (windows, seen) = closed_windows();
    let service = start(windows, Some(&socket.address), NEVER).unwrap();
    let daemon = socket.daemon();
    daemon.answer("RequestName", &1u32);
    let early = daemon.call(FILE_MANAGER_PATH, FILE_MANAGER, "ShowItems", &(vec!["/x/y"], ""));
    let portal = daemon.expect("RequestName");
    assert!(seen.started.try_recv().is_err());
    daemon.connection.reply(&portal.header(), &3u32).unwrap();
    daemon.expect_reply_to(early);
    assert_eq!(seen.started.recv_timeout(LIMIT), Ok(Ok(())), "one name is enough");
    drop(daemon);
    drop(service);
}

#[test]
fn neither_starting_nor_dropping_waits_for_a_silent_daemon() {
    let socket = Socket::new();
    let (windows, seen) = closed_windows();
    let begun = Instant::now();
    let service = start(windows, Some(&socket.address), NEVER).unwrap();
    let _silent = socket.listener.accept().unwrap();
    drop(service);
    assert!(begun.elapsed() < LIMIT);
    assert!(seen.started.recv().is_err(), "a stopped start has no outcome");

    let socket = Socket::new();
    let (windows, seen) = closed_windows();
    let service = start(windows, Some(&socket.address), NEVER).unwrap();
    let daemon = socket.daemon();
    daemon.expect("RequestName");
    drop(service);
    assert!(begun.elapsed() < LIMIT);
    assert!(seen.started.recv().is_err());
}

#[test]
fn a_connection_that_comes_too_late_owns_nothing() {
    let socket = Socket::new();
    let (windows, seen) = closed_windows();
    let (events, inbox) = channel();
    let limit = Duration::from_millis(50);
    let address = Some(socket.address.clone());
    let service = std::thread::spawn(move || serve(windows, address, NEVER, limit, events, &inbox));
    assert_eq!(seen.started.recv_timeout(LIMIT), Ok(Err(NO_ANSWER.into())));
    service.join().unwrap();
    // It asks for no name, whether or not it still waited for the greeting.
    let (stream, _) = socket.listener.accept().unwrap();
    let server = Builder::async_io_unix_stream(stream).server(zbus::Guid::generate()).unwrap().p2p();
    if let Ok(messages) = server.build_message_iterator() {
        let connection = Connection::from(&messages);
        for message in messages.map_while(Result::ok) {
            assert_eq!(message.header().member().map(|m| m.to_string()).as_deref(), Some("Hello"));
            connection.reply(&message.header(), &":1.1").unwrap();
        }
    }
}

#[test]
fn the_deadline_covers_the_names_too() {
    let socket = Socket::new();
    let (windows, seen) = closed_windows();
    let (events, inbox) = channel();
    let address = Some(socket.address.clone());
    let service = std::thread::spawn(move || serve(windows, address, NEVER, Duration::from_secs(1), events, &inbox));
    let daemon = socket.daemon();
    daemon.expect("RequestName");
    daemon.expect("RequestName");
    assert_eq!(seen.started.recv_timeout(LIMIT), Ok(Err(NO_ANSWER.into())));
    daemon.expect_the_end();
    service.join().unwrap();
}
