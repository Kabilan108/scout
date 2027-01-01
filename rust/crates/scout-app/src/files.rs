//! Copying, moving, trashing, creating and undoing. Qt source: yank to confirmDelete, undo to applyRenames in mainwindow.cpp.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::hash::{BuildHasher, RandomState};
use std::io::ErrorKind;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rune::{ClipboardOffer, Tx};
use scout_core::chooser::clean_path;
use scout_core::clipboard::{ClipboardFiles, GNOME_COPIED, KDE_CUT, PLAIN, URI_LIST};
use scout_core::commands::expand_home;
use scout_core::diagnostics::{self, Operation, Outcome};
use scout_core::entry::{EntryKind, FileEntry};
use scout_core::fileops::{
    self, Job, RECOVERY_NEEDED, Task, TaskId, TaskKind, TaskState, busy_message, busy_rename, busy_with, rename_no_replace,
    rename_unchanged,
};
use scout_core::undo::{FileStamp, UndoAction};
use scout_core::{display_name, logging, os_message};

use crate::navigation::Slot;
use crate::overlays::{TaskHooks, TaskRow};
use crate::prompt::{Item, Question, SHOWN, Spec};
use crate::status::{Level, count};
use crate::window::Scout;

pub(crate) const PLAIN_UTF8: &str = "text/plain;charset=utf-8";

/// Marks what this window put on the clipboard.
const OWN: &str = "application/x-scout-window";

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
    /// A cut was pasted, so the clipboard offer has nothing more to give.
    pasted: Arc<AtomicBool>,
    /// The number of the last clipboard offer, and its mark while it is still on the clipboard.
    offer: u64,
    own_mark: Option<[u8; 8]>,
    /// The number of the last paste.
    paste: u64,
    /// It is reading the clipboard, and since when. Keys wait for it.
    reading_since: Option<f64>,
    quit_armed: Option<f64>,
}

/// A paste that is reading the clipboard.
struct Reading {
    id: u64,
    into: PathBuf,
    link: bool,
    offered: Vec<String>,
    read: HashMap<&'static str, Option<Vec<u8>>>,
    /// The list of files was the same before and after reading that it was cut.
    confirmed: bool,
}

impl Reading {
    fn has(&self, format: &str) -> Option<&[u8]> {
        self.read.get(format)?.as_deref()
    }

    fn files(&self) -> Option<ClipboardFiles> {
        self.files_in(&[GNOME_COPIED, URI_LIST, KDE_CUT, PLAIN, PLAIN_UTF8])
    }

    fn files_in(&self, formats: &[&str]) -> Option<ClipboardFiles> {
        ClipboardFiles::decode(&mut |format| self.has(format).filter(|_| formats.contains(&format)).map(<[u8]>::to_vec))
    }

    fn next(&self) -> Option<&'static str> {
        let unread = |format: &'static str| {
            (self.offered.iter().any(|o| o == format) && !self.read.contains_key(format)).then_some(format)
        };
        if let Some(format) = unread(GNOME_COPIED) {
            return Some(format);
        }
        if self.files_in(&[GNOME_COPIED]).is_some() {
            return None;
        }
        if let Some(format) = unread(URI_LIST) {
            return Some(format);
        }
        match self.files_in(&[URI_LIST, KDE_CUT]) {
            Some(files) if files.cut && !self.confirmed => Some(URI_LIST),
            Some(_) => unread(KDE_CUT),
            None if self.files().is_some() => None,
            None if self.has(PLAIN_UTF8).is_some() => unread(OWN),
            None => unread(PLAIN_UTF8).or_else(|| unread(PLAIN)).or_else(|| unread(OWN)),
        }
    }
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

    pub(crate) fn cancel(&self) {
        self.running().for_each(Task::cancel);
    }

    pub(crate) fn reading_since(&self) -> Option<f64> {
        self.reading_since
    }

    pub fn is_idle(&self) -> bool {
        self.reading_since.is_none() && self.running().next().is_none()
    }

    /// Waits for what was cancelled to stop, so that no half-made copy is left behind.
    pub(crate) fn wait(&self) {
        let end = Instant::now() + LAST_WAIT;
        for task in self.running() {
            if task.wait(end.saturating_duration_since(Instant::now())).is_none() {
                logging::warning(&format!("still running at the end: {}", task.title()));
            }
        }
    }
}

/// Also when the display is lost, and the window goes without closing.
impl Drop for Files {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// For the end of the program. Everything should have been cancelled by now.
pub(crate) fn wait_for_tasks() {
    if !fileops::wait_for_all(LAST_WAIT) {
        logging::warning("file tasks are still running at the end");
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

/// The name to give a file after `typed` was put in place of `old`, which the prompt shows with U+FFFD for bytes that
/// aren't UTF-8. Those bytes stay wherever the text around them wasn't changed.
fn typed_over(old: &OsStr, typed: &str) -> OsString {
    let mut shown: Vec<(char, &[u8])> = Vec::new();
    for chunk in old.as_bytes().utf8_chunks() {
        shown.extend(chunk.valid().char_indices().map(|(i, c)| (c, &chunk.valid().as_bytes()[i..i + c.len_utf8()])));
        if !chunk.invalid().is_empty() {
            shown.push((char::REPLACEMENT_CHARACTER, chunk.invalid()));
        }
    }
    let typed: Vec<char> = typed.chars().collect();
    let head = shown.iter().zip(&typed).take_while(|((old, _), new)| old == *new).count();
    let (rest, new) = (&shown[head..], &typed[head..]);
    let tail = rest.iter().rev().zip(new.iter().rev()).take_while(|((old, _), new)| old == *new).count();
    let mut name: Vec<u8> = shown[..head].iter().flat_map(|(_, bytes)| *bytes).copied().collect();
    name.extend(new[..new.len() - tail].iter().collect::<String>().bytes());
    name.extend(rest[rest.len() - tail..].iter().flat_map(|(_, bytes)| *bytes));
    OsString::from_vec(name.trim_ascii().to_vec())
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
        self.files.pasted = Arc::default();
        let offer = self.files.register.encode().into_iter().fold(ClipboardOffer::new(), |offer, (format, bytes)| {
            let (pasted, bytes) = (Arc::clone(&self.files.pasted), Arc::<[u8]>::from(bytes));
            let read = move || (!pasted.load(Ordering::Relaxed)).then(|| bytes.to_vec());
            let offer = if format == PLAIN { offer.mime_lazy(PLAIN_UTF8, read.clone()) } else { offer };
            offer.mime_lazy(format, read)
        });
        self.offer_clipboard(offer, tx);
        self.marks.clear();
        self.info(message, tx);
    }

    /// Everything scout copies goes through here, so that it notices when another program copies something.
    pub(crate) fn offer_clipboard(&mut self, offer: ClipboardOffer, tx: &mut Tx) {
        self.files.offer += 1;
        let (number, handle) = (self.files.offer, self.handle.clone());
        self.files.own_mark = Some(RandomState::new().hash_one(number).to_ne_bytes());
        let offer = offer.mime(OWN, self.files.own_mark.unwrap_or_default());
        tx.copy_formats(offer.on_lost(move || handle.update_if(move |s, _| s.clipboard_taken(number))));
    }

    fn clipboard_taken(&mut self, number: u64) -> bool {
        if number != self.files.offer {
            return false;
        }
        self.files.own_mark = None;
        !std::mem::take(&mut self.files.register).paths.is_empty()
    }

    /// `pp` and `pl`, into the folder that shows now.
    pub(crate) fn paste(&mut self, link: bool, tx: &mut Tx) {
        self.settle(tx);
        self.paste_into(self.current.path.clone(), link, tx);
    }

    fn paste_into(&mut self, into: PathBuf, link: bool, tx: &mut Tx) {
        self.files.reading_since = Some(tx.clock());
        self.files.paste += 1;
        let id = self.files.paste;
        tx.clipboard_formats(move |s: &mut Self, offered, tx| {
            s.read_clipboard(Reading { id, into, link, offered, read: HashMap::new(), confirmed: false }, tx);
        });
    }

    /// One format after another, as few as will do. Another program can copy something between two of them.
    fn read_clipboard(&mut self, mut reading: Reading, tx: &mut Tx) {
        if reading.id != self.files.paste {
            return;
        }
        let Some(format) = reading.next() else {
            // Text of ours that names no file, such as a file's name, leaves what was cut or copied before.
            let own = self.files.own_mark.is_some_and(|mark| reading.has(OWN) == Some(&mark));
            let register = Some(self.files.register.clone()).filter(|r| own && !r.paths.is_empty());
            return self.paste_read(reading.files().or(register), &reading, tx);
        };
        tx.read_clipboard_format(format, move |s: &mut Self, bytes, tx| {
            match reading.read.insert(format, bytes.clone()) {
                None => {}
                Some(before) if before == bytes => reading.confirmed = true,
                Some(_) if reading.id == s.files.paste => return s.paste_into(reading.into, reading.link, tx),
                Some(_) => {}
            }
            s.read_clipboard(reading, tx);
        });
    }

    fn paste_read(&mut self, files: Option<ClipboardFiles>, reading: &Reading, tx: &mut Tx) {
        self.files.reading_since = None;
        match files {
            Some(files) => self.paste_files(files, &reading.into, reading.link, tx),
            None => self.error("nothing to paste", tx),
        }
        self.replay_keys(tx);
    }

    fn paste_files(&mut self, files: ClipboardFiles, into: &Path, link: bool, tx: &mut Tx) {
        let kind = match (link, files.cut) {
            (true, _) => TaskKind::Link,
            (false, true) => TaskKind::Move,
            (false, false) => TaskKind::Copy,
        };
        self.start_transfer(kind, files.paths, into, tx);
        if kind == TaskKind::Move {
            self.files.register = ClipboardFiles::default();
            // Clearing the clipboard could wipe what another program copied just now.
            self.files.pasted.store(true, Ordering::Relaxed);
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
            let title = self.run_task(job, None, tx).title();
            self.info(format!("{title}…"), tx);
        }
    }

    fn run_task(&mut self, job: Job, recorded: Option<Vec<FileStamp>>, tx: &mut Tx) -> Task {
        let handle = self.handle.clone();
        let changed = move || handle.update_if(Self::tasks_advanced);
        let task = match recorded {
            Some(recorded) => Task::start_undo(job, recorded, changed),
            None => Task::start(job, changed),
        };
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
            items: self.items_about(&sources),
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

    /// The rows of a question. Those after the ones shown are only counted.
    pub(crate) fn items_about(&self, paths: &[PathBuf]) -> Vec<Item> {
        let paths = paths.iter().enumerate();
        paths.map(|(i, path)| if i < SHOWN + 1 { self.item_about(path) } else { Item::default() }).collect()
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
        // Files that are moved back count as their own operation too.
        let worked = undone.problem().is_none() && undone.action.is_some();
        diagnostics::operation(Operation::Undo, if worked { Outcome::Done } else { Outcome::Failed });
        if let Some(problem) = undone.problem() {
            self.error(problem, tx);
        }
        let message = undone.message().unwrap_or_default();
        match undone.action {
            None => {}
            Some(UndoAction::Run(job, stamps)) => {
                let task = self.run_task(job, Some(stamps), tx);
                self.undo_stack.mark_undo_task(task.id());
                self.info(message, tx);
            }
            Some(UndoAction::Rename(renames, stamps)) => {
                let worked = self.apply_renames(&renames, &stamps, false, tx);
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
        let Some(entry) = self.target_entry() else { return };
        let from = entry.path.clone();
        if !name.is_empty() {
            self.rename_to(&from, &expand_home(name, &self.places.home), tx);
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
                let name = typed_over(from.file_name().unwrap_or_default(), &answer.text);
                if name.is_empty() || answer.text == old {
                    return;
                }
                let to = name.to_str().map_or_else(|| name.clone().into(), |name| expand_home(name, &s.places.home));
                if s.rename_to(&from, &to, tx) {
                    s.say(Level::Success, format!("renamed to {}", display_name(&name)), tx);
                }
            })),
            ..Spec::default()
        };
        self.open_prompt(spec, tx);
    }

    /// `to` counts from the folder `from` is in, whatever shows by now.
    fn rename_to(&mut self, from: &Path, to: &Path, tx: &mut Tx) -> bool {
        let worked = self.try_rename(from, to, tx);
        diagnostics::operation(Operation::Rename, if worked { Outcome::Done } else { Outcome::Failed });
        worked
    }

    fn try_rename(&mut self, from: &Path, to: &Path, tx: &mut Tx) -> bool {
        let to = clean_path(&from.parent().unwrap_or(from).join(to));
        if let Some((_, busy)) = busy_rename(&[(from.to_owned(), to.clone())]) {
            self.error(busy_message(&format!("rename {}", base_name(from)), busy), tx);
            return false;
        }
        let renamed = if to == from { Err(ErrorKind::AlreadyExists.into()) } else { rename_no_replace(from, &to) };
        if let Err(e) = renamed {
            let taken = e.kind() == ErrorKind::AlreadyExists;
            let problem =
                if taken { format!("{} already exists", base_name(&to)) } else { format!("rename failed: {}", os_message(&e)) };
            self.error(problem, tx);
            return false;
        }
        self.undo_stack.record_renames(&[(from.to_owned(), to.clone())]);
        if to.parent() == Some(&self.current.path) {
            self.select_when_listed(&to);
        } else {
            self.list(Slot::Current);
        }
        true
    }

    /// `a`
    pub(crate) fn ask_to_create(&mut self, tx: &mut Tx) {
        self.ask_for_name("create", "name, or name/ for a folder", |s, name, tx| s.create(name, tx), tx);
    }
    /// `A`
    pub(crate) fn ask_to_create_folder(&mut self, tx: &mut Tx) {
        let create = |s: &mut Self, name: &str, tx: &mut Tx| {
            if !name.trim().is_empty() {
                s.create(&format!("{}/", name.trim()), tx);
            }
        };
        self.ask_for_name("create folder", "name", create, tx);
    }

    fn ask_for_name(&mut self, label: &str, placeholder: &str, create: fn(&mut Self, &str, &mut Tx), tx: &mut Tx) {
        let spec = Spec {
            label: label.into(),
            placeholder: placeholder.into(),
            hint: "Enter create · Esc cancel".into(),
            on_accept: Some(Rc::new(move |s, answer, tx| create(s, &answer.text, tx))),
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
        if path.symlink_metadata().is_err()
            && let Some(busy) = busy_with(&path)
        {
            return self.error(busy_message(&format!("create {shown}"), busy), tx);
        }
        let created = fileops::create(&path, name.ends_with('/'));
        diagnostics::operation(Operation::Create, if created.is_ok() { Outcome::Done } else { Outcome::Failed });
        match created {
            Ok(()) => {
                let first = path.ancestors().find(|p| p.parent() == Some(&self.current.path)).map(Path::to_owned);
                match first {
                    Some(first) => self.select_when_listed(&first),
                    None => self.list(Slot::Current),
                }
                self.say(Level::Success, format!("created {shown}"), tx);
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => self.error(format!("{shown} already exists"), tx),
            Err(e) => {
                logging::error(&format!("could not create {}: {e}", path.display()));
                self.error(format!("could not create {shown}"), tx);
            }
        }
    }

    /// Runs here and not in the background: a window that closed halfway would leave files under temporary names.
    /// `stamps` tell what each was when the renames were checked.
    fn apply_renames(&mut self, renames: &[(PathBuf, PathBuf)], stamps: &[FileStamp], record: bool, tx: &mut Tx) -> bool {
        self.settle(tx);
        let (done, problems) = rename_unchanged(renames, stamps);
        self.renamed(&done, &problems, record, tx)
    }

    /// The question before a bulk rename was answered with yes.
    pub(crate) fn rename_checked(&mut self, renames: &[(PathBuf, PathBuf)], stamps: &[FileStamp], tx: &mut Tx) {
        match busy_rename(renames) {
            Some((from, busy)) => {
                self.error(format!("can't rename {} while {}; nothing renamed", base_name(from), busy.reason()), tx);
            }
            None => {
                self.apply_renames(renames, stamps, true, tx);
            }
        }
    }

    /// Takes in what [`rename_unchanged`] did. Marks, the cursor and undo go along, also with what couldn't be put back.
    /// False, with a message, if something couldn't be renamed.
    pub fn renamed(&mut self, done: &[(PathBuf, PathBuf)], problems: &[String], record: bool, tx: &mut Tx) -> bool {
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
            diagnostics::operation(Operation::BulkRename, if problems.is_empty() { Outcome::Done } else { Outcome::Failed });
            self.undo_stack.record_renames(done);
        }
        if let Some(first) = problems.first() {
            // These stay on screen until dismissed. The card shows the first few if the log has them all.
            let stranded: Vec<&str> =
                problems[1..].iter().map(String::as_str).filter(|problem| problem.starts_with(RECOVERY_NEEDED)).collect();
            if !stranded.is_empty() {
                let logged = stranded.iter().filter(|problem| logging::write(logging::Level::Error, problem)).count();
                let meta = count(stranded.len(), "file");
                let all = if stranded.len() == 1 { "" } else { "all " };
                let in_log = (logged == stranded.len()).then(|| format!("{meta}, {all}listed in scout.log"));
                self.show_failed(&format!("rename failed: {first}"), &meta, in_log, &stranded, tx);
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchanged_bytes_survive_a_rename() {
        let over = |old: &[u8], typed: &str| typed_over(OsStr::from_bytes(old), typed).into_vec();
        assert_eq!(over(b"doc.\xff", "new.\u{fffd}"), b"new.\xff");
        assert_eq!(over(b"\xffa\xfe", "\u{fffd}bc\u{fffd}"), b"\xffbc\xfe");
        assert_eq!(over(b" a\xff ", " a\u{fffd} "), b"a\xff");
        assert_eq!(
            over(b"\xff", "\u{fffd}\u{fffd}"),
            "\u{fffd}".bytes().fold(vec![0xff], |mut v, b| {
                v.push(b);
                v
            })
        );
        assert_eq!(over("ä.txt".as_bytes(), " ö.txt "), "ö.txt".as_bytes());
    }
}
