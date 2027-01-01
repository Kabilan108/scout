//! Loading a preview, off the UI thread.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use rune::text::fonts::system_fonts::system_font_files;
use rune::tok::Family;
use scout_core::entry::FileEntry;
use scout_core::listing::{ViewOptions, Vigil, list_watched_unless_cancelled, sort_entries};
use scout_core::{Cancel, os_message};
use scout_preview::{Preview, PreviewOptions, load_in_steps};

use super::text::tidy;

/// Tells a file's contents apart from what they were.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    file: (u64, u64),
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl Stamp {
    fn of(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        Some(Self {
            file: (meta.dev(), meta.ino()),
            size: meta.size(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            changed: (meta.ctime(), meta.ctime_nsec()),
        })
    }
}

pub enum Loaded {
    /// The file is what it was.
    Unchanged,
    Folder {
        entry: FileEntry,
        /// Sorted, or why it can't be listed.
        listed: Result<Vec<FileEntry>, String>,
        sorted_by: ViewOptions,
        /// From before the listing.
        vigil: Option<Vigil>,
    },
    File(FileEntry, Option<Stamp>, Preview),
}

impl Loaded {
    /// Whether there is something to see. `None` if nothing had to be loaded.
    pub fn worked(&self) -> Option<bool> {
        match self {
            Self::Unchanged => None,
            Self::Folder { listed, .. } => Some(listed.is_ok()),
            Self::File(_, _, preview) => Some(!preview.failed()),
        }
    }
}

pub struct Job {
    pub entry: FileEntry,
    pub page: u32,
    pub pages: Option<u32>,
    pub known: Option<(FileEntry, Option<Stamp>)>,
    pub options: PreviewOptions,
    pub sorting: ViewOptions,
    pub family: Family,
    pub cancel: Cancel,
}

impl Job {
    /// `report` gets what there is to show, and whether that was all. Nothing once cancelled.
    pub fn run(mut self, report: &mut dyn FnMut(Loaded, bool)) {
        if self.cancel.is_cancelled() {
            return;
        }
        if self.entry.is_dir {
            let (listed, vigil) = list_watched_unless_cancelled(&self.entry.path, &self.cancel);
            let listed = match listed {
                Ok(None) => return,
                Ok(Some(mut entries)) => {
                    sort_entries(&mut entries, self.sorting);
                    Ok(entries)
                }
                Err(error) => Err(os_message(&error)),
            };
            // A long list nobody wants is better dropped here than on the UI thread.
            if !self.cancel.is_cancelled() {
                report(Loaded::Folder { entry: self.entry, listed, sorted_by: self.sorting, vigil }, true);
            }
            return;
        }
        // The listing may be older than the file's last change.
        let entry = FileEntry::stat(&self.entry.path).unwrap_or(self.entry);
        // Taken before reading, so that a change meanwhile counts as one.
        let stamp = Stamp::of(&entry.path);
        if self.cancel.is_cancelled() {
            return;
        }
        if self.known.is_some_and(|known| known == (entry.clone(), stamp)) {
            report(Loaded::Unchanged, true);
            return;
        }
        if entry.path.extension().is_some_and(|e| e.eq_ignore_ascii_case("svg") || e.eq_ignore_ascii_case("svgz")) {
            self.options.font = font_bytes(self.family);
        }
        let file = |mut preview| {
            if let Preview::Text(text) = &mut preview {
                tidy(text);
            }
            Loaded::File(entry.clone(), stamp, preview)
        };
        let mut early = |preview| report(file(preview), false);
        let whole = load_in_steps(&entry, self.page, self.pages, &self.options, &self.cancel, &mut early);
        if let Some(preview) = whole {
            report(file(preview), true);
        }
    }
}

/// A file of the interface's font, for the text in SVGs. The last one is kept.
fn font_bytes(family: Family) -> Option<Arc<[u8]>> {
    static LAST: Mutex<Option<(Family, Arc<[u8]>)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((for_family, bytes)) = &*last
        && *for_family == family
    {
        return Some(bytes.clone());
    }
    let name = match family {
        Family::Named(names) => names.split(',').next().unwrap_or_default().to_lowercase().replace([' ', '"', '\''], ""),
        Family::Sans => "sans".into(),
        Family::Mono | Family::SystemMono => "mono".into(),
    };
    let files: Vec<_> = [name.as_str(), "mono", "sans"]
        .into_iter()
        .map(|fragment| system_font_files(&[fragment]))
        .find(|files| !files.is_empty())?;
    let upright = |path: &&std::path::PathBuf| {
        let name = path.file_stem().unwrap_or_default().to_string_lossy().to_lowercase();
        !["bold", "italic", "oblique", "light", "thin", "black", "medium", "heavy", "condensed", "emoji"]
            .iter()
            .any(|style| name.contains(style))
    };
    let path = files.iter().find(upright).or(files.first())?;
    let bytes: Arc<[u8]> = fs::read(path).ok()?.into();
    *last = Some((family, bytes.clone()));
    Some(bytes)
}
