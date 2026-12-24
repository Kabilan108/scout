//! The bus thread. It takes every message in the order the socket delivered it, so what came
//! before an answer from the bus daemon is known to have been handled when that answer is.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use scout_core::chooser::{ChooserMode, ChooserRequest};
use scout_core::logging::Level;
use zbus::blocking::{Connection, MessageIterator, connection::Builder};
use zbus::fdo::{RequestNameFlags, RequestNameReply};
use zbus::message::{Flags, Message, Type};
use zbus::zvariant::{DynamicType, ObjectPath, Value};

use crate::portal::{self, Options, WireFilter};
use crate::{Answer, Reply, Windows, windows_for};

pub const FILE_MANAGER: &str = "org.freedesktop.FileManager1";
pub const PORTAL: &str = "org.freedesktop.impl.portal.desktop.scout";
const FILE_MANAGER_PATH: &str = "/org/freedesktop/FileManager1";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const CHOOSER: &str = "org.freedesktop.impl.portal.FileChooser";
const REQUEST: &str = "org.freedesktop.impl.portal.Request";
const DAEMON: &str = "org.freedesktop.DBus";
const DAEMON_PATH: &str = "/org/freedesktop/DBus";
const PEER: &str = "org.freedesktop.DBus.Peer";

/// How long `stop` waits for the daemon to confirm that it has every answer.
const STOP_TIMEOUT: Duration = Duration::from_secs(2);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

pub enum Event {
    Message(Message),
    Disconnected,
    Answer(u64, Answer),
    Stop,
}

struct Pending {
    call: Message,
    handle: String,
    mode: ChooserMode,
    filters: Vec<WireFilter>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Serving,
    /// Waiting for the daemon to confirm that the names are free.
    Releasing,
    /// Callers may not have heard yet that the names are free and still call this connection.
    Lingering,
    /// Waiting for the daemon to confirm that it has every answer.
    Leaving,
    Disconnected,
}

enum Object {
    FileManager,
    Portal,
    Request(u64),
}

pub struct Bus<W> {
    connection: Connection,
    reader: JoinHandle<()>,
    windows: W,
    events: Sender<Event>,
    /// Whether FileManager1 and the portal are answered at all; losing a name later keeps its object.
    serves: [bool; 2],
    names: Vec<&'static str>,
    pending: BTreeMap<u64, Pending>,
    last_id: u64,
    phase: Phase,
    /// Serials of our calls to the daemon that it hasn't answered.
    waiting: HashSet<NonZeroU32>,
    quiet_since: Instant,
    idle: Duration,
    stopping: bool,
}

impl<W: Windows> Bus<W> {
    pub fn connect(windows: W, address: Option<&str>, idle: Duration, events: Sender<Event>) -> Result<Self, String> {
        let connection = match address {
            Some(address) => Builder::address(address),
            None => Builder::session(),
        }
        .and_then(|builder| builder.method_timeout(ANSWER_TIMEOUT).build())
        .map_err(|e| format!("no session bus: {e}"))?;
        let messages = MessageIterator::from(&connection);
        let inbox = events.clone();
        let reader = std::thread::Builder::new()
            .name("dbus-reader".into())
            .spawn(move || {
                for message in messages.map_while(Result::ok) {
                    if inbox.send(Event::Message(message)).is_err() {
                        return;
                    }
                }
                inbox.send(Event::Disconnected).ok();
            })
            .map_err(|e| scout_core::os_message(&e))?;
        let mut bus = Bus {
            connection,
            reader,
            windows,
            events,
            serves: [false; 2],
            names: Vec::new(),
            pending: BTreeMap::new(),
            last_id: 0,
            phase: Phase::Serving,
            waiting: HashSet::new(),
            quiet_since: Instant::now(),
            idle,
            stopping: false,
        };
        bus.serves = [FILE_MANAGER, PORTAL].map(|name| bus.own(name));
        if bus.names.is_empty() {
            bus.disconnect();
            return Err(format!("neither {FILE_MANAGER} nor {PORTAL} can be had"));
        }
        Ok(bus)
    }

    /// Only the daemon is asked, and it answers while xdg-desktop-portal waits for us.
    fn own(&mut self, name: &'static str) -> bool {
        let flags = RequestNameFlags::AllowReplacement | RequestNameFlags::DoNotQueue;
        let reply = self
            .connection
            .call_method(Some(DAEMON), DAEMON_PATH, Some(DAEMON), "RequestName", &(name, flags))
            .and_then(|reply| reply.body().deserialize::<RequestNameReply>());
        match reply {
            Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {
                self.names.push(name);
                return true;
            }
            Ok(_) => self.warn(&format!("scout --service: {name} is owned by another program")),
            Err(e) => self.warn(&format!("scout --service: cannot own {name}: {e}")),
        }
        false
    }

    pub fn run(mut self, events: &Receiver<Event>) {
        loop {
            let tick = match self.phase {
                Phase::Serving => (self.idle / 10).clamp(Duration::from_millis(1), Duration::from_secs(60)),
                _ => self.linger().clamp(Duration::from_millis(1), Duration::from_secs(1)),
            };
            let next_look = Instant::now() + tick;
            let status = loop {
                match events.recv_timeout(next_look.saturating_duration_since(Instant::now())) {
                    Ok(Event::Stop) => return self.stop(events),
                    Ok(event) => {
                        self.handle(event);
                        if self.phase == Phase::Leaving && self.waiting.is_empty() {
                            break self.look();
                        }
                    }
                    Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break self.look(),
                }
            };
            if let Some(status) = status {
                let windows = self.disconnect();
                return windows.quit(status);
            }
        }
    }

    /// The bus is quiet this long before the connection closes.
    fn linger(&self) -> Duration {
        (self.idle / 10).min(Duration::from_secs(5))
    }

    /// Moves towards leaving when nothing is open. Returns the exit status once it's time.
    fn look(&mut self) -> Option<u8> {
        if !self.pending.is_empty() || !self.windows.is_idle() {
            self.quiet_since = Instant::now();
            if self.phase == Phase::Leaving {
                self.phase = Phase::Lingering;
            }
            return None;
        }
        let quiet = self.quiet_since.elapsed();
        match self.phase {
            Phase::Serving if quiet >= self.idle => {
                self.phase = Phase::Releasing;
                self.release_names();
                self.after_answers();
            }
            Phase::Lingering if quiet >= self.linger() => {
                self.phase = Phase::Leaving;
                self.ask_daemon(PEER, "Ping", &());
            }
            Phase::Leaving if self.waiting.is_empty() => return Some(0),
            Phase::Disconnected => return Some(1),
            _ => {}
        }
        None
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Message(message) => match message.message_type() {
                Type::MethodCall => self.call(&message),
                Type::Signal => self.signal(&message),
                Type::MethodReturn | Type::Error => {
                    if message.header().reply_serial().is_some_and(|serial| self.waiting.remove(&serial)) {
                        self.after_answers();
                    }
                }
            },
            Event::Answer(id, answer) => self.answer(id, answer),
            Event::Disconnected => {
                self.warn("scout --service: lost the session bus");
                self.phase = Phase::Disconnected;
                self.waiting.clear();
                for id in std::mem::take(&mut self.pending).into_keys() {
                    self.windows.withdraw(id);
                }
            }
            Event::Stop => {}
        }
    }

    fn after_answers(&mut self) {
        if self.phase == Phase::Releasing && self.waiting.is_empty() {
            self.phase = Phase::Lingering;
            self.quiet_since = Instant::now();
        }
    }

    fn release_names(&mut self) {
        for name in std::mem::take(&mut self.names) {
            self.ask_daemon(DAEMON, "ReleaseName", &name);
        }
    }

    /// Sends without waiting; the answer comes with the other messages, in its place among them.
    fn ask_daemon(&mut self, interface: &str, member: &str, body: &(impl serde::Serialize + DynamicType)) {
        let message = Message::method_call(DAEMON_PATH, member)
            .and_then(|m| m.destination(DAEMON))
            .and_then(|m| m.interface(interface))
            .and_then(|m| m.build(body));
        match message.and_then(|m| self.connection.send(&m).map(|()| m.primary_header().serial_num())) {
            Ok(serial) => {
                self.waiting.insert(serial);
            }
            Err(e) => self.warn(&format!("scout --service: {member} failed: {e}")),
        }
    }

    /// The Qt service keeps running when another program takes a name, and so does this one:
    /// open dialogs still get their answers, and it leaves once idle.
    fn signal(&mut self, message: &Message) {
        let header = message.header();
        let lost = header.member().is_some_and(|m| m == "NameLost") && header.sender().is_some_and(|s| s == DAEMON);
        if lost
            && let Ok(name) = message.body().deserialize::<String>()
            && let Some(at) = self.names.iter().position(|n| *n == name)
        {
            self.names.remove(at);
            self.warn(&format!("scout --service: another program took {name}"));
        }
    }

    fn object_at(&self, path: &str) -> Option<Object> {
        match path {
            FILE_MANAGER_PATH if self.serves[0] => Some(Object::FileManager),
            PORTAL_PATH if self.serves[1] => Some(Object::Portal),
            _ => self.pending.iter().find(|(_, p)| p.handle == path).map(|(id, _)| Object::Request(*id)),
        }
    }

    fn call(&mut self, call: &Message) {
        let header = call.header();
        let (Some(path), Some(member)) = (header.path(), header.member()) else { return };
        let interface = header.interface().map(|i| i.as_str());
        let is = |name: &str| interface.is_none_or(|i| i == name);
        let object = self.object_at(path);
        match (object, member.as_str()) {
            (_, "Ping") if is(PEER) => self.reply(call, &()),
            (_, "GetMachineId") if is(PEER) => match std::fs::read_to_string("/etc/machine-id") {
                Ok(id) => self.reply(call, &id.trim_end()),
                Err(e) => self.refuse(call, "Failed", &scout_core::os_message(&e)),
            },
            (_, "Introspect") if is("org.freedesktop.DBus.Introspectable") => self.reply(call, &self.introspect(path)),
            (Some(_), "GetAll") if is("org.freedesktop.DBus.Properties") => {
                self.reply(call, &HashMap::<&str, Value<'_>>::new());
            }
            (Some(Object::FileManager), "ShowFolders" | "ShowItems" | "ShowItemProperties") if is(FILE_MANAGER) => {
                self.show(call, member);
            }
            (Some(Object::Portal), "OpenFile") if is(CHOOSER) => self.choose(call, ChooserMode::Open),
            (Some(Object::Portal), "SaveFile") if is(CHOOSER) => self.choose(call, ChooserMode::Save),
            (Some(Object::Portal), "SaveFiles") if is(CHOOSER) => self.choose(call, ChooserMode::SaveFiles),
            (Some(Object::Request(id)), "Close") if is(REQUEST) => {
                self.windows.withdraw(id);
                self.reply(call, &());
            }
            (None, _) => self.refuse(call, "UnknownObject", &format!("No such object path '{path}'")),
            (Some(_), _) => self.refuse(call, "UnknownMethod", &format!("No such method '{member}'")),
        }
    }

    fn show(&mut self, call: &Message, member: &str) {
        let (uris, token): (Vec<String>, String) = match call.body().deserialize() {
            Ok(arguments) => arguments,
            Err(e) => return self.refuse(call, "InvalidArgs", &e.to_string()),
        };
        if self.stopping {
            return self.refuse(call, "Failed", "scout is quitting");
        }
        self.quiet_since = Instant::now();
        for show in windows_for(&uris, member == "ShowFolders", member == "ShowItemProperties", &token) {
            let (folder, count) = (show.folder.display(), show.items.len());
            self.info(&format!("scout FileManager1: window for {folder} ({count} items)"));
            self.windows.show(show);
        }
        self.reply(call, &());
    }

    fn choose(&mut self, call: &Message, mode: ChooserMode) {
        type Arguments<'a> = (ObjectPath<'a>, String, String, String, Options);
        let body = call.body();
        let (handle, _app, parent, title, options): Arguments<'_> = match body.deserialize() {
            Ok(arguments) => arguments,
            Err(e) => return self.refuse(call, "InvalidArgs", &e.to_string()),
        };
        self.quiet_since = Instant::now();
        let home = std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"));
        let (request, filters) = portal::request_from(mode, title, parent, &options, &home);
        self.info(&described(&request));
        self.last_id += 1;
        let id = self.last_id;
        self.pending.insert(id, Pending { call: call.clone(), handle: handle.to_string(), mode, filters });
        if self.stopping {
            return self.answer(id, Answer::Failed);
        }
        let events = self.events.clone();
        // Once the bus thread is gone, so is the caller's wait for an answer.
        let reply = Reply::new(move |answer| drop(events.send(Event::Answer(id, answer))));
        self.windows.choose(id, request, reply);
    }

    fn answer(&mut self, id: u64, answer: Answer) {
        let Some(Pending { call, mode, filters, .. }) = self.pending.remove(&id) else { return };
        self.quiet_since = Instant::now();
        let (response, results) = match answer {
            Answer::Accepted(result) => (0u32, portal::results_from(mode, &filters, result)),
            Answer::Cancelled => (1, HashMap::new()),
            Answer::Failed => (2, HashMap::new()),
        };
        self.reply(&call, &(response, results));
    }

    fn reply(&self, call: &Message, body: &(impl serde::Serialize + DynamicType)) {
        let header = call.header();
        if !header.primary().flags().contains(Flags::NoReplyExpected)
            && let Err(e) = self.connection.reply(&header, body)
        {
            self.warn(&format!("scout --service: cannot answer: {e}"));
        }
    }

    fn refuse(&self, call: &Message, error: &str, text: &str) {
        let header = call.header();
        if !header.primary().flags().contains(Flags::NoReplyExpected)
            && let Err(e) = self.connection.reply_error(&header, format!("{DAEMON}.Error.{error}"), &text)
        {
            self.warn(&format!("scout --service: cannot answer: {e}"));
        }
    }

    fn introspect(&self, path: &str) -> String {
        let interfaces = match self.object_at(path) {
            Some(Object::FileManager) => include_str!("filemanager.xml"),
            Some(Object::Portal) => include_str!("filechooser.xml"),
            Some(Object::Request(_)) => include_str!("request.xml"),
            None => "",
        };
        let served = [FILE_MANAGER_PATH, PORTAL_PATH].into_iter().zip(self.serves).filter(|(_, serves)| *serves);
        let mut below: Vec<&str> = served
            .map(|(object, _)| object)
            .chain(self.pending.values().map(|p| p.handle.as_str()))
            .filter_map(|object| object.strip_prefix(path.trim_end_matches('/'))?.strip_prefix('/')?.split('/').next())
            .collect();
        below.sort_unstable();
        below.dedup();
        let nodes: String = below.iter().map(|name| format!("  <node name=\"{name}\"/>\n")).collect();
        format!("<node>\n{interfaces}{nodes}</node>\n")
    }

    fn stop(mut self, events: &Receiver<Event>) {
        self.stopping = true;
        while let Some((&id, _)) = self.pending.first_key_value() {
            self.answer(id, Answer::Failed);
        }
        if self.phase != Phase::Disconnected {
            self.release_names();
            self.ask_daemon(PEER, "Ping", &());
        }
        let deadline = Instant::now() + STOP_TIMEOUT;
        while !self.waiting.is_empty() {
            match events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(event) => self.handle(event),
                Err(_) => {
                    self.warn("scout --service: the session bus did not confirm the last answers");
                    break;
                }
            }
        }
        self.disconnect();
    }

    pub fn abandon(self) {
        self.disconnect();
    }

    /// Ends the reader thread too.
    fn disconnect(self) -> W {
        // Fails when the other side closed first, which is all that's wanted here.
        self.connection.close().ok();
        if self.reader.join().is_err() {
            self.windows.log(Level::Error, "scout --service: the D-Bus reader panicked");
        }
        self.windows
    }

    fn info(&self, text: &str) {
        self.windows.log(Level::Info, text);
    }

    fn warn(&self, text: &str) {
        self.windows.log(Level::Warning, text);
    }
}

fn described(request: &ChooserRequest) -> String {
    let kind = match request.mode {
        ChooserMode::Open if request.directory => "select folder",
        ChooserMode::Open => "open",
        ChooserMode::Save | ChooserMode::SaveFiles => "save",
    };
    let (title, folder, filters) = (&request.title, request.current_folder.display(), request.filters.len());
    let multiple = if request.multiple { ", multiple" } else { "" };
    format!("scout portal: {kind} \"{title}\" in {folder} ({filters} filters{multiple})")
}
