//! Copying, moving, trashing, creating and undoing. Owner: lead. Qt source: yank to confirmDelete, undo to applyRenames in mainwindow.cpp.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use rune::{ClipboardOffer, Tx};
use scout_core::chooser::clean_path;
use scout_core::clipboard::{ClipboardFiles, GNOME_COPIED, KDE_CUT, PLAIN, URI_LIST};
use scout_core::commands::expand_home;
use scout_core::entry::{EntryKind, FileEntry};
use scout_core::fileops::{self, Job, Task, TaskId, TaskKind, TaskState, rename_all};
use scout_core::undo::UndoAction;
use scout_core::{display_name, logging};

use crate::navigation::Slot;
use crate::overlays::{TaskHooks, TaskRow};
use crate::prompt::{Item, Question, Spec};
use crate::status::{Level, count};
use crate::window::Scout;

pub(crate) const PLAIN_UTF8: &str = "text/plain;charset=utf-8";

/// Quitting twice within this many seconds cancels what is still running.
const QUIT_AGAIN: f64 = 3.0;
/// How long closing waits for cancelled tasks, which may hang on a dead network mount.
const LAST_WAIT: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct Files {
    pub tasks: Vec<Task>,
    /// Their end was reported.
    ended: HashSet<TaskId>,
    /// What `yy` or `dd` took, until something else is copied anywhere.
    pub register: ClipboardFiles,
    /// The number of the last clipboard offer, and whether it is still on the clipboard.
    offer: u64,
    owns_clipboard: bool,
    /// A paste is reading the clipboard, and since when. Keys wait for it.
    reading_since: Option<f64>,
    quit_armed: Option<f64>,
}

impl Files {
    pub fn running(&self) -> impl Iterator<Item = &Task> {
        self.tasks.iter().filter(|t| !self.ended.contains(&t.id()))
    }

    /// "2 tasks 45%"
    pub fn status(&self) -> Option<String> {
        let shares: Vec<f64> = self.running().map(Task::fraction).collect();
        let share = 100.0 * shares.iter().sum::<f64>() / shares.len().max(1) as f64;
        (!shares.is_empty()).then(|| format!("{} {share:.0}%", count(shares.len(), "task")))
    }

    pub(crate) fn is_reading(&self, now: f64) -> bool {
        self.reading_since.is_some_and(|since| now - since < crate::input::PATIENCE)
    }

    pub fn is_idle(&self) -> bool {
        self.reading_since.is_none() && self.running().next().is_none()
    }

    /// Cancels everything and waits for it to stop, so that no half-made copy is left behind.
    pub(crate) fn stop(&mut self) {
        self.running().for_each(Task::cancel);
        let end = Instant::now() + LAST_WAIT;
        for task in self.running() {
            if task.wait(end.saturating_duration_since(Instant::now())).is_none() {
                logging::warning(&format!("still running at the end: {}", task.title()));
            }
        }
    }
}

pub(crate) fn task_hooks() -> TaskHooks {
    TaskHooks {
        list: Rc::new(|s| s.files.tasks.iter().map(TaskRow::of).collect()),
        cancel: Rc::new(|s, id, _| s.files.tasks.iter().filter(|t| t.id() == id).for_each(Task::cancel)),
        clear_finished: Rc::new(|s, _| {
            let ended = std::mem::take(&mut s.files.ended);
            s.files.tasks.retain(|t| !ended.contains(&t.id()));
        }),
    }
}

fn base_name(path: &Path) -> String {
    display_name(path.file_name().unwrap_or(path.as_os_str()))
}

impl Scout {
    /// `yy` and `dd`
    pub(crate) fn yank(&mut self, cut: bool, tx: &mut Tx) {
        self.settle(tx);
        let paths = self.targets();
        if paths.is_empty() {
            return;
        }
        let message = format!("{} {}", if cut { "cut" } else { "copied" }, count(paths.len(), "item"));
        self.files.register = ClipboardFiles { paths, cut };
        let offer = self.files.register.encode().into_iter().fold(ClipboardOffer::new(), |offer, (format, bytes)| {
            let offer = if format == PLAIN { offer.mime(PLAIN_UTF8, bytes.clone()) } else { offer };
            offer.mime(format, bytes)
        });
        self.offer_clipboard(offer, tx);
        self.marks.clear();
        self.info(message, tx);
    }

    /// Everything scout copies goes through here, so that it notices when another program copies something.
    pub(crate) fn offer_clipboard(&mut self, offer: ClipboardOffer, tx: &mut Tx) {
        self.files.offer += 1;
        self.files.owns_clipboard = true;
        let (number, handle) = (self.files.offer, self.handle.clone());
        tx.copy_formats(offer.on_lost(move || handle.update_if(move |s, _| s.clipboard_taken(number))));
    }

    fn clipboard_taken(&mut self, number: u64) -> bool {
        if number != self.files.offer {
            return false;
        }
        self.files.owns_clipboard = false;
        !std::mem::take(&mut self.files.register).paths.is_empty()
    }

    /// `pp` and `pl`, into the folder that shows now.
    pub(crate) fn paste(&mut self, link: bool, tx: &mut Tx) {
        self.settle(tx);
        let into = self.current.path.clone();
        self.files.reading_since = Some(tx.clock());
        tx.clipboard_formats(move |s: &mut Self, offered, tx| {
            let wanted = [GNOME_COPIED, KDE_CUT, URI_LIST, PLAIN, PLAIN_UTF8];
            let wanted = wanted.into_iter().filter(|w| offered.iter().any(|o| o == w)).collect();
            s.read_formats(wanted, HashMap::new(), into, link, tx);
        });
    }

    fn read_formats(
        &mut self,
        mut wanted: Vec<&'static str>,
        mut read: HashMap<&'static str, Vec<u8>>,
        into: PathBuf,
        link: bool,
        tx: &mut Tx,
    ) {
        if let Some(format) = wanted.pop() {
            tx.read_clipboard_format(format, move |s: &mut Self, bytes, tx| {
                read.extend(bytes.map(|bytes| (format, bytes)));
                s.read_formats(wanted, read, into, link, tx);
            });
            return;
        }
        self.files.reading_since = None;
        let files = ClipboardFiles::decode(&mut |format| read.get(format).cloned());
        self.paste_files(files.unwrap_or_else(|| self.files.register.clone()), &into, link, tx);
        self.replay_keys(tx);
    }

    fn paste_files(&mut self, files: ClipboardFiles, into: &Path, link: bool, tx: &mut Tx) {
        if files.paths.is_empty() {
            return self.error("nothing to paste", tx);
        }
        let kind = match (link, files.cut) {
            (true, _) => TaskKind::Link,
            (false, true) => TaskKind::Move,
            (false, false) => TaskKind::Copy,
        };
        self.start_transfer(kind, files.paths, into, tx);
        if kind == TaskKind::Move {
            self.files.register = ClipboardFiles::default();
            if std::mem::take(&mut self.files.owns_clipboard) {
                self.files.offer += 1;
                // The one way Rune has to empty the clipboard.
                tx.copy_secret("", Duration::ZERO);
            }
        }
    }

    /// Starts copying, moving or linking.
    pub fn start_transfer(&mut self, kind: TaskKind, sources: Vec<PathBuf>, into: &Path, tx: &mut Tx) {
        let into = into.to_owned();
        self.start_task(
            match kind {
                TaskKind::Move => Job::Move { sources, into },
                TaskKind::Link => Job::Link { sources, into },
                _ => Job::Copy { sources, into },
            },
            tx,
        );
    }

    fn start_task(&mut self, job: Job, tx: &mut Tx) {
        if !job.sources().is_empty() {
            let title = self.run_task(job, tx).title();
            self.info(format!("{title}…"), tx);
        }
    }

    fn run_task(&mut self, job: Job, tx: &mut Tx) -> Task {
        let handle = self.handle.clone();
        let task = Task::start(job, move || handle.update_if(Self::tasks_advanced));
        self.files.tasks.push(task.clone());
        self.tasks_changed(tx);
        task
    }

    fn tasks_advanced(&mut self, tx: &mut Tx) -> bool {
        tx.instant();
        let ended: Vec<Task> = self.files.running().filter(|t| t.progress().state != TaskState::Running).cloned().collect();
        for task in ended {
            self.files.ended.insert(task.id());
            self.task_ended(&task, tx);
        }
        self.tasks_changed(tx);
        true
    }

    fn task_ended(&mut self, task: &Task, tx: &mut Tx) {
        self.settle(tx);
        let progress = task.progress();
        let level = match progress.state {
            TaskState::Failed => {
                let sources: Vec<String> = task.job().sources().iter().map(|p| p.display().to_string()).collect();
                let (title, errors) = (task.title(), progress.errors.join("\n"));
                logging::error(&format!("task failed: {title} ({})\n{errors}", sources.join(", ")));
                Level::Error
            }
            TaskState::Cancelled => Level::Warning,
            TaskState::Done | TaskState::Running => Level::Success,
        };
        self.say(level, task.summary(), tx);
        self.undo_stack.record_task(task.id(), task.job(), &progress);
        match progress.created.first() {
            Some(first) if first.parent() == Some(&self.current.path) => self.select_when_listed(first),
            _ => self.list(Slot::Current),
        }
        for slot in [Slot::Parent, Slot::Inside] {
            if !self.folder(slot).path.as_os_str().is_empty() {
                self.list(slot);
            }
        }
    }

    /// `dD`
    pub(crate) fn trash_targets(&mut self, tx: &mut Tx) {
        self.settle(tx);
        let sources = self.targets();
        self.marks.clear();
        self.start_task(Job::Trash { sources, trash: self.places.trash.clone() }, tx);
    }

    /// `dX`, after asking.
    pub(crate) fn delete_targets(&mut self, tx: &mut Tx) {
        self.settle(tx);
        let sources = self.targets();
        if sources.is_empty() {
            return;
        }
        let question = Question {
            title: "Delete permanently?".into(),
            meta: format!("{} · skips the trash", count(sources.len(), "item")),
            items: sources.iter().map(|path| self.item_about(path)).collect(),
            body: String::new(),
            yes: "delete".into(),
            accept: Rc::new(move |s, tx| {
                s.marks.clear();
                s.start_task(Job::Delete { sources: sources.clone() }, tx);
            }),
            reject: Some(Rc::new(|s, tx| s.info("delete cancelled", tx))),
        };
        self.ask(question, tx);
    }

    /// A row of a question, which says where the file is unless it is here.
    pub(crate) fn item_about(&self, path: &Path) -> Item {
        Item {
            text: base_name(path),
            icon: Some(FileEntry::stat(path).map_or(EntryKind::File, |e| EntryKind::of(&e))),
            description: path.parent().filter(|p| *p != self.current.path).map(|p| self.tilde(p)).unwrap_or_default(),
            ..Item::default()
        }
    }

    /// `uu`
    pub(crate) fn undo(&mut self, tx: &mut Tx) {
        self.settle(tx);
        let Some(undone) = self.undo_stack.undo() else { return self.info("nothing to undo", tx) };
        if let Some(problem) = undone.problem() {
            self.error(problem, tx);
        }
        let message = undone.message().unwrap_or_default();
        match undone.action {
            None => {}
            Some(UndoAction::Run(job)) => {
                let task = self.run_task(job, tx);
                self.undo_stack.mark_undo_task(task.id());
                self.info(message, tx);
            }
            Some(UndoAction::Rename(renames)) => {
                let worked = self.apply_renames(&renames, false, tx);
                if worked {
                    self.say(Level::Success, message, tx);
                }
            }
        }
    }

    /// `ur`
    pub(crate) fn restore_targets(&mut self, tx: &mut Tx) {
        self.settle(tx);
        match Job::restore_trashed(&self.targets()) {
            Ok(job) => {
                self.marks.clear();
                self.start_task(job, tx);
            }
            Err(problem) => self.error(problem, tx),
        }
    }

    /// After asking.
    pub(crate) fn empty_trash(&mut self, tx: &mut Tx) {
        let inside = |folder: &str| -> Vec<PathBuf> {
            let entries = std::fs::read_dir(self.places.trash.join(folder)).into_iter().flatten();
            entries.flatten().map(|e| e.path()).collect()
        };
        let (mut sources, infos) = (inside("files"), inside("info"));
        let items = sources.len();
        sources.extend(infos);
        if sources.is_empty() {
            return self.info("the trash is empty", tx);
        }
        let question = Question {
            title: "Empty the trash?".into(),
            meta: count(items, "item"),
            items: Vec::new(),
            body: "Everything in the trash is deleted for good.".into(),
            yes: "empty".into(),
            accept: Rc::new(move |s, tx| s.start_task(Job::Delete { sources: sources.clone() }, tx)),
            reject: Some(Rc::new(|s, tx| s.info("trash left alone", tx))),
        };
        self.ask(question, tx);
    }

    /// Asks when `name` is empty.
    pub(crate) fn rename(&mut self, name: &str, tx: &mut Tx) {
        self.settle(tx);
        if name.is_empty() && self.marks.len() > 1 {
            return self.bulk_rename(tx);
        }
        let Some(entry) = self.current.at_cursor() else { return };
        let from = entry.path.clone();
        if !name.is_empty() {
            self.rename_to(&from, name, tx);
            return;
        }
        let old = display_name(&entry.name);
        let stem = old.rfind('.').filter(|&dot| dot > 0 && !entry.is_dir).unwrap_or(old.len());
        let spec = Spec {
            label: "rename".into(),
            hint: "Enter rename · Esc cancel".into(),
            text: old.clone(),
            selection: Some(0..stem),
            on_accept: Some(Rc::new(move |s, answer, tx| {
                let name = answer.text.trim();
                if !name.is_empty() && name != old && s.rename_to(&from, name, tx) {
                    s.say(Level::Success, format!("renamed to {name}"), tx);
                }
            })),
            ..Spec::default()
        };
        self.open_prompt(spec, tx);
    }

    fn rename_to(&mut self, from: &Path, name: &str, tx: &mut Tx) -> bool {
        let to = clean_path(&self.current.path.join(expand_home(name, &self.places.home)));
        let (done, problems) = rename_all(&[(from.to_owned(), to.clone())]);
        if let Some(problem) = problems.into_iter().next() {
            self.error(problem, tx);
            return false;
        }
        self.undo_stack.record_renames(&done);
        self.select_when_listed(&to);
        true
    }

    /// `a`
    pub(crate) fn ask_to_create(&mut self, tx: &mut Tx) {
        self.ask_for_name("", None, tx);
    }
    /// `A`, with the cursor before the "/" that makes it a folder.
    pub(crate) fn ask_to_create_folder(&mut self, tx: &mut Tx) {
        self.ask_for_name("/", Some(0..0), tx);
    }

    fn ask_for_name(&mut self, text: &str, selection: Option<std::ops::Range<usize>>, tx: &mut Tx) {
        let spec = Spec {
            label: "create".into(),
            placeholder: "name, or name/ for a folder".into(),
            hint: "Enter create · Esc cancel".into(),
            text: text.into(),
            selection,
            on_accept: Some(Rc::new(|s, answer, tx| s.create(&answer.text, tx))),
            ..Spec::default()
        };
        self.open_prompt(spec, tx);
    }

    /// A file, or a folder if `name` ends with "/".
    pub(crate) fn create(&mut self, name: &str, tx: &mut Tx) {
        self.settle(tx);
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let path = clean_path(&self.current.path.join(expand_home(name, &self.places.home)));
        let shown = self.tilde(&path);
        match fileops::create(&path, name.ends_with('/')) {
            Ok(()) => {
                let first = path.ancestors().find(|p| p.parent() == Some(&self.current.path)).map(Path::to_owned);
                match first {
                    Some(first) => self.select_when_listed(&first),
                    None => self.list(Slot::Current),
                }
                self.say(Level::Success, format!("created {shown}"), tx);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => self.error(format!("{shown} already exists"), tx),
            Err(e) => {
                logging::error(&format!("could not create {}: {e}", path.display()));
                self.error(format!("could not create {shown}"), tx);
            }
        }
    }

    /// Runs here and not in the background: a window that closed halfway would leave files under temporary names.
    /// Marks and the cursor go along. False, with a message, if something couldn't be renamed.
    pub fn apply_renames(&mut self, renames: &[(PathBuf, PathBuf)], record: bool, tx: &mut Tx) -> bool {
        self.settle(tx);
        let (done, problems) = rename_all(renames);
        let here = self.current.path.clone();
        let under_cursor = self.last_selected.get(&here).map(|name| here.join(name));
        let marked: Vec<&PathBuf> = done.iter().filter(|(from, _)| self.marks.contains(from)).map(|(_, to)| to).collect();
        done.iter().for_each(|(from, _)| self.marks.remove(from));
        self.marks.add(marked.into_iter().cloned());
        match done.iter().find(|(from, to)| Some(from) == under_cursor.as_ref() && to.parent() == Some(&here)) {
            Some((_, to)) => self.select_when_listed(to),
            None => self.list(Slot::Current),
        }
        if record {
            self.undo_stack.record_renames(&done);
        }
        if let Some(first) = problems.first() {
            let more = if problems.len() > 1 { format!(" (+{} more)", problems.len() - 1) } else { String::new() };
            self.error(format!("{first}{more}"), tx);
            return false;
        }
        if record {
            self.say(Level::Success, format!("renamed {}", count(done.len(), "item")), tx);
        }
        true
    }

    /// `q`: with tasks running, only when asked twice.
    pub(crate) fn quit(&mut self, reason: String, tx: &mut Tx) {
        let running = self.files.running().count();
        let now = tx.clock();
        if running > 0 && self.files.quit_armed.is_none_or(|armed| now - armed > QUIT_AGAIN) {
            self.files.quit_armed = Some(now);
            let what = count(running, "task");
            self.say(Level::Warning, format!("{what} still running; quit again to cancel them"), tx);
        } else {
            self.close(reason, tx);
        }
    }
}
