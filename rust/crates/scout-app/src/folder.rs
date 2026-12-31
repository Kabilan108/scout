//! One column's folder: what was listed, which rows show, and where the cursor is.

use std::cell::Cell;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use scout_core::entry::FileEntry;
use scout_core::listing::{ViewOptions, Vigil, sort_entries};
use scout_core::matcher::NameMatcher;

use crate::memory;

/// More entries than this are freed on another thread, and their memory goes back to the system.
const LARGE: usize = 10_000;

type Accept = Rc<dyn Fn(&FileEntry) -> bool>;

/// What listing a folder gave.
pub type Listing = Result<Vec<FileEntry>, String>;

/// For a listing nobody needs any more.
pub(crate) fn let_go(entries: Vec<FileEntry>) {
    if entries.len() > LARGE {
        memory::release(entries);
    }
}

/// Written while drawing, read by the next key: how big the list is and how far it is scrolled.
#[derive(Default)]
pub struct Viewport {
    pub height: Cell<f32>,
    pub width: Cell<f32>,
    pub offset: Cell<f32>,
}

/// What a report that the folder changed is measured against. The first one only says that watching it began.
#[derive(Default)]
pub(crate) enum Since {
    /// Only listing it again tells.
    #[default]
    Unknown,
    /// Its first listing is under way. True once a report came in the meantime.
    Listing(bool),
    Listed(Vigil),
}

/// How high a list is taken to be until it is laid out: as in a window of the usual size. The first picture is right
/// then, and in a smaller window the second.
const ASSUMED_HEIGHT: f32 = 660.0;

#[derive(Default)]
pub struct Folder {
    pub path: PathBuf,
    pub loaded: bool,
    pub error: Option<String>,
    pub cursor: usize,
    pub viewport: Rc<Viewport>,
    /// The cursor was scrolled to before the list was laid out for the first time, so its real height is still to count.
    pub(crate) scroll_waits: bool,
    all: Vec<FileEntry>,
    /// The options `all` was last sorted by.
    sorted_by: ViewOptions,
    rows: Vec<usize>,
    filter: String,
    accept: Option<Accept>,
    /// The number of the last listing asked for.
    pub asked: u64,
    /// The number of the listing it shows. Those started before come too late.
    pub listed: u64,
    pub(crate) since: Since,
    /// Goes up with every change of the rows.
    pub version: u64,
}

/// "loading" and "nothing here" look different.
pub enum Emptiness {
    Rows,
    Loading,
    Error(String),
    Message(&'static str),
}

impl Folder {
    /// Shows nothing until [`Folder::fill`].
    pub fn open(&mut self, path: &Path) {
        if self.path != path {
            self.path = path.into();
            self.since = Since::Unknown;
            self.clear_rows();
            self.filter.clear();
        }
    }

    pub fn close(&mut self) {
        self.path = PathBuf::new();
        self.since = Since::Unknown;
        self.clear_rows();
        self.filter.clear();
    }

    fn clear_rows(&mut self) {
        self.loaded = false;
        self.error = None;
        let_go(std::mem::take(&mut self.all));
        self.rows = Vec::new();
        self.cursor = 0;
        self.version += 1;
    }

    /// Shows nothing until [`Folder::fill`] gets it, or a newer one, back. `None` if there is nothing yet.
    pub fn take_listing(&mut self) -> Option<Listing> {
        if !self.loaded {
            return None;
        }
        let entries = std::mem::take(&mut self.all);
        let listing = self.error.take().map_or(Ok(entries), Err);
        self.clear_rows();
        Some(listing)
    }

    /// Takes a new listing. False when it says what the folder already shows, as the first report of a
    /// watched folder usually does.
    pub fn fill(&mut self, mut listed: Listing, options: ViewOptions) -> bool {
        if let Ok(entries) = &mut listed {
            sort_entries(entries, options);
        }
        self.fill_sorted(listed, options, options)
    }

    /// As [`Folder::fill`], for a listing that [`sort_entries`] sorted by `sorted_by` already.
    pub fn fill_sorted(&mut self, mut listed: Listing, sorted_by: ViewOptions, options: ViewOptions) -> bool {
        if let Ok(entries) = &mut listed
            && !sorted_by.sorts_as(options)
        {
            sort_entries(entries, options);
        }
        let same = match &listed {
            Ok(entries) => self.error.is_none() && self.all == *entries,
            Err(error) => self.error.as_ref() == Some(error),
        };
        if self.loaded && same {
            return false;
        }
        self.loaded = true;
        match listed {
            Ok(entries) => {
                self.all = entries;
                self.sorted_by = options;
                self.error = None;
            }
            Err(error) => {
                self.all = Vec::new();
                self.error = Some(error);
            }
        }
        self.arrange(options);
        true
    }

    /// Sorts, if the order changed, and filters again.
    pub fn arrange(&mut self, options: ViewOptions) {
        if !self.sorted_by.sorts_as(options) {
            sort_entries(&mut self.all, options);
            self.sorted_by = options;
        }
        let matcher = NameMatcher::new(&self.filter);
        self.rows = (0..self.all.len())
            .filter(|&i| {
                let entry = &self.all[i];
                (options.show_hidden || !entry.is_hidden())
                    && (matcher.is_empty() || matcher.find(&entry.name.to_string_lossy()).is_some())
                    && (entry.is_dir || self.accept.as_ref().is_none_or(|accept| accept(entry)))
            })
            .collect();
        self.version += 1;
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }
    /// Call [`Folder::arrange`] after.
    pub fn set_filter(&mut self, filter: &str) {
        self.filter = filter.into();
    }
    /// Hides files, never folders, that `accept` refuses. Call [`Folder::arrange`] after.
    pub fn set_file_filter(&mut self, accept: Option<Accept>) {
        self.accept = accept;
    }

    /// Also what the filter and the options hide.
    pub fn all(&self) -> &[FileEntry] {
        &self.all
    }
    pub fn len(&self) -> usize {
        self.rows.len()
    }
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
    pub fn entry(&self, row: usize) -> Option<&FileEntry> {
        self.rows.get(row).map(|&i| &self.all[i])
    }
    pub fn at_cursor(&self) -> Option<&FileEntry> {
        self.entry(self.cursor)
    }
    pub fn rows(&self) -> impl Iterator<Item = &FileEntry> {
        self.rows.iter().map(|&i| &self.all[i])
    }
    pub fn row_of(&self, name: &OsStr) -> Option<usize> {
        self.rows().position(|e| e.name == name)
    }
    pub fn name_at_cursor(&self) -> Option<OsString> {
        self.at_cursor().map(|e| e.name.clone())
    }

    pub fn emptiness(&self) -> Emptiness {
        if !self.rows.is_empty() || self.path.as_os_str().is_empty() {
            Emptiness::Rows
        } else if !self.loaded {
            Emptiness::Loading
        } else if let Some(error) = &self.error {
            Emptiness::Error(error.clone())
        } else if !self.filter.is_empty() {
            Emptiness::Message("no matches")
        } else if self.all.is_empty() {
            Emptiness::Message("empty")
        } else {
            Emptiness::Message("only hidden files")
        }
    }

    pub fn visible_rows(&self, row_height: f32) -> usize {
        ((self.viewport.height.get() / row_height) as usize).max(1)
    }

    /// Where to scroll so the cursor keeps some rows of context, or `None` if it already does.
    pub fn scroll_for_cursor(&self, row_height: f32) -> Option<f32> {
        let known = self.viewport.height.get();
        let height = if known > 0.0 { known } else { ASSUMED_HEIGHT };
        if self.rows.is_empty() {
            return None;
        }
        let margin = (3.0 * row_height).min(height / 4.0);
        let top = self.cursor as f32 * row_height;
        let offset = self.viewport.offset.get();
        let wanted = if top - offset < margin {
            top - margin
        } else if top + row_height - offset > height - margin {
            top + row_height - height + margin
        } else {
            return None;
        };
        let last = (self.rows.len() as f32 * row_height - height).max(0.0);
        let wanted = wanted.clamp(0.0, last);
        (wanted != offset).then_some(wanted)
    }
}
