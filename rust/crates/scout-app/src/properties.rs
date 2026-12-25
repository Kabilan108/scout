//! The properties shelf. Owner: U3. Qt source: toggleProperties and updateProperties in mainwindow.cpp, PropertiesShelf in overlays.cpp.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rune::{AppHandle, Tx};
use scout_core::entry::{FileEntry, birth_time, human_size, owner_group, permission_string};
use scout_core::listing::count_tree;
use scout_core::{Cancel, display_name, mime};
use scout_preview::format_time;

use crate::latest::Latest;
use crate::preview::Alarm;
use crate::status::count;
use crate::window::Scout;

/// Between two running totals.
const REPORT: Duration = Duration::from_millis(120);
/// When a description should have begun, in seconds.
const BEGUN: f64 = 0.15;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Content {
    pub title: String,
    /// After the title: the type, or "marked".
    pub meta: String,
    pub rows: Vec<(&'static str, String)>,
}

impl Content {
    pub fn value(&self, label: &str) -> &str {
        self.rows.iter().find(|(l, _)| *l == label).map_or("", |(_, value)| value)
    }
    fn set(&mut self, label: &str, value: String) {
        if let Some(row) = self.rows.iter_mut().find(|(l, _)| *l == label) {
            row.1 = value;
        }
    }
}

/// What the shelf describes.
#[derive(PartialEq, Eq)]
enum Targets {
    Nothing,
    /// The file or folder under the cursor.
    One(PathBuf),
    /// The marks, in no particular order.
    Marked(Vec<PathBuf>),
}

pub struct Shelf {
    open: bool,
    content: Content,
    targets: Option<Targets>,
    /// They may have changed size or times, or weren't described to the end.
    stale: bool,
    cancel: Cancel,
    job: u64,
    /// Not everything about the targets has been said yet.
    working: bool,
    begun: Alarm,
    worker: Latest<Job>,
}

/// What to find out for the shelf.
struct Job {
    number: u64,
    paths: Vec<PathBuf>,
    home: PathBuf,
    cancel: Cancel,
    /// The same targets again: their last total stays until the next.
    again: bool,
}

impl Shelf {
    pub(crate) fn new(handle: AppHandle<Scout>) -> Self {
        Self {
            open: false,
            content: Content::default(),
            targets: None,
            stale: false,
            cancel: Cancel::default(),
            job: 0,
            working: false,
            begun: Alarm::new(37),
            worker: Latest::new("describe-files", move |job: Job| job.run(&handle)),
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Nothing while closed, or before the first description.
    pub fn content(&self) -> Option<&Content> {
        (self.open && !self.content.title.is_empty()).then_some(&self.content)
    }

    /// It still finds something out.
    pub fn is_working(&self) -> bool {
        self.working
    }

    /// The same targets may have changed size or times.
    pub(crate) fn forget(&mut self) {
        self.stale = true;
    }

    /// It describes the file under the cursor, not the marks.
    pub(crate) fn follows_cursor(&self) -> bool {
        matches!(self.targets, Some(Targets::One(_)))
    }

    /// Finds out nothing more. What is known stays on screen.
    pub(crate) fn stop(&mut self) {
        self.cancel.cancel();
        self.worker.clear();
        self.begun.clear();
        self.stale |= self.working;
        self.working = false;
    }
}

struct Total {
    bytes: u64,
    /// Of a single folder.
    children: Option<usize>,
    done: bool,
}

impl Job {
    fn run(self, handle: &AppHandle<Scout>) {
        let Self { number, paths, home, cancel, again } = self;
        let Some((content, counts)) = describe(&paths, &home, &cancel) else { return };
        handle.update_if(move |s, tx| {
            s.with_shelf(number, tx, |shelf| {
                let old = std::mem::replace(&mut shelf.content, content);
                if again && counts {
                    for label in ["Contains", "Total size"] {
                        if !old.value(label).is_empty() {
                            shelf.content.set(label, old.value(label).to_owned());
                        }
                    }
                }
                shelf.working = counts;
            })
        });
        if counts {
            count_all(&paths, &cancel, REPORT, &|total| {
                handle.update_if(move |s, tx| {
                    s.with_shelf(number, tx, |shelf| {
                        show_total(&mut shelf.content, &total);
                        shelf.working = !total.done;
                    })
                });
            });
        }
    }
}

impl Scout {
    /// `Alt-Enter`
    pub(crate) fn toggle_properties(&mut self, tx: &mut Tx) {
        tx.instant();
        self.shelf.stop();
        self.shelf.targets = None;
        self.shelf.content = Content::default();
        self.shelf.open = !self.shelf.open;
        self.update_preview(false, tx);
    }

    /// Marks can change without the cursor moving.
    pub(crate) fn poll_properties(&mut self, now: f64, tx: &mut Tx) -> bool {
        if self.shelf.begun.rings(now, tx)
            && let Err(e) = self.shelf.worker.hurry()
        {
            scout_core::logging::error(&format!("can't start describing files: {e}"));
        }
        let several = matches!(self.shelf.targets, Some(Targets::Marked(_)));
        self.shelf.open && (several || self.marks.len() > 1) && self.update_properties(tx)
    }

    /// Several marks get a summary. Otherwise the shelf describes the cursor, even with a single mark somewhere
    /// else, since it's a pane that follows the cursor. True when the window changed.
    pub(crate) fn update_properties(&mut self, tx: &mut Tx) -> bool {
        let same = self.shelf_is_current();
        if !self.shelf.open || same && !self.shelf.stale {
            return false;
        }
        self.shelf.stop();
        self.shelf.stale = false;
        self.shelf.cancel = Cancel::default();
        self.shelf.job += 1;
        let targets = if self.marks.len() > 1 {
            Targets::Marked(self.marks.iter().map(Path::to_owned).collect())
        } else {
            self.current.at_cursor().map_or(Targets::Nothing, |e| Targets::One(e.path.clone()))
        };
        let paths = match &targets {
            Targets::Nothing => {
                self.shelf.content = Content { title: "Nothing selected".into(), ..Content::default() };
                self.shelf.targets = Some(targets);
                return true;
            }
            Targets::One(path) => vec![path.clone()],
            Targets::Marked(paths) => paths.clone(),
        };
        self.shelf.targets = Some(targets);
        let (number, cancel, home) = (self.shelf.job, self.shelf.cancel.clone(), self.places.home.clone());
        // What was described stays until this is known, which is soon.
        self.shelf.working = true;
        self.shelf.begun.set(tx.clock() + BEGUN, tx);
        if let Err(e) = self.shelf.worker.send(Job { number, paths, home, cancel, again: same }) {
            self.shelf.working = false;
            scout_core::logging::error(&format!("can't start describing files: {e}"));
        }
        false
    }

    /// The shelf's targets are the marks, or the file under the cursor.
    pub(crate) fn shelf_is_current(&self) -> bool {
        match &self.shelf.targets {
            None => false,
            Some(Targets::Marked(paths)) => {
                paths.len() == self.marks.len() && self.marks.iter().zip(paths).all(|(a, b)| a.as_os_str() == b.as_os_str())
            }
            Some(_) if self.marks.len() > 1 => false,
            Some(Targets::One(path)) => self.current.at_cursor().is_some_and(|e| e.path == *path),
            Some(Targets::Nothing) => self.current.at_cursor().is_none(),
        }
    }

    /// Changes the shelf, unless it is closed or shows something else by now.
    fn with_shelf(&mut self, job: u64, tx: &mut Tx, change: impl FnOnce(&mut Shelf)) -> bool {
        if !self.shelf.open || self.shelf.job != job || self.shelf.cancel.is_cancelled() {
            return false;
        }
        self.shelf.begun.clear();
        tx.instant();
        change(&mut self.shelf);
        true
    }
}

fn show_total(content: &mut Content, total: &Total) {
    if let Some(children) = total.children {
        content.set("Contains", count(children, "item"));
    }
    let size = if total.done { size_with_bytes(total.bytes) } else { format!("counting… {} so far", human_size(total.bytes)) };
    content.set("Total size", size);
}

/// "1.2 MB (1,234,567 bytes)"
fn size_with_bytes(bytes: u64) -> String {
    let digits = bytes.to_string();
    let mut grouped = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    format!("{} ({grouped} bytes)", human_size(bytes))
}

fn tilde(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

/// The names of a user and a group, which can be slow to find and hardly ever change.
fn names_of(user: u32, group: u32) -> (String, String) {
    thread_local! {
        static KNOWN: RefCell<HashMap<(u32, u32), (String, String)>> = RefCell::default();
    }
    KNOWN.with_borrow_mut(|known| known.entry((user, group)).or_insert_with(|| owner_group(user, group)).clone())
}

/// What is known without counting, and whether there is something to count. `None` once cancelled.
fn describe(paths: &[PathBuf], home: &Path, cancel: &Cancel) -> Option<(Content, bool)> {
    let wanted = || (!cancel.is_cancelled()).then_some(());
    wanted()?;
    let folder_of = |path: &Path| path.parent().unwrap_or(path).to_owned();
    let [path] = paths else {
        let folders: HashSet<PathBuf> = paths.iter().map(|path| folder_of(path)).collect();
        let place = match folders.iter().next() {
            Some(only) if folders.len() == 1 => tilde(only, home),
            _ => count(folders.len(), "folder"),
        };
        let rows = vec![("Total size", "counting…".into()), ("Where", place)];
        return Some((Content { title: count(paths.len(), "item"), meta: "marked".into(), rows }, true));
    };
    let gone =
        |_| FileEntry { name: path.file_name().unwrap_or_default().to_owned(), path: path.clone(), ..FileEntry::default() };
    let entry = FileEntry::stat(path).unwrap_or_else(gone);
    wanted()?;
    let kind = mime::for_path(path).comment;
    wanted()?;
    let mut rows = if entry.is_dir {
        vec![("Contains", "…".into()), ("Total size", "counting…".into())]
    } else {
        vec![("Size", size_with_bytes(entry.size))]
    };
    rows.push(("Modified", format_time(entry.mtime)));
    if let Some(born) = birth_time(path) {
        rows.push(("Created", format_time(born)));
    }
    wanted()?;
    let (user, group) = names_of(entry.uid, entry.gid);
    rows.push(("Access", format!("{} ({:04o}) {user}:{group}", permission_string(entry.mode), entry.mode & 0o7777)));
    rows.push(("Where", tilde(&folder_of(path), home)));
    if entry.is_symlink {
        rows.push(("Link target", entry.link_target.as_deref().unwrap_or("".as_ref()).display().to_string()));
    }
    let meta = if entry.is_symlink { format!("link to {kind}") } else { kind };
    Some((Content { title: display_name(&entry.name), meta, rows }, entry.is_dir))
}

/// Reports a running total every so often, and the whole one unless cancelled.
fn count_all(paths: &[PathBuf], cancel: &Cancel, every: Duration, report: &dyn Fn(Total)) {
    if cancel.is_cancelled() {
        return;
    }
    let children = match paths {
        [folder] => {
            let entries = std::fs::read_dir(folder).into_iter().flatten().take_while(|_| !cancel.is_cancelled());
            Some(entries.flatten().count())
        }
        _ => None,
    };
    let (mut before, last) = (0_u64, Cell::new(Instant::now()));
    for path in paths {
        let total = count_tree(path, cancel, &|here| {
            if last.get().elapsed() >= every && !cancel.is_cancelled() {
                last.set(Instant::now());
                report(Total { bytes: before.saturating_add(here), children, done: false });
            }
        });
        if cancel.is_cancelled() {
            return;
        }
        before = before.saturating_add(total);
    }
    report(Total { bytes: before, children, done: true });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_say_their_bytes() {
        assert_eq!(size_with_bytes(0), format!("{} (0 bytes)", human_size(0)));
        assert_eq!(size_with_bytes(999), format!("{} (999 bytes)", human_size(999)));
        assert_eq!(size_with_bytes(1000), format!("{} (1,000 bytes)", human_size(1000)));
        assert_eq!(size_with_bytes(1_234_567), format!("{} (1,234,567 bytes)", human_size(1_234_567)));
    }

    #[test]
    fn counting_says_how_far_it_is_and_stops_when_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        for (name, size) in [("a", 1000), ("b", 2000), ("c", 3000)] {
            std::fs::write(dir.path().join(name), vec![0; size]).unwrap();
        }
        let paths = ["a", "b", "c"].map(|name| dir.path().join(name));
        let reports = RefCell::new(Vec::new());
        let count = |paths: &[PathBuf], cancel: &Cancel, stop_after: usize| {
            reports.borrow_mut().clear();
            count_all(paths, cancel, Duration::ZERO, &|total| {
                let mut content = Content { rows: vec![("Total size", String::new())], ..Content::default() };
                show_total(&mut content, &total);
                reports.borrow_mut().push(content.value("Total size").to_owned());
                if reports.borrow().len() == stop_after {
                    cancel.cancel();
                }
            });
            reports.borrow().clone()
        };
        let running = |bytes: u64| format!("counting… {} so far", human_size(bytes));
        let whole = [running(1000), running(3000), running(6000), size_with_bytes(6000)];
        assert_eq!(count(&paths, &Cancel::default(), 0), whole);
        assert_eq!(count(&paths, &Cancel::default(), 1), whole[..1]);
        let cancel = Cancel::default();
        cancel.cancel();
        assert!(count(&paths, &cancel, 0).is_empty() && describe(&paths, dir.path(), &cancel).is_none());
    }
}
