//! The preview pane. Qt source: updatePreview, preview-down and preview-up in mainwindow.cpp, and preview.cpp.
//!
//! The pane shows one thing at a time, [`Shown`]. It changes only when its replacement is ready, or when that
//! takes so long that the old one would mislead.

mod animation;
mod load;
mod loads;
mod text;
mod watch;

use std::path::Path;
use std::sync::Arc;

use rune::{Pixels, Tx, WakeKey};
use scout_core::display_name;
use scout_core::entry::{EntryKind, FileEntry, human_size};
use scout_preview::{ImagePreview, Preview, PreviewOptions, format_time};

use crate::folder::Since;
use crate::latest::Latest;
use crate::navigation::Slot;
use crate::ui;
use crate::window::Scout;

use animation::Player;
use load::{Loaded, Stamp};
use loads::{Arrived, Loads};
pub use text::{KEY, LONG, MARGIN, PIECE, STRIDE, Text};
use watch::FileWatch;

/// How long the cursor rests before the pane follows it.
const DELAY: f64 = 0.012;
/// While it doesn't rest, files begin to load this far apart: as often as most keyboards repeat a key.
const SKIM: f64 = 1.0 / 30.0;
/// A load that takes longer shows whose preview is coming instead of the old one.
const SLOW: f64 = 0.15;
/// How long after a change to the file, or to the pane's size, it is loaded again.
const CHANGED: f64 = 0.3;
const RESIZED: f64 = 0.15;
/// A folder the cursor only passes isn't worth a watch.
const RESTED: f64 = 0.25;
/// Lines, or rows, for each `J`.
const STEP: f32 = 10.0;

/// A moment to act at, kept until it has passed.
pub(crate) struct Alarm {
    key: WakeKey,
    at: Option<f64>,
}

impl Alarm {
    pub(crate) const fn new(key: u64) -> Self {
        Self { key: WakeKey::new(key), at: None }
    }
    pub(crate) fn set(&mut self, at: f64, tx: &mut Tx) {
        self.at = Some(at);
        tx.wake_at_key(self.key, at);
    }
    pub(crate) fn clear(&mut self) {
        self.at = None;
    }
    pub(crate) fn is_set(&self) -> bool {
        self.at.is_some()
    }
    /// True once, when the moment has come.
    pub(crate) fn rings(&mut self, now: f64, tx: &mut Tx) -> bool {
        match self.at {
            Some(at) if now >= at => {
                self.at = None;
                true
            }
            Some(at) => {
                tx.wake_at_key(self.key, at);
                false
            }
            None => false,
        }
    }
}

pub enum Shown {
    Nothing,
    /// [`Scout::inside`].
    Folder,
    /// Words in place of a preview that takes long.
    Waiting {
        words: String,
        /// Where a text starts, rather than where a caption goes.
        as_text: bool,
    },
    Text(Text),
    Image(Image),
    Info {
        description: String,
        note: String,
    },
}

pub struct Image {
    /// `None` for a page that can't be drawn.
    pub pixels: Option<Pixels>,
    /// In device pixels.
    pub size: (u32, u32),
    pub has_alpha: bool,
    pub caption: String,
    /// The same bytes `pixels` has, to recognise them.
    bytes: Option<Arc<[u8]>>,
    /// The box it was drawn for.
    target: (u32, u32),
    player: Option<Player>,
    pdf: Option<Pdf>,
    /// The page of a PDF that `pixels` is of.
    drawn: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pdf {
    /// The page asked for. The picture may still be of an earlier one.
    pub page: u32,
    pub pages: Option<u32>,
}

pub struct Pane {
    pub shown: Shown,
    /// What `shown` is of. Its path is empty when that is nothing.
    pub entry: FileEntry,
    stamp: Option<Stamp>,
    loads: Loads,
    /// When the last one was started.
    started: f64,
    /// In points, and the display's scale.
    pub size: [f32; 2],
    scale: f32,
    follow: Alarm,
    slow: Alarm,
    recheck: Alarm,
    resized: Alarm,
    next_frame: Alarm,
    /// When the load should have begun.
    begun: Alarm,
    rested: Alarm,
    watch: FileWatch,
    /// The folder shown is among the watched ones.
    inside_watched: bool,
}

impl Pane {
    pub(crate) fn new(handle: rune::AppHandle<Scout>) -> Self {
        Self {
            shown: Shown::Nothing,
            entry: FileEntry::default(),
            stamp: None,
            loads: Loads::new(|| {
                let handle = handle.clone();
                Latest::new("load-preview", move |(id, job): (u64, load::Job)| {
                    job.run(&mut |loaded, last| {
                        handle.update_if(move |s, tx| s.preview_loaded(id, loaded, last, tx));
                    });
                })
            }),
            started: f64::NEG_INFINITY,
            size: [0.0; 2],
            scale: 1.0,
            follow: Alarm::new(30),
            slow: Alarm::new(31),
            recheck: Alarm::new(32),
            resized: Alarm::new(33),
            next_frame: Alarm::new(34),
            begun: Alarm::new(35),
            rested: Alarm::new(36),
            watch: FileWatch::new(handle),
            inside_watched: false,
        }
    }

    pub fn scale(&self) -> f32 {
        self.scale
    }

    pub fn is_animating(&self) -> bool {
        self.next_frame.is_set()
    }

    pub fn pdf(&self) -> Option<Pdf> {
        match &self.shown {
            Shown::Image(image) => image.pdf,
            _ => None,
        }
    }

    /// The pane follows the cursor and has loaded what is there.
    pub(crate) fn is_idle(&self) -> bool {
        !self.follow.is_set() && self.loads.are_done()
    }

    /// The window is about to have the folder in the preview watched, if there is one.
    pub(crate) fn inside_is_watched(&mut self, path: &Path) {
        self.inside_watched = !path.as_os_str().is_empty();
    }

    /// The page asked for isn't the one drawn. If nothing loads, turning to it was called off.
    fn lacks_its_page(&self) -> bool {
        matches!(&self.shown, Shown::Image(Image { pdf: Some(pdf), drawn, .. }) if *drawn != pdf.page)
    }

    /// Forgets all loads, also a planned one. What is shown stays.
    pub(crate) fn stop(&mut self) {
        self.loads.stop();
        self.slow.clear();
        self.begun.clear();
        self.follow.clear();
    }

    fn options(&self) -> PreviewOptions {
        let device = |points: f32| (points * self.scale).round() as u32;
        PreviewOptions { width: device(self.size[0]), height: device(self.size[1]), font: None }
    }

    /// Whether the image was cut down to a box smaller than the pane now has.
    fn wants_larger_image(&self) -> bool {
        let Shown::Image(image) = &self.shown else { return false };
        let ((old_width, old_height), (width, height)) = (image.target, target(&self.options()));
        let filled = image.size.0 >= old_width || image.size.1 >= old_height;
        image.pixels.is_some() && filled && (width > old_width || height > old_height)
    }
}

/// The box images are fitted to, which `scout-preview` works out the same way.
fn target(options: &PreviewOptions) -> (u32, u32) {
    match (options.width, options.height) {
        (width, height) if width < 400 || height < 300 => (1600, 1200),
        (width, height) => (width.min(2560), height.min(2560)),
    }
}

fn caption(entry: &FileEntry) -> String {
    format!("{} · {} · {}", display_name(&entry.name), human_size(entry.size), format_time(entry.mtime))
}

impl Image {
    fn new(image: ImagePreview, pdf: Option<Pdf>, target: (u32, u32), old: Option<Self>) -> Self {
        let ImagePreview { mut frames, repeat, has_alpha, caption } = image;
        let old = old.filter(|old| old.pixels.is_some());
        let drawn = pdf.map_or(1, |pdf| pdf.page);
        let Some(first) = frames.first() else {
            return Self { pixels: None, size: (0, 0), has_alpha, caption, bytes: None, target, player: None, pdf, drawn };
        };
        let (size, bytes) = ((first.width, first.height), first.rgba.clone());
        // An early result's picture comes again with the whole one.
        let pixels = match old {
            Some(Self { pixels: Some(pixels), bytes: Some(same), .. }) if Arc::ptr_eq(&same, &bytes) => pixels,
            _ => Pixels::from_shared(size.0, size.1, bytes.clone()),
        };
        let player = (frames.len() > 1).then(|| Player::new(std::mem::take(&mut frames), repeat));
        Self { pixels: Some(pixels), size, has_alpha, caption, bytes: Some(bytes), target, player, pdf, drawn }
    }
}

impl Scout {
    fn is_shown(&self, entry: &FileEntry) -> bool {
        let shown = match self.preview.shown {
            Shown::Nothing | Shown::Waiting { .. } => false,
            Shown::Folder => entry.is_dir,
            _ => !entry.is_dir,
        };
        shown && self.preview.entry.path == entry.path
    }

    /// Whether the pane shows the file under the cursor, not the one before.
    fn preview_is_current(&self) -> bool {
        self.show_preview && self.current.at_cursor().is_some_and(|e| self.is_shown(e))
    }

    /// The cursor moved. The pane follows shortly, also while the cursor keeps moving.
    pub(crate) fn preview_follows(&mut self, tx: &mut Tx) {
        let now = tx.clock();
        let under = self.current.at_cursor();
        let is_shown = under.is_some_and(|e| self.is_shown(e));
        let pane = &mut self.preview;
        if !under.is_some_and(|e| pane.loads.is_wanted(&e.path)) {
            pane.slow.clear();
            pane.begun.clear();
            if pane.loads.cursor_moved(under.map(|e| e.path.as_path()), is_shown, now) {
                pane.begun.set(now + SLOW, tx);
                // Another page of the file shown takes as long as it needs.
                if !is_shown {
                    pane.slow.set(now + SLOW, tx);
                }
            }
        }
        let rested = now + DELAY;
        let planned = pane.follow.at.map_or(rested, |at| rested.min(at.max(pane.started + SKIM)));
        pane.follow.set(planned, tx);
        if self.shelf.follows_cursor() && !self.shelf_is_current() {
            self.shelf.stop();
        }
    }

    /// `Ctrl-r`: looks at what is shown again, also where the listing of the current folder stays the same.
    pub(crate) fn reload_preview(&mut self, tx: &mut Tx) {
        if !self.inside.path.as_os_str().is_empty() {
            self.list(Slot::Inside);
        }
        self.shelf.forget();
        self.update_preview(true, tx);
    }

    /// Nobody sees it, so it needs no memory, no watches and no more work.
    pub(crate) fn let_go_of_hidden_preview(&mut self) {
        if self.show_preview {
            return;
        }
        self.preview.stop();
        self.preview.recheck.clear();
        self.preview.resized.clear();
        if !matches!(self.preview.shown, Shown::Nothing) {
            self.replace_shown(Shown::Nothing, FileEntry::default(), None);
        }
    }

    /// The current folder was listed: its files may have changed.
    pub(crate) fn preview_refreshed(&mut self, tx: &mut Tx) {
        self.preview.follow.clear();
        self.shelf.forget();
        self.update_preview(true, tx);
    }

    /// Everything the pane does at a certain time. True when the window changed.
    pub(crate) fn poll_preview(&mut self, now: f64, tx: &mut Tx) -> bool {
        let mut changed = false;
        if self.preview.follow.rings(now, tx) {
            changed |= self.update_preview(false, tx);
        }
        if self.preview.recheck.rings(now, tx) {
            self.shelf.forget();
            changed |= self.update_preview(true, tx);
        }
        if self.preview.resized.rings(now, tx) && self.preview_is_current() && self.preview.wants_larger_image() {
            self.load_again(None, tx);
        }
        if self.preview.begun.rings(now, tx)
            && let Err(e) = self.preview.loads.hurry()
        {
            scout_core::logging::error(&format!("can't start loading a preview: {e}"));
        }
        if self.preview.rested.rings(now, tx) {
            self.watch();
        }
        if self.preview.slow.rings(now, tx) {
            changed |= self.show_waiting();
        }
        self.animate(now, tx);
        changed
    }

    /// Makes the pane and the shelf show what is under the cursor. `again` looks whether a file already shown changed.
    pub(crate) fn update_preview(&mut self, again: bool, tx: &mut Tx) -> bool {
        let shelf = self.update_properties(tx);
        if !self.show_preview {
            self.let_go_of_hidden_preview();
            return shelf;
        }
        let Some(entry) = self.current.at_cursor().cloned() else {
            if !self.current.loaded {
                return shelf;
            }
            self.preview.stop();
            if matches!(self.preview.shown, Shown::Nothing) {
                return shelf;
            }
            self.replace_shown(Shown::Nothing, FileEntry::default(), None);
            return true;
        };
        if self.preview.loads.is_wanted(&entry.path) {
            if again {
                self.preview.recheck.set(tx.clock() + CHANGED, tx);
            }
            return shelf;
        }
        if self.preview.size[0] <= 0.0 && !entry.is_dir {
            // Images are loaded for the pane's size. `pane_resized` goes on once it has one.
        } else if !self.is_shown(&entry) {
            self.load(entry, 1, None, None, tx);
            self.preview.slow.set(tx.clock() + SLOW, tx);
        } else if !entry.is_dir && (again || self.preview.lacks_its_page()) {
            self.load_again(Some(entry), tx);
        }
        shelf
    }

    /// Loads the file shown once more: for a larger pane, or, given its listed entry, in case it changed.
    fn load_again(&mut self, listed: Option<FileEntry>, tx: &mut Tx) {
        let pdf = self.preview.pdf();
        let page = pdf.map_or(1, |pdf| pdf.page);
        let known = (self.preview.entry.clone(), self.preview.stamp);
        match listed {
            // The file may be what it was, but the page isn't.
            Some(entry) if self.preview.lacks_its_page() => self.load(entry, page, None, None, tx),
            Some(entry) => self.load(entry, page, None, Some(known), tx),
            None => self.load(known.0, page, pdf.and_then(|pdf| pdf.pages), None, tx),
        }
    }

    /// `known` is what the file was when last loaded: if it still is, nothing happens.
    fn load(&mut self, entry: FileEntry, page: u32, pages: Option<u32>, known: Option<(FileEntry, Option<Stamp>)>, tx: &mut Tx) {
        let (options, sorting, family) = (self.preview.options(), self.options, self.look.family);
        let (path, now) = (entry.path.clone(), tx.clock());
        let job = |cancel| load::Job { entry, page, pages, known, options, sorting, family, cancel };
        self.preview.slow.clear();
        self.preview.started = now;
        self.preview.begun.set(now + SLOW, tx);
        if let Err(e) = self.preview.loads.start(path, now, job) {
            scout_core::logging::error(&format!("can't start loading a preview: {e}"));
        }
    }

    fn preview_loaded(&mut self, id: u64, loaded: Loaded, last: bool, tx: &mut Tx) -> bool {
        // Moves that wait to be applied may leave the file.
        let moved = self.settle(tx);
        if last && let Some(worked) = loaded.worked() {
            self.preview.loads.count(id, worked);
        }
        let Some(arrived) = self.preview.loads.arrived(id, last) else { return moved };
        if arrived == Arrived::Wanted {
            self.preview.slow.clear();
            self.preview.begun.clear();
        }
        tx.instant();
        match loaded {
            Loaded::Unchanged => return moved,
            Loaded::Folder { entry, listed, sorted_by, vigil } => {
                let options = self.options;
                let same = self.is_shown(&entry);
                self.replace_shown(Shown::Folder, entry, None);
                let path = self.preview.entry.path.clone();
                if self.preview.inside_watched && self.inside.path != path {
                    // Or coming back to the old one before the new one is watched would add nothing, and report nothing.
                    self.inside.close();
                    self.watch();
                }
                self.inside.open(&path);
                self.inside.fill_sorted(listed, sorted_by, options);
                // Watching it begins later, and the first report then says nothing else. What happened meanwhile is known.
                self.inside.since = vigil.map_or(Since::Unknown, Since::Listed);
                // Listings asked for before are of another folder, or older.
                self.inside.listed = self.inside.asked;
                self.preview.rested.set(tx.clock() + RESTED, tx);
                if !same {
                    self.inside.viewport.height.set(self.preview.size[1]);
                    self.inside.viewport.offset.set(0.0);
                    tx.scroll_to_instant(ui::columns::key(Slot::Inside), 0.0, 0.0);
                }
                self.place_cursor(Slot::Inside, tx);
            }
            Loaded::File(entry, stamp, preview) => {
                let same = self.is_shown(&entry);
                let old = std::mem::replace(&mut self.preview.shown, Shown::Nothing);
                let old = if same { old } else { Shown::Nothing };
                let shown = self.shown(preview, old);
                self.replace_shown(shown, entry, stamp);
                self.text_starts(tx);
                if arrived == Arrived::Wanted {
                    self.turn_back(tx);
                }
            }
        }
        true
    }

    fn shown(&self, preview: Preview, old: Shown) -> Shown {
        let old_image = |old| match old {
            Shown::Image(image) => Some(image),
            _ => None,
        };
        let target = target(&self.preview.options());
        match preview {
            Preview::Text(text) => Shown::Text(match old {
                // Where it was scrolled to stays.
                Shown::Text(old) => old.with(text),
                _ => Text::new(text),
            }),
            Preview::Image(image) => Shown::Image(Image::new(image, None, target, old_image(old))),
            Preview::Pdf { image, page, pages } => {
                Shown::Image(Image::new(image, Some(Pdf { page, pages }), target, old_image(old)))
            }
            Preview::Info { description, note } => Shown::Info { description, note },
        }
    }

    fn replace_shown(&mut self, shown: Shown, entry: FileEntry, stamp: Option<Stamp>) {
        let folder = matches!(shown, Shown::Folder);
        self.preview.watch.set((!folder && !entry.path.as_os_str().is_empty()).then(|| entry.path.clone()));
        self.preview.next_frame.clear();
        self.preview.shown = shown;
        self.preview.entry = entry;
        self.preview.stamp = stamp;
        if !folder && !self.inside.path.as_os_str().is_empty() {
            self.inside.close();
            self.preview.rested.clear();
            if self.preview.inside_watched {
                self.watch();
            }
        }
    }

    /// Whose preview is on its way, once the old one has stood there for too long.
    fn show_waiting(&mut self) -> bool {
        let Some(wanted) = self.preview.loads.wanted() else { return false };
        let Some(entry) = self.current.at_cursor().filter(|e| e.path == wanted).cloned() else { return false };
        // The cursor rests, so nobody looks for the files it passed.
        self.preview.loads.stop_passed();
        if entry.is_dir {
            self.replace_shown(Shown::Nothing, FileEntry::default(), None);
            return true;
        }
        let shown = if EntryKind::of(&entry) == EntryKind::Archive {
            Shown::Waiting { words: "reading archive…".into(), as_text: true }
        } else {
            Shown::Waiting { words: caption(&entry), as_text: false }
        };
        self.replace_shown(shown, entry, None);
        true
    }

    /// The file was written to. Several writes in a row are looked at once.
    pub(crate) fn preview_file_changed(&mut self, path: &Path, tx: &mut Tx) {
        if self.preview.entry.path == path && !self.preview.recheck.is_set() {
            self.preview.recheck.set(tx.clock() + CHANGED, tx);
        }
    }

    pub(crate) fn pane_resized(&mut self, size: [f32; 2], tx: &mut Tx) {
        let scale = tx.scale();
        if (size, scale) == (self.preview.size, self.preview.scale) {
            tx.live_only();
            return;
        }
        tx.instant();
        if self.preview.size[0] <= 0.0 && size[0] > 0.0 {
            self.preview.follow.set(tx.clock(), tx);
        }
        self.preview.size = size;
        self.preview.scale = scale;
        if self.preview.wants_larger_image() {
            self.preview.resized.set(tx.clock() + RESIZED, tx);
        }
    }

    /// `J` is 1 and `K` is -1, times the count. Turns the pages of a PDF.
    pub(crate) fn scroll_preview(&mut self, by: i64, tx: &mut Tx) {
        if !self.preview_is_current() {
            return;
        }
        tx.instant();
        match &self.preview.shown {
            Shown::Folder => {
                let (row, view) = (self.look.row_height(), &self.inside.viewport);
                let last = (self.inside.len() as f32 * row - view.height.get()).max(0.0);
                let y = (view.offset.get() + by as f32 * STEP * row).clamp(0.0, last);
                view.offset.set(y);
                tx.scroll_to_instant(ui::columns::key(Slot::Inside), 0.0, y);
            }
            Shown::Text(text) => {
                let (x, y) = text.scrolled(0.0, by as f32 * STEP, &self.look);
                tx.scroll_to_instant(KEY, x, y);
            }
            Shown::Image(_) => self.turn_page(by, tx),
            Shown::Nothing | Shown::Waiting { .. } | Shown::Info { .. } => {}
        }
    }

    /// Stops at the first and last page. Pages turned past before they were drawn are skipped.
    fn turn_page(&mut self, by: i64, tx: &mut Tx) {
        let Some(Pdf { page, pages: Some(pages) }) = self.preview.pdf() else { return };
        let to = i64::from(page).saturating_add(by).clamp(1, i64::from(pages)) as u32;
        if to == page {
            return;
        }
        let entry = self.preview.entry.clone();
        if let Shown::Image(image) = &mut self.preview.shown {
            image.pdf = Some(Pdf { page: to, pages: Some(pages) });
            image.caption = format!("{} · page {to} of {pages}", caption(&entry));
        }
        self.load(entry, to, Some(pages), None, tx);
    }

    /// A PDF that changed on disk may have lost the page that was shown.
    fn turn_back(&mut self, tx: &mut Tx) {
        if let Some(Pdf { page, pages: Some(pages) }) = self.preview.pdf()
            && page > pages
        {
            self.turn_page(0, tx);
        }
    }

    /// Shows an animation's next frame when it is due. It rests while nobody can see it.
    fn animate(&mut self, now: f64, tx: &mut Tx) {
        let seen = tx.window_visible() && self.preview_is_current();
        let pane = &mut self.preview;
        let Shown::Image(Image { pixels: Some(pixels), player: Some(player), .. }) = &mut pane.shown else { return };
        if !seen || player.is_over() {
            pane.next_frame.clear();
            return;
        }
        let due = pane.next_frame.at;
        if pane.next_frame.rings(now, tx) {
            let frame = player.advance();
            pixels.set_shared(frame.width, frame.height, frame.rgba.clone());
        }
        if !pane.next_frame.is_set() && !player.is_over() {
            // On time however late this ran, but without catching up on whole frames.
            let next = due.map_or(now, |due| due.max(now - player.delay())) + player.delay();
            pane.next_frame.set(next, tx);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{Duration, Instant};

    use rune::{Env, Runtime};

    use super::*;
    use crate::window::{Places, SIZE, app};

    /// A window on `home`, whose first entry is the folder `inside`.
    fn window(root: &Path) -> Runtime<Scout> {
        fs::create_dir_all(root.join("home/inside")).unwrap();
        fs::write(root.join("home/other.txt"), "other").unwrap();
        let places = Places {
            home: root.join("home"),
            here: root.join("home"),
            downloads: root.join("home/Downloads"),
            config: None,
            state: root.join("state.json"),
            trash: root.join("Trash"),
            stylix: root.join("palette.json"),
            temp: root.join("temp"),
            terminal: None,
        };
        let app = app(places, Some(&root.join("home")));
        let mut window = app.headless_runtime(SIZE, Env { system_dark: true, scale: 1.0 });
        draw_until(&mut window, "the folder's preview", |s| s.is_idle() && matches!(s.preview.shown, Shown::Folder));
        window
    }

    fn draw_until(window: &mut Runtime<Scout>, what: &str, done: impl Fn(&Scout) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done(&window.state) {
            assert!(Instant::now() < deadline, "never happened: {what}");
            std::thread::sleep(Duration::from_millis(1));
            window.frame(0.016);
        }
    }

    #[test]
    fn a_report_that_comes_while_the_cursor_is_away_still_counts() {
        let root = tempfile::tempdir().unwrap();
        let mut window = window(root.path());
        let inside = root.path().join("home/inside");
        fs::write(inside.join("early"), "").unwrap();
        window.update(move |s, tx| {
            // It has rested there and is watched, and the one report that this began comes while the cursor is away.
            s.preview.rested.clear();
            s.preview.inside_is_watched(&inside);
            s.set_cursor(1, tx);
            s.update_preview(false, tx);
            s.folders_changed(&[inside]);
            s.set_cursor(0, tx);
        });
        let has_early = |s: &Scout| s.inside.rows().any(|e| e.name == "early");
        draw_until(&mut window, "the file made before the watch", has_early);
    }

    #[test]
    fn a_load_come_back_to_is_hurried_like_any_other() {
        let root = tempfile::tempdir().unwrap();
        let mut window = window(root.path());
        window.update(|s, tx| {
            s.set_cursor(1, tx);
            s.update_preview(false, tx);
            assert!(s.preview.begun.is_set());
            // It passes the file, and nothing of either is shown yet.
            s.preview.shown = Shown::Nothing;
            s.set_cursor(0, tx);
            assert!(!s.preview.begun.is_set());
            s.set_cursor(1, tx);
            assert!(s.preview.loads.is_wanted(&s.current.at_cursor().unwrap().path.clone()));
            assert!(s.preview.begun.is_set() && s.preview.slow.is_set(), "nobody looks whether it ever begins");
        });
    }
}
