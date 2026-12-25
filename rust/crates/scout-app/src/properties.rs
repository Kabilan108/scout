//! The properties shelf. Owner: U3. Qt source: toggleProperties and updateProperties in mainwindow.cpp, PropertiesShelf in overlays.cpp.

use std::cell::Cell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rune::Tx;
use scout_core::entry::{FileEntry, birth_time, human_size, owner_group, permission_string};
use scout_core::listing::count_tree;
use scout_core::{Cancel, display_name, mime};
use scout_preview::format_time;

use crate::status::count;
use crate::window::Scout;

/// Between two running totals.
const REPORT: Duration = Duration::from_millis(120);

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

#[derive(Default)]
pub struct Shelf {
    open: bool,
    content: Content,
    /// Unset makes the next update look again.
    targets: Option<Targets>,
    cancel: Cancel,
    job: u64,
}

impl Shelf {
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Nothing while closed, or before the first description.
    pub fn content(&self) -> Option<&Content> {
        (self.open && !self.content.title.is_empty()).then_some(&self.content)
    }

    /// The same targets may have changed size or times.
    pub(crate) fn forget(&mut self) {
        self.targets = None;
    }
}

struct Total {
    bytes: u64,
    /// Of a single folder.
    children: Option<usize>,
    done: bool,
}

impl Scout {
    /// `Alt-Enter`
    pub(crate) fn toggle_properties(&mut self, tx: &mut Tx) {
        tx.instant();
        self.shelf.cancel.cancel();
        self.shelf.forget();
        self.shelf.content = Content::default();
        self.shelf.open = !self.shelf.open;
        self.update_preview(false, tx);
    }

    /// Marks can change without the cursor moving.
    pub(crate) fn poll_properties(&mut self) -> bool {
        let several = matches!(self.shelf.targets, Some(Targets::Marked(_)));
        self.shelf.open && (several || self.marks.len() > 1) && self.update_properties()
    }

    /// Several marks get a summary. Otherwise the shelf describes the cursor, even with a single mark somewhere
    /// else, since it's a pane that follows the cursor. True when the window changed.
    pub(crate) fn update_properties(&mut self) -> bool {
        if !self.shelf.open || self.current_targets_are_shown() {
            return false;
        }
        self.shelf.cancel.cancel();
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
        let (job, cancel, home) = (self.shelf.job, self.shelf.cancel.clone(), self.places.home.clone());
        let handle = self.handle.clone();
        // What was described stays until this is known, which is soon.
        let spawned = rune::task::spawn("describe-files", move || {
            let (content, counts) = describe(&paths, &home);
            let shown = handle.clone();
            shown.update_if(move |s, tx| {
                s.with_shelf(job, tx, |shelf| {
                    // Counting a folder again keeps its last total until the next.
                    let old = std::mem::replace(&mut shelf.content, content);
                    if counts && old.title == shelf.content.title && old.meta == shelf.content.meta {
                        for label in ["Contains", "Total size"] {
                            shelf.content.set(label, old.value(label).to_owned());
                        }
                    }
                })
            });
            if counts {
                count_all(&paths, &cancel, &|total| {
                    handle.update_if(move |s, tx| s.with_shelf(job, tx, |shelf| show_total(&mut shelf.content, &total)));
                });
            }
        });
        if let Err(e) = spawned {
            scout_core::logging::error(&format!("can't start describing files: {e}"));
        }
        false
    }

    fn current_targets_are_shown(&self) -> bool {
        match &self.shelf.targets {
            None => false,
            Some(Targets::Marked(paths)) => {
                paths.len() == self.marks.len()
                    && self.marks.iter().zip(paths).all(|(a, b)| a.as_os_str() == b.as_os_str())
            }
            Some(_) if self.marks.len() > 1 => false,
            Some(Targets::One(path)) => self.current.at_cursor().is_some_and(|e| e.path == *path),
            Some(Targets::Nothing) => self.current.at_cursor().is_none(),
        }
    }

    /// Changes the shelf, unless it is closed or shows something else by now.
    fn with_shelf(&mut self, job: u64, tx: &mut Tx, change: impl FnOnce(&mut Shelf)) -> bool {
        if !self.shelf.open || self.shelf.job != job {
            return false;
        }
        tx.instant();
        change(&mut self.shelf);
        true
    }
}

fn show_total(content: &mut Content, total: &Total) {
    if let Some(children) = total.children {
        content.set("Contains", count(children, "item"));
    }
    let size = if total.done {
        size_with_bytes(total.bytes)
    } else {
        format!("counting… {} so far", human_size(total.bytes))
    };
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

/// What is known without counting, and whether there is something to count.
fn describe(paths: &[PathBuf], home: &Path) -> (Content, bool) {
    let folder_of = |path: &Path| path.parent().unwrap_or(path).to_owned();
    let [path] = paths else {
        let folders: HashSet<PathBuf> = paths.iter().map(|path| folder_of(path)).collect();
        let place = match folders.iter().next() {
            Some(only) if folders.len() == 1 => tilde(only, home),
            _ => count(folders.len(), "folder"),
        };
        let rows = vec![("Total size", "counting…".into()), ("Where", place)];
        return (Content { title: count(paths.len(), "item"), meta: "marked".into(), rows }, true);
    };
    let gone = |_| FileEntry { name: path.file_name().unwrap_or_default().to_owned(), path: path.clone(), ..FileEntry::default() };
    let entry = FileEntry::stat(path).unwrap_or_else(gone);
    let kind = mime::for_path(path).comment;
    let mut rows = if entry.is_dir {
        vec![("Contains", "…".into()), ("Total size", "counting…".into())]
    } else {
        vec![("Size", size_with_bytes(entry.size))]
    };
    rows.push(("Modified", format_time(entry.mtime)));
    if let Some(born) = birth_time(path) {
        rows.push(("Created", format_time(born)));
    }
    let (user, group) = owner_group(entry.uid, entry.gid);
    rows.push(("Access", format!("{} ({:04o}) {user}:{group}", permission_string(entry.mode), entry.mode & 0o7777)));
    rows.push(("Where", tilde(&folder_of(path), home)));
    if entry.is_symlink {
        rows.push(("Link target", entry.link_target.as_deref().unwrap_or("".as_ref()).display().to_string()));
    }
    let meta = if entry.is_symlink { format!("link to {kind}") } else { kind };
    (Content { title: display_name(&entry.name), meta, rows }, entry.is_dir)
}

fn count_all(paths: &[PathBuf], cancel: &Cancel, report: &dyn Fn(Total)) {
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
            if last.get().elapsed() >= REPORT && !cancel.is_cancelled() {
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
}
