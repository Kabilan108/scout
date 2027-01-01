//! The bus thread against a scripted daemon, for orders of events a real one can't be made to produce.

use std::os::unix::net::UnixListener;
use std::sync::Mutex;
use std::sync::mpsc::channel;

use scout_core::chooser::ChooserResult;

use super::*;
use crate::{ServiceHandle, Show, start};

/// Only a broken build waits this long.
const LIMIT: Duration = Duration::from_secs(10);
const NEVER: Duration = Duration::from_secs(3600);

struct Seen {
    started: Receiver<Result<(), String>>,
    quits: Receiver<u8>,
    looks: Receiver<()>,
    /// Every call but `is_idle` and `log`.
    calls: Receiver<&'static str>,
    logs: Receiver<String>,
}

/// Windows that are gone as soon as they open, unless told otherwise.
struct Fake {
    started: Sender<Result<(), String>>,
    quits: Sender<u8>,
    looks: Sender<()>,
    calls: Sender<&'static str>,
    logs: Sender<String>,
    idle: Arc<AtomicBool>,
    /// Keeps dialogs open by keeping their replies.
    held: Option<Arc<Mutex<Vec<Reply>>>>,
    /// Dropped inside the method named here.
    handle: Arc<Mutex<Option<ServiceHandle>>>,
    drop_in: &'static str,
    /// Queued again on every `show`, so that the queue never runs dry.
    again: Option<(Sender<Event>, Message)>,
}

fn fake() -> (Fake, Seen) {
    let (started, started_seen) = channel();
    let (quits, quits_seen) = channel();
    let (looks, looks_seen) = channel();
    let (calls, calls_seen) = channel();
    let (logs, logs_seen) = channel();
    let idle = Arc::new(AtomicBool::new(true));
    let fake = Fake { started, quits, looks, calls, logs, idle, held: None, handle: Arc::default(), drop_in: "", again: None };
    (fake, Seen { started: started_seen, quits: quits_seen, looks: looks_seen, calls: calls_seen, logs: logs_seen })
}

impl Fake {
    fn called(&self, method: &'static str) {
        if method != "is_idle" {
            self.calls.send(method).ok();
        }
        if method == self.drop_in {
            drop(self.handle.lock().unwrap().take());
        }
    }
}

impl Windows for Fake {
    fn started(&self, outcome: Result<(), String>) {
        self.called("started");
        self.started.send(outcome).ok();
    }
    fn choose(&self, _: u64, _: ChooserRequest, reply: Reply) {
        self.called("choose");
        match &self.held {
            Some(held) => held.lock().unwrap().push(reply),
            None => reply.cancel(),
        }
    }
    fn withdraw(&self, _: u64) {
        self.called("withdraw");
    }
    fn show(&self, _: Show) {
        self.called("show");
        if let Some((events, message)) = &self.again {
            events.send(Event::Message(message.clone())).ok();
        }
    }
    fn is_idle(&self) -> bool {
        self.called("is_idle");
        self.looks.send(()).ok();
        self.idle.load(Ordering::SeqCst)
    }
    fn quit(&self, status: u8) {
        self.called("quit");
        self.quits.send(status).ok();
    }
    fn log(&self, level: Level, text: &str) {
        eprintln!("{level:?}: {text}");
        self.logs.send(text.into()).ok();
    }
}

impl Seen {
    /// What `Windows` was asked in all, once the bus thread has ended.
    fn all_calls(&self) -> Vec<&'static str> {
        let mut calls = Vec::new();
        loop {
            match self.calls.recv_timeout(LIMIT) {
                Ok(call) => calls.push(call),
                Err(RecvTimeoutError::Disconnected) => return calls,
                Err(RecvTimeoutError::Timeout) => panic!("the bus thread is still there after {calls:?}"),
            }
        }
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
        let (windows, seen) = fake();
        self.start_with(windows, seen, idle)
    }

    fn start_with(&self, windows: Fake, seen: Seen, idle: Duration) -> (ServiceHandle, Seen, Daemon) {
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

fn call_from_a_program(path: &str, interface: &str, member: &str, body: &(impl serde::Serialize + DynamicType)) -> Message {
    Message::method_call(path, member)
        .and_then(|m| m.sender(":1.9"))
        .and_then(|m| m.interface(interface))
        .and_then(|m| m.build(body))
        .unwrap()
}

impl Daemon {
    fn show(&self) -> NonZeroU32 {
        self.call(FILE_MANAGER_PATH, FILE_MANAGER, "ShowItems", &(vec!["/x/y"], ""))
    }

    /// Answers what stopping asks for, up to the end of the connection.
    fn let_it_stop(&self) {
        self.answer("ReleaseName", &1u32);
        self.answer("ReleaseName", &1u32);
        self.answer("Ping", &());
        self.expect_the_end();
    }

    /// Makes another call before answering each question, so that nothing is ever fully confirmed.
    fn pester(self) -> JoinHandle<()> {
        std::thread::spawn(move || {
            let refused = (ObjectPath::try_from(PORTAL_PATH).unwrap(), "app", "", "", HashMap::<&str, Value<'_>>::new());
            let calls = [
                call_from_a_program("/", PEER, "Ping", &()),
                call_from_a_program(PORTAL_PATH, CHOOSER, "OpenFile", &refused),
                call_from_a_program(FILE_MANAGER_PATH, FILE_MANAGER, "ShowItems", &(Vec::<&str>::new(), "")),
            ];
            for message in &self.inbox {
                if message.message_type() == Type::MethodCall {
                    // All of these fail once the service has left.
                    for call in &calls {
                        self.connection.send(call).ok();
                    }
                    self.connection.reply(&message.header(), &1u32).ok();
                }
            }
        })
    }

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
        let call = call_from_a_program(path, interface, member, body);
        self.connection.send(&call).unwrap();
        call.primary_header().serial_num()
    }

    fn open_dialog(&self) -> NonZeroU32 {
        self.open_dialog_at("/late")
    }

    fn open_dialog_at(&self, handle: &str) -> NonZeroU32 {
        let body = (ObjectPath::try_from(handle).unwrap(), "app", "", "late", HashMap::<&str, Value<'_>>::new());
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

    for late_call in [Daemon::show, Daemon::open_dialog] {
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
    let (windows, seen) = fake();
    let service = start(windows, Some(&socket.address), NEVER).unwrap();
    let daemon = socket.daemon();
    daemon.answer("RequestName", &1u32);
    let early = daemon.show();
    let portal = daemon.expect("RequestName");
    assert!(seen.started.try_recv().is_err());
    daemon.connection.reply(&portal.header(), &3u32).unwrap();
    daemon.expect_reply_to(early);
    assert_eq!(seen.started.recv_timeout(LIMIT), Ok(Ok(())), "one name is enough");
    drop(daemon);
    drop(service);
}

#[test]
fn neither_starting_nor_dropping_waits_for_a_silentdaemon() {
    let socket = Socket::new();
    let (windows, seen) = fake();
    let begun = Instant::now();
    let service = start(windows, Some(&socket.address), NEVER).unwrap();
    let _silent = socket.listener.accept().unwrap();
    drop(service);
    assert!(begun.elapsed() < LIMIT);
    assert!(seen.started.recv().is_err(), "a stopped start has no outcome");

    let socket = Socket::new();
    let (windows, seen) = fake();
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
    let (windows, seen) = fake();
    let (events, inbox) = channel();
    let limit = Duration::from_millis(50);
    let address = Some(socket.address.clone());
    let service = std::thread::spawn(move || serve(windows, address, NEVER, limit, events, &inbox, Arc::default()));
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
    let (windows, seen) = fake();
    let (events, inbox) = channel();
    let address = Some(socket.address.clone());
    let service =
        std::thread::spawn(move || serve(windows, address, NEVER, Duration::from_secs(1), events, &inbox, Arc::default()));
    let daemon = socket.daemon();
    daemon.expect("RequestName");
    daemon.expect("RequestName");
    assert_eq!(seen.started.recv_timeout(LIMIT), Ok(Err(NO_ANSWER.into())));
    daemon.expect_the_end();
    service.join().unwrap();
}

#[test]
fn dropping_the_handle_waits_for_nothing() {
    let socket = Socket::new();
    let (service, seen, daemon) = socket.start(NEVER);
    drop(service);
    // Had it waited for the daemon, it would have given up by now and closed the connection.
    daemon.let_it_stop();
    assert_eq!(seen.all_calls(), ["started"]);
}

#[test]
fn a_program_that_keeps_calling_holds_neither_retiring_nor_stopping() {
    let socket = Socket::new();
    let (service, seen, daemon) = socket.start(Duration::from_millis(20));
    let peer = daemon.pester();
    assert_eq!(seen.quits.recv_timeout(LIMIT), Ok(0));
    service.stop();
    peer.join().unwrap();

    let socket = Socket::new();
    let (service, seen, daemon) = socket.start(NEVER);
    let peer = daemon.pester();
    let begun = Instant::now();
    service.stop();
    assert!(begun.elapsed() < LIMIT);
    peer.join().unwrap();
    assert_eq!(seen.all_calls(), ["started"]);
}

struct Bench {
    bus: Bus<Fake>,
    inbox: Receiver<Event>,
    events: Sender<Event>,
    daemon: Daemon,
}

/// A bus that isn't running, for looking at one step.
fn bench(windows: Fake, idle: Duration) -> Bench {
    let socket = Socket::new();
    let address = socket.address.clone();
    let connecting = std::thread::spawn(move || Builder::address(address.as_str()).unwrap().build().unwrap());
    let daemon = socket.daemon();
    let (events, inbox) = channel();
    let bus = Bus::new(connecting.join().unwrap(), windows, events.clone(), idle, Arc::default());
    let bus = bus.map_err(|(_, e)| e).unwrap();
    Bench { bus, inbox, events, daemon }
}

#[test]
fn a_deadline_ends_the_wait_even_with_messages_queued() {
    let Bench { mut bus, inbox, events, daemon: _daemon } = bench(fake().0, NEVER);
    for id in 0..3 {
        events.send(Event::Answer(id, Answer::Cancelled)).unwrap();
    }
    let past = Instant::now();
    assert_eq!(bus.own_names(&inbox, past).err(), Some(Some(NO_ANSWER.into())));
    assert!(!bus.waiting.is_empty());
    assert!(!bus.drain(&inbox, past));
    assert_eq!(inbox.try_iter().count(), 3, "nothing was taken after the deadline");
    bus.disconnect();
}

#[test]
fn steady_traffic_does_not_keep_it_from_looking() {
    let call = Message::method_call(FILE_MANAGER_PATH, "ShowItems")
        .and_then(|m| m.with_flags(Flags::NoReplyExpected))
        .and_then(|m| m.build(&(vec!["/x/y"], "")))
        .unwrap();
    let (windows, seen) = fake();
    let Bench { mut bus, inbox, events, daemon: _daemon } = bench(windows, Duration::from_millis(20));
    bus.serves = [true; 2];
    bus.windows.again = Some((events.clone(), call.clone()));
    events.send(Event::Message(call)).unwrap();
    let running = std::thread::spawn(move || bus.run(&inbox));
    let looked = seen.looks.recv_timeout(LIMIT);
    events.send(Event::Stop).unwrap();
    assert_eq!(looked, Ok(()));
    running.join().unwrap();
}

#[test]
fn stopping_after_the_bus_died_asks_it_nothing() {
    let socket = Socket::new();
    let (windows, seen) = fake();
    windows.idle.store(false, Ordering::SeqCst);
    let (service, seen, daemon) = socket.start_with(windows, seen, NEVER);
    daemon.connection.close().unwrap();
    seen.looks.recv_timeout(LIMIT).expect("a look because the bus is gone");
    service.stop();
    let logs: Vec<String> = seen.logs.iter().collect();
    assert_eq!(logs, ["scout --service: lost the session bus"]);
}

#[test]
fn an_answer_given_before_stopping_counts() {
    let held = Arc::<Mutex<Vec<Reply>>>::default();
    let (mut windows, _seen) = fake();
    windows.held = Some(held.clone());
    let Bench { mut bus, inbox, events, daemon } = bench(windows, NEVER);
    bus.serves = [true; 2];
    let body = (ObjectPath::try_from("/r").unwrap(), "app", "", "", HashMap::<&str, Value<'_>>::new());
    let call = call_from_a_program(PORTAL_PATH, CHOOSER, "OpenFile", &body);
    bus.handle(Event::Message(call.clone()));

    held.lock().unwrap().remove(0).accept(ChooserResult::default());
    bus.stopping.store(true, Ordering::SeqCst);
    events.send(Event::Stop).unwrap();
    let running = std::thread::spawn(move || bus.run(&inbox));
    let reply = daemon.expect_reply_to(call.primary_header().serial_num());
    let (response, _): (u32, Options) = reply.body().deserialize().unwrap();
    assert_eq!(response, 0);
    daemon.answer("Ping", &());
    running.join().unwrap();
}

#[test]
fn dropped_inside_started() {
    let socket = Socket::new();
    let (mut windows, seen) = fake();
    windows.drop_in = "started";
    let handle = windows.handle.clone();
    *handle.lock().unwrap() = Some(start(windows, Some(&socket.address), NEVER).unwrap());
    let daemon = socket.daemon();
    daemon.answer("RequestName", &1u32);
    let show = daemon.show();
    let dialog = daemon.open_dialog();
    daemon.answer("RequestName", &1u32);
    assert_eq!(daemon.expect_reply_to(show).message_type(), Type::Error);
    let (response, _): (u32, Options) = daemon.expect_reply_to(dialog).body().deserialize().unwrap();
    assert_eq!(response, 2);
    daemon.let_it_stop();
    assert_eq!(seen.all_calls(), ["started"]);
}

#[test]
fn dropped_inside_withdraw_or_is_idle() {
    for (drop_in, calls) in [("withdraw", vec!["started", "choose", "choose", "withdraw"]), ("is_idle", vec!["started"])] {
        let socket = Socket::new();
        let (mut windows, seen) = fake();
        windows.held = Some(Arc::default());
        windows.drop_in = drop_in;
        let handle = windows.handle.clone();
        let (service, seen, daemon) = socket.start_with(windows, seen, NEVER);
        *handle.lock().unwrap() = Some(service);
        if drop_in == "withdraw" {
            for handle in ["/request/1", "/request/2"] {
                daemon.open_dialog_at(handle);
            }
            // Its answer shows that both dialogs are open.
            let ping = daemon.call("/", PEER, "Ping", &());
            daemon.expect_reply_to(ping);
        }
        daemon.connection.close().unwrap();
        assert_eq!(seen.all_calls(), calls, "nothing after {drop_in}, and no quit");
    }
}
