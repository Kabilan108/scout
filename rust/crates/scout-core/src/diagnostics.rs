//! Numbers about how scout runs, for judging it after a week of use. Off unless scout.conf has `set diagnostics true`.
//!
//! Nothing here can name what the user does: every function takes numbers, or words fixed in the program. No path, file
//! name, key, typed text or error message gets in. The records stay on the computer, see [`store`], and
//! `scout --diagnostics` sums them up, see [`summary`].
//!
//! The UI thread only counts. A thread of its own takes a sample every minute and writes, so an idle window isn't woken.

mod store;
pub mod summary;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustix::time::{ClockId, clock_gettime};
use serde_json::{Map, Value, json};

use crate::logging;
use store::Store;

const MINUTE: Duration = Duration::from_secs(60);
/// A turn of the UI thread that takes longer is a stall.
pub const STALL: Duration = Duration::from_millis(100);
const SLOW_NAVIGATION: Duration = Duration::from_millis(250);
const SLOW_PREVIEW: Duration = Duration::from_millis(500);
/// Single events a minute. The rest are only counted.
const MOST_EVENTS: usize = 30;
/// How long the end of the program waits for a write that is under way.
const LAST_WAIT: Duration = Duration::from_millis(500);

/// `$XDG_STATE_HOME/scout/diagnostics`
pub fn default_folder() -> PathBuf {
    logging::default_path().with_file_name("diagnostics")
}

macro_rules! words {
    ($(#[$doc:meta])* $name:ident { $($(#[$about:meta])* $variant:ident = $word:literal),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
        pub enum $name { $($(#[$about])* $variant),+ }
        impl $name {
            pub const ALL: &[Self] = &[$(Self::$variant),+];
            pub const fn word(self) -> &'static str {
                match self { $(Self::$variant => $word),+ }
            }
        }
    };
}

words!(Mode { Window = "window", Service = "service" });
words!(WindowKind { Files = "files", Dialog = "dialog" });
words!(
    /// What draws a window.
    Renderer {
        /// No picture was drawn yet.
        Unknown = "unknown",
        Gpu = "gpu",
        /// A graphics driver that runs on the processor.
        SoftwareGpu = "software-gpu",
        Processor = "processor",
    }
);
words!(Operation {
    Copy = "copy",
    Move = "move",
    Link = "link",
    Trash = "trash",
    Delete = "delete",
    Restore = "restore",
    Create = "create",
    Rename = "rename",
    BulkRename = "bulk-rename",
    Undo = "undo",
    Open = "open",
    Action = "action",
    /// A file dialog and its answer.
    Dialog = "dialog",
});
words!(Outcome { Done = "done", Failed = "failed", Cancelled = "cancelled" });
words!(
    /// What the user waits for.
    Wait {
        Navigation = "navigation",
        Folder = "preview-folder",
        Image = "preview-image",
        Video = "preview-video",
        Archive = "preview-archive",
        Document = "preview-document",
        Code = "preview-code",
        Other = "preview-other",
    }
);

impl Wait {
    fn slow(self) -> Duration {
        if self == Self::Navigation { SLOW_NAVIGATION } else { SLOW_PREVIEW }
    }
}

/// The upper ends of the groups that waits are counted in, in milliseconds. A last group has the longer ones.
pub const GROUPS: [u64; 7] = [16, 50, 100, 250, 500, 1000, 2500];

fn millis(time: Duration) -> u64 {
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}

#[derive(Default)]
struct Waits {
    groups: [u64; GROUPS.len() + 1],
    longest: u64,
    failed: u64,
    left: u64,
}

/// What was counted since the last sample.
#[derive(Default)]
struct Counts {
    operations: BTreeMap<Operation, BTreeMap<Outcome, u64>>,
    waits: BTreeMap<Wait, Waits>,
    opened: BTreeMap<WindowKind, u64>,
    stalls: u64,
    stalled_ms: u64,
    longest_stall: u64,
    events: usize,
    more_events: u64,
}

impl Counts {
    fn fill(&self, record: &mut Map<String, Value>) {
        let counted = |counts: &BTreeMap<Outcome, u64>| -> Map<String, Value> {
            counts.iter().map(|(outcome, n)| (outcome.word().into(), json!(n))).collect()
        };
        if !self.operations.is_empty() {
            let all: Map<_, _> = self.operations.iter().map(|(what, n)| (what.word().into(), counted(n).into())).collect();
            record.insert("ops".into(), all.into());
        }
        if !self.waits.is_empty() {
            let one = |w: &Waits| json!({ "groups": w.groups, "max": w.longest, "failed": w.failed, "left": w.left });
            let all: Map<_, _> = self.waits.iter().map(|(what, w)| (what.word().into(), one(w))).collect();
            record.insert("waits".into(), all.into());
        }
        if !self.opened.is_empty() {
            let all: Map<_, _> = self.opened.iter().map(|(kind, n)| (kind.word().into(), json!(n))).collect();
            record.insert("opened".into(), all.into());
        }
        if self.stalls > 0 {
            record.insert("stalls".into(), json!({ "n": self.stalls, "ms": self.stalled_ms, "max": self.longest_stall }));
        }
        if self.more_events > 0 {
            record.insert("more".into(), json!(self.more_events));
        }
    }
}

#[derive(Default)]
struct State {
    counts: Counts,
    /// Not written yet.
    events: Vec<Value>,
    windows: BTreeMap<u64, (WindowKind, Renderer)>,
    last_window: u64,
    /// How long windows were drawn by what since the last sample, up to `counted`.
    drawn: BTreeMap<Renderer, Duration>,
    counted: Option<Instant>,
    /// The stall going on has an event of its own, so its end gets one too.
    notes_stall: bool,
    end: Option<End>,
    /// Everything, the end too.
    is_written: bool,
}

/// What the system says about this process at one moment. What it doesn't say is `None`.
struct Reading {
    at: Instant,
    /// Since the computer started, without and with the time it slept.
    awake: Duration,
    whole: Duration,
    processor: Duration,
}

fn clock(id: ClockId) -> Duration {
    let now = clock_gettime(id);
    Duration::new(u64::try_from(now.tv_sec).unwrap_or(0), u32::try_from(now.tv_nsec).unwrap_or(0))
}

impl Reading {
    fn now() -> Self {
        Self {
            at: Instant::now(),
            awake: clock(ClockId::Monotonic),
            whole: clock(ClockId::Boottime),
            processor: clock(ClockId::ProcessCPUTime),
        }
    }
}

/// A number of KiB from /proc/self/status.
fn memory(status: &str, name: &str) -> Option<u64> {
    let line = status.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))?;
    line.trim().strip_suffix(" kB")?.parse().ok()
}

fn epoch() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| i64::try_from(since.as_secs()).unwrap_or(0))
}

struct Shared {
    state: Mutex<State>,
    news: Condvar,
    store: Mutex<Store>,
    last: Mutex<Reading>,
    frames: AtomicU64,
    began: Instant,
    minute: Duration,
    /// The log already has that nothing can be written.
    complained: OnceLock<()>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How the program ended, for [`finish`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Status(i32),
    /// Something called exit() before `main` returned.
    Early,
}

#[derive(Clone)]
struct Recorder(Arc<Shared>);

impl Recorder {
    fn new(folder: PathBuf, mode: Mode, minute: Duration) -> Self {
        let session = (epoch(), std::process::id());
        let header = json!({
            "e": "session", "t": session.0, "pid": session.1, "version": logging::version(), "mode": mode.word(),
            "boot": store::boot(),
        });
        let store = Store::new(folder, session, header, logging::publish_diagnostics);
        let recorder = Self(Arc::new(Shared {
            state: Mutex::default(),
            news: Condvar::new(),
            store: Mutex::new(store),
            last: Mutex::new(Reading::now()),
            frames: AtomicU64::new(0),
            began: Instant::now(),
            minute,
            complained: OnceLock::new(),
        }));
        // Right away, so that a session that breaks off in its first minute is known too.
        locked(&recorder.0.state).events.push(json!({ "e": "begin", "t": session.0 }));
        recorder
    }

    fn start(folder: PathBuf, mode: Mode, minute: Duration) -> std::io::Result<Self> {
        let recorder = Self::new(folder, mode, minute);
        let writer = recorder.clone();
        std::thread::Builder::new().name("diagnostics".into()).spawn(move || writer.serve())?;
        Ok(recorder)
    }

    fn serve(&self) {
        loop {
            let mut state = locked(&self.0.state);
            let (is_due, end) = loop {
                let left = self.0.minute.saturating_sub(locked(&self.0.last).at.elapsed());
                if left.is_zero() || state.end.is_some() || !state.events.is_empty() {
                    break (left.is_zero(), state.end);
                }
                state = self.0.news.wait_timeout(state, left).unwrap_or_else(PoisonError::into_inner).0;
            };
            let mut lines = std::mem::take(&mut state.events);
            if is_due || end.is_some() {
                lines.push(self.sample(&mut state));
            }
            drop(state);
            lines.extend(end.map(|end| match end {
                End::Status(status) => json!({ "e": "end", "t": epoch(), "status": status }),
                End::Early => json!({ "e": "end", "t": epoch(), "early": true }),
            }));
            self.write(&lines);
            if end.is_some() {
                locked(&self.0.state).is_written = true;
                self.0.news.notify_all();
                return;
            }
        }
    }

    fn sample(&self, state: &mut State) -> Value {
        let now = Reading::now();
        let last = std::mem::replace(&mut *locked(&self.0.last), now);
        let now = locked(&self.0.last);
        let awake = now.awake.saturating_sub(last.awake);
        let asleep = now.whole.saturating_sub(last.whole).saturating_sub(awake);
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        state.count_drawn();
        let drawn: BTreeMap<_, _> =
            std::mem::take(&mut state.drawn).iter().map(|(by, time)| (by.word(), millis(*time))).collect();
        let mut windows = BTreeMap::new();
        for (_, renderer) in state.windows.values() {
            *windows.entry(renderer.word()).or_insert(0) += 1;
        }
        let mut record = json!({
            "e": "minute", "t": epoch(), "awake_ms": millis(awake), "asleep_ms": millis(asleep),
            "cpu_ms": millis(now.processor.saturating_sub(last.processor)),
            "rss_kib": memory(&status, "VmRSS"), "swap_kib": memory(&status, "VmSwap"),
            "frames": self.0.frames.swap(0, Ordering::Relaxed), "windows": windows, "drawn_ms": drawn,
        });
        if let Some(record) = record.as_object_mut() {
            std::mem::take(&mut state.counts).fill(record);
        }
        record
    }

    fn write(&self, lines: &[Value]) {
        if let Err(e) = locked(&self.0.store).write(lines, epoch())
            && self.0.complained.set(()).is_ok()
        {
            logging::warning(&format!("can't write diagnostics: {}", crate::os_message(&e)));
        }
    }

    fn change(&self, change: impl FnOnce(&mut State)) {
        let mut state = locked(&self.0.state);
        change(&mut state);
        let has_news = !state.events.is_empty();
        drop(state);
        if has_news {
            self.0.news.notify_one();
        }
    }

    fn up(&self) -> u64 {
        millis(self.0.began.elapsed())
    }

    /// The thread that writes does so now too, so that a disk that hangs can't hold up the end of the program.
    fn finish(&self, end: End) {
        let mut state = locked(&self.0.state);
        if state.end.is_some() {
            return;
        }
        state.end = Some(end);
        self.0.news.notify_all();
        let waited = self.0.news.wait_timeout_while(state, LAST_WAIT, |state| !state.is_written);
        drop(waited.unwrap_or_else(PoisonError::into_inner));
    }
}

impl State {
    /// Call it before a window comes, goes or changes.
    fn count_drawn(&mut self) {
        let now = Instant::now();
        let time = self.counted.replace(now).map_or(Duration::ZERO, |then| now.saturating_duration_since(then));
        for (_, renderer) in self.windows.values() {
            *self.drawn.entry(*renderer).or_default() += time;
        }
    }

    /// For what can come in floods.
    fn event(&mut self, event: Value) {
        if self.counts.events < MOST_EVENTS {
            self.counts.events += 1;
            self.events.push(event);
        } else {
            self.counts.more_events += 1;
        }
    }
}

static RECORDER: OnceLock<Recorder> = OnceLock::new();

/// Begins recording this process, once. Until then, and if it never is, everything else here does nothing.
pub fn start(folder: &Path, mode: Mode) {
    if RECORDER.get().is_some() {
        return;
    }
    match Recorder::start(folder.to_owned(), mode, MINUTE) {
        Ok(recorder) => drop(RECORDER.set(recorder)),
        Err(e) => logging::warning(&format!("can't record diagnostics: {}", crate::os_message(&e))),
    }
}

pub fn is_on() -> bool {
    RECORDER.get().is_some()
}

/// For a process that records nothing: removes what has become too old.
pub fn prune(folder: &Path) {
    store::prune_if_there(folder, epoch());
}

/// What `scout --diagnostics` prints about the last `days` days.
pub fn report(folder: &Path, shown: &str, days: i64) -> String {
    prune(folder);
    summary::summary(folder, shown, days, epoch(), &jiff::tz::TimeZone::system())
}

/// Writes what is left. Nothing is recorded afterwards.
pub fn finish(end: End) {
    if let Some(recorder) = RECORDER.get() {
        recorder.finish(end);
    }
}

pub fn operation(what: Operation, outcome: Outcome) {
    if let Some(recorder) = RECORDER.get() {
        recorder.change(|state| *state.counts.operations.entry(what).or_default().entry(outcome).or_default() += 1);
    }
}

/// Times one thing the user waits for. Costs nothing while nothing is recorded.
#[derive(Clone, Copy, Debug)]
pub struct Timer(Option<Instant>);

impl Timer {
    pub fn start() -> Self {
        Self(is_on().then(Instant::now))
    }

    /// It is there, or it failed.
    pub fn done(self, what: Wait, worked: bool) {
        self.record(|state, took| state.waited(what, took, if worked { Outcome::Done } else { Outcome::Failed }));
    }

    /// The user went on before it was there.
    pub fn left(self, what: Wait) {
        self.record(|state, took| state.waited(what, took, Outcome::Cancelled));
    }

    fn record(self, record: impl FnOnce(&mut State, Duration)) {
        if let (Some(began), Some(recorder)) = (self.0, RECORDER.get()) {
            recorder.change(|state| record(state, began.elapsed()));
        }
    }
}

impl State {
    fn waited(&mut self, what: Wait, took: Duration, outcome: Outcome) {
        let ms = millis(took);
        let waits = self.counts.waits.entry(what).or_default();
        match outcome {
            Outcome::Done => {
                waits.groups[GROUPS.iter().position(|most| ms <= *most).unwrap_or(GROUPS.len())] += 1;
                waits.longest = waits.longest.max(ms);
            }
            Outcome::Failed => waits.failed += 1,
            Outcome::Cancelled => waits.left += 1,
        }
        if took > what.slow() {
            self.event(json!({ "e": "slow", "t": epoch(), "what": what.word(), "ms": ms, "outcome": outcome.word() }));
        }
    }
}

/// The UI thread has been busy for [`STALL`] and still is. `phase` is what it was doing.
pub fn stall_began(phase: &'static str) {
    if let Some(recorder) = RECORDER.get() {
        recorder.stall_began(phase);
    }
}

/// It goes on, after so long.
pub fn stall_ended(phase: &'static str, took: Duration) {
    if let Some(recorder) = RECORDER.get() {
        recorder.stall_ended(phase, took);
    }
}

impl Recorder {
    fn stall_began(&self, phase: &'static str) {
        self.change(|state| {
            let before = state.events.len();
            state.event(json!({ "e": "stalling", "t": epoch(), "phase": phase }));
            state.notes_stall = state.events.len() > before;
        });
    }

    fn stall_ended(&self, phase: &'static str, took: Duration) {
        let (ms, up) = (millis(took), self.up());
        self.change(|state| {
            state.counts.stalls += 1;
            state.counts.stalled_ms += ms;
            state.counts.longest_stall = state.counts.longest_stall.max(ms);
            if std::mem::take(&mut state.notes_stall) {
                state.events.push(json!({ "e": "stall", "t": epoch(), "phase": phase, "ms": ms, "up_ms": up }));
            }
        });
    }
}

/// Rune reported a problem with drawing, by a name fixed in Rune. It repeats each only so often, so all are written.
pub fn drawing_problem(code: &'static str, severity: &'static str) {
    if let Some(recorder) = RECORDER.get() {
        recorder.change(|state| state.events.push(json!({ "e": "drawing", "t": epoch(), "code": code, "severity": severity })));
    }
}

/// Called while a panic is reported, so it never waits for a lock.
pub(crate) fn panicked() {
    let Some(recorder) = RECORDER.get() else { return };
    if let Ok(mut state) = recorder.0.state.try_lock() {
        state.event(json!({ "e": "panic", "t": epoch() }));
        drop(state);
        recorder.0.news.notify_one();
    }
}

/// A window there is, until it is dropped.
pub struct Window {
    recorder: Recorder,
    number: u64,
    renderer: Renderer,
}

/// `None` while nothing is recorded.
pub fn window(kind: WindowKind) -> Option<Window> {
    RECORDER.get().map(|recorder| recorder.window(kind))
}

impl Recorder {
    fn window(&self, kind: WindowKind) -> Window {
        let mut state = locked(&self.0.state);
        state.count_drawn();
        state.last_window += 1;
        let number = state.last_window;
        state.windows.insert(number, (kind, Renderer::Unknown));
        *state.counts.opened.entry(kind).or_default() += 1;
        drop(state);
        Window { recorder: self.clone(), number, renderer: Renderer::Unknown }
    }
}

impl Window {
    /// It drew a picture with this.
    pub fn drew(&mut self, renderer: Renderer) {
        self.recorder.0.frames.fetch_add(1, Ordering::Relaxed);
        let before = std::mem::replace(&mut self.renderer, renderer);
        if before == renderer {
            return;
        }
        self.recorder.change(|state| {
            state.count_drawn();
            let Some((kind, now)) = state.windows.get_mut(&self.number) else { return };
            *now = renderer;
            let window = kind.word();
            state.events.push(json!({
                "e": "renderer", "t": epoch(), "window": window, "from": before.word(), "to": renderer.word(),
            }));
        });
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let mut state = locked(&self.recorder.0.state);
        state.count_drawn();
        state.windows.remove(&self.number);
    }
}

/// The line the crash handler adds, without the time it can't format. See `logging::crash`.
pub(crate) fn signal_record(line: &mut impl std::fmt::Write, signal: i32, epoch: i64) {
    let _ = writeln!(line, "{{\"e\":\"signal\",\"t\":{epoch},\"n\":{signal}}}");
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn records(folder: &Path) -> Vec<Value> {
        let mut records = Vec::new();
        for file in fs::read_dir(folder).into_iter().flatten().flatten() {
            let text = fs::read_to_string(file.path()).unwrap();
            records.extend(text.lines().map(|line| serde_json::from_str(line).unwrap()));
        }
        records
    }

    fn of_kind<'a>(records: &'a [Value], kind: &str) -> Vec<&'a Value> {
        records.iter().filter(|r| r["e"] == kind).collect()
    }

    fn until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "never happened: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn samples_come_without_any_event_and_the_end_is_written() {
        let root = tempfile::tempdir().unwrap();
        let recorder = Recorder::start(root.path().into(), Mode::Window, Duration::from_millis(40)).unwrap();
        until("three samples", || of_kind(&records(root.path()), "minute").len() >= 3);
        recorder.finish(End::Status(0));
        recorder.finish(End::Early);
        let all = records(root.path());
        assert_eq!(all[0]["e"], "session");
        assert_eq!(all[0]["version"], logging::version());
        let minute = of_kind(&all, "minute")[1];
        assert!(minute["rss_kib"].as_u64().unwrap() > 0 && minute["awake_ms"].as_u64().unwrap() >= 40, "{minute}");
        assert_eq!((&minute["windows"], &minute["frames"]), (&json!({}), &json!(0)));
        assert_eq!(all.last().unwrap()["status"], 0);
        assert_eq!(of_kind(&all, "end").len(), 1);
    }

    #[test]
    fn an_event_is_written_at_once_and_counts_wait() {
        let root = tempfile::tempdir().unwrap();
        let recorder = Recorder::start(root.path().into(), Mode::Window, MINUTE).unwrap();
        recorder.change(|s| s.waited(Wait::Navigation, Duration::from_millis(20), Outcome::Done));
        recorder.stall_began("layout");
        until("the stall", || !of_kind(&records(root.path()), "stalling").is_empty());
        assert!(of_kind(&records(root.path()), "minute").is_empty());
        recorder.stall_ended("layout", Duration::from_millis(340));
        recorder.change(|s| s.waited(Wait::Image, Duration::from_millis(501), Outcome::Done));
        recorder.change(|s| s.waited(Wait::Image, Duration::from_secs(9), Outcome::Cancelled));
        recorder.change(|s| s.waited(Wait::Image, Duration::from_millis(1), Outcome::Failed));
        recorder.finish(End::Early);
        let all = records(root.path());
        assert_eq!(of_kind(&all, "stall")[0]["ms"], 340);
        assert_eq!(of_kind(&all, "slow").len(), 2);
        let minute = of_kind(&all, "minute")[0];
        assert_eq!(minute["stalls"], json!({ "n": 1, "ms": 340, "max": 340 }));
        assert_eq!(minute["waits"]["navigation"]["groups"], json!([0, 1, 0, 0, 0, 0, 0, 0]));
        let images = json!({ "groups": [0, 0, 0, 0, 0, 1, 0, 0], "max": 501, "failed": 1, "left": 1 });
        assert_eq!(minute["waits"]["preview-image"], images);
        assert_eq!(all.last().unwrap()["early"], true);
    }

    #[test]
    fn a_flood_of_events_is_only_counted() {
        let root = tempfile::tempdir().unwrap();
        let recorder = Recorder::start(root.path().into(), Mode::Window, MINUTE).unwrap();
        for _ in 0..1000 {
            recorder.stall_began("view");
            recorder.stall_ended("view", Duration::from_millis(150));
        }
        let mut window = recorder.window(WindowKind::Files);
        window.drew(Renderer::Processor);
        recorder.finish(End::Status(0));
        let all = records(root.path());
        assert_eq!((of_kind(&all, "stalling").len(), of_kind(&all, "stall").len()), (MOST_EVENTS, MOST_EVENTS));
        assert_eq!(of_kind(&all, "renderer").len(), 1, "what draws the window is always there");
        let minute = of_kind(&all, "minute")[0];
        assert_eq!((&minute["stalls"]["n"], &minute["more"]), (&json!(1000), &json!(1000 - MOST_EVENTS)));
    }

    #[test]
    fn windows_say_what_draws_them() {
        let root = tempfile::tempdir().unwrap();
        let recorder = Recorder::start(root.path().into(), Mode::Service, MINUTE).unwrap();
        let (mut first, second) = (recorder.window(WindowKind::Files), recorder.window(WindowKind::Dialog));
        for renderer in [Renderer::Processor, Renderer::Processor, Renderer::Gpu] {
            first.drew(renderer);
            std::thread::sleep(Duration::from_millis(if renderer == Renderer::Processor { 50 } else { 1 }));
        }
        let sample = recorder.sample(&mut locked(&recorder.0.state));
        assert_eq!(sample["windows"], json!({ "gpu": 1, "unknown": 1 }));
        assert_eq!((&sample["frames"], &sample["opened"]), (&json!(3), &json!({ "files": 1, "dialog": 1 })));
        let drawn = |by: &str| sample["drawn_ms"][by].as_u64().unwrap();
        assert!(drawn("processor") >= 100 && drawn("gpu") < drawn("processor") && drawn("unknown") >= 101, "{sample}");
        drop((first, second));
        recorder.finish(End::Status(0));
        let all = records(root.path());
        let changes: Vec<_> = of_kind(&all, "renderer").iter().map(|r| (r["from"].clone(), r["to"].clone())).collect();
        assert_eq!(changes, [(json!("unknown"), json!("processor")), (json!("processor"), json!("gpu"))]);
        assert_eq!(of_kind(&all, "minute").last().unwrap()["windows"], json!({}));
    }

    #[test]
    fn what_the_system_does_not_say_is_not_zero() {
        assert_eq!(memory("Name:\tscout\nVmRSS:\t  1234 kB\n", "VmRSS"), Some(1234));
        assert_eq!(memory("VmRSS:\t  0 kB\n", "VmRSS"), Some(0));
        assert_eq!(memory("VmRSSx:\t  5 kB\n", "VmRSS"), None);
        assert_eq!(json!({ "rss": memory("", "VmRSS") }), json!({ "rss": null }));
    }

    #[test]
    fn a_disk_that_cannot_be_written_to_stops_nothing() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("file"), "").unwrap();
        let recorder = Recorder::start(root.path().join("file/below"), Mode::Window, Duration::from_millis(5)).unwrap();
        for _ in 0..100 {
            recorder.stall_ended("view", Duration::from_millis(150));
            std::thread::sleep(Duration::from_millis(1));
        }
        recorder.finish(End::Status(0));
        assert!(recorder.0.complained.get().is_some());
    }

    #[test]
    fn the_end_does_not_wait_for_a_disk_that_hangs() {
        let root = tempfile::tempdir().unwrap();
        let recorder = Recorder::start(root.path().into(), Mode::Window, MINUTE).unwrap();
        // The thread that writes waits for this as it would for the disk.
        let writing = locked(&recorder.0.store);
        let began = Instant::now();
        recorder.finish(End::Status(0));
        assert!((LAST_WAIT..LAST_WAIT * 10).contains(&began.elapsed()));
        drop(writing);
        until("the end after all", || of_kind(&records(root.path()), "end").len() == 1);
    }

    #[test]
    fn nothing_happens_while_it_is_off() {
        assert!(!is_on());
        operation(Operation::Copy, Outcome::Done);
        let timer = Timer::start();
        assert!(timer.0.is_none());
        timer.done(Wait::Navigation, true);
        stall_began("view");
        panicked();
        assert!(window(WindowKind::Files).is_none());
        finish(End::Status(0));
    }
}
