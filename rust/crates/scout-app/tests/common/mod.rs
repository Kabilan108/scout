//! A window with no display, on folders of its own.
#![allow(dead_code, reason = "each test file uses a part")]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rune::{App, Env, Key, KeyEvent, Mods, PhysicalInput, Runtime};
use scout_app::window::{Places, SIZE, Scout, app};

pub struct Window {
    pub rt: Runtime<Scout>,
    pub root: tempfile::TempDir,
}

/// Only for what never happens: a busy disk can take many seconds.
const PATIENCE: Duration = Duration::from_secs(60);
/// Seconds between frames.
const FRAME: f64 = 0.016;

pub fn root() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    for folder in ["home", "state", "config", "temp"] {
        std::fs::create_dir(root.path().join(folder)).unwrap();
    }
    root
}

pub fn places(root: &Path) -> Places {
    Places {
        home: root.join("home"),
        here: root.join("home"),
        downloads: root.join("home/Downloads"),
        config: Some(root.join("config/scout.conf")),
        state: root.join("state/state.json"),
        trash: root.join("Trash"),
        stylix: root.join("config/palette.json"),
        temp: root.join("temp"),
        terminal: root.join("terminal").to_str().map(Into::into),
    }
}

impl Window {
    /// `start` is relative to the test's root.
    pub fn open(root: tempfile::TempDir, start: &str) -> Self {
        let start = root.path().join(start);
        Self::open_at(root, Some(&start))
    }

    /// Without a path, it restores the saved session.
    pub fn open_at(root: tempfile::TempDir, start: Option<&Path>) -> Self {
        let app = app(places(root.path()), start);
        Self::of(root, app)
    }

    pub fn of(root: tempfile::TempDir, app: App<Scout>) -> Self {
        let rt = app.headless_runtime(SIZE, Env { system_dark: true, scale: 1.0 });
        let mut window = Self { rt, root };
        window.settle();
        window
    }

    /// Every folder is listed before the window is laid out for the first time, as when the compositor takes its time.
    pub fn listed_first(root: tempfile::TempDir, app: App<Scout>, size: (f32, f32)) -> Self {
        let mut window = Self { rt: app.headless_runtime(size, Env { system_dark: true, scale: 1.0 }), root };
        let deadline = Instant::now() + PATIENCE;
        while !(window.rt.state.current.loaded && window.rt.state.parent.loaded) {
            assert!(Instant::now() < deadline, "the folders were never listed");
            std::thread::sleep(Duration::from_millis(1));
            window.rt.drain_headless_handle_updates();
        }
        assert_eq!(window.rt.state.current.viewport.height.get(), 0.0, "nothing is laid out yet");
        window
    }

    /// The next start of the program on the same files.
    pub fn reopened(self, start: &str) -> Self {
        Self::open(self.root, start)
    }

    pub fn path(&self, below: &str) -> PathBuf {
        self.root.path().join(below)
    }

    pub fn frame(&mut self) {
        self.rt.frame(FRAME);
    }

    /// Draws until every folder is listed.
    pub fn settle(&mut self) {
        let deadline = Instant::now() + PATIENCE;
        self.frame();
        self.frame();
        while !self.rt.state.is_idle() {
            assert!(Instant::now() < deadline, "the window never settled");
            std::thread::sleep(Duration::from_millis(2));
            self.frame();
        }
        self.frame();
    }

    /// Types characters, then settles.
    pub fn keys(&mut self, text: &str) {
        for c in text.chars() {
            self.rt.key(KeyEvent { key: Key::Text(c.into()), mods: Mods::NONE });
        }
        self.settle();
    }

    pub fn press(&mut self, key: Key, mods: Mods) {
        self.rt.key(KeyEvent { key, mods });
        self.settle();
    }

    /// Presses a key that the system then repeats so many times.
    pub fn hold(&mut self, key: Key, mods: Mods, repeats: usize) {
        self.press(key.clone(), mods);
        for _ in 0..repeats {
            self.rt.repeat_key(KeyEvent { key: key.clone(), mods });
            self.settle();
        }
    }

    /// Runs a command line without drawing afterwards.
    pub fn run_now(&mut self, line: &str) {
        self.rt.update(|s, tx| {
            s.run_line(line, None, tx);
        });
    }

    /// Clicks the element with this key inside the one keyed `within`.
    pub fn click_in(&mut self, within: &str, key: &str, mods: Mods) {
        let inside = |path: &str| path.split('/').any(|part| part == within);
        let elements = self.rt.elements();
        let found = elements.into_iter().find(|e| e.key.as_deref() == Some(key) && inside(&e.path));
        let [x, y, width, height] = found.unwrap_or_else(|| panic!("no {key} in {within}")).rect;
        self.rt.physical_input(PhysicalInput::Modifiers(mods));
        self.click(x + width / 2.0, y + height / 2.0);
        self.rt.physical_input(PhysicalInput::Modifiers(Mods::NONE));
    }

    /// Draws until it is so.
    pub fn wait_for(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done(self) {
            assert!(Instant::now() < deadline, "never happened: {what}");
            std::thread::sleep(Duration::from_millis(2));
            self.frame();
        }
    }

    /// Goes to a file as the palette's `cd` does.
    pub fn go(&mut self, below: &str) {
        let path = self.path(below);
        self.rt.update(move |s, tx| {
            s.cd(&path, None, true, tx);
        });
        self.settle();
    }

    pub fn under_cursor(&self) -> String {
        self.rt.state.current.at_cursor().map(|e| e.name.to_string_lossy().into_owned()).unwrap_or_default()
    }

    pub fn names(&self) -> Vec<String> {
        self.rt.state.current.rows().map(|e| e.name.to_string_lossy().into_owned()).collect()
    }

    /// Lets time pass, a frame at a time.
    pub fn wait(&mut self, seconds: f64) {
        for _ in 0..(seconds / FRAME).ceil() as usize {
            self.frame();
        }
    }

    pub fn run(&mut self, line: &str) {
        self.run_now(line);
        self.settle();
    }

    pub fn resize(&mut self, width: f32, height: f32) {
        self.rt.set_viewport((width, height), 1.0);
        self.settle();
    }

    /// Where the element with this key is: left, top, width, height.
    pub fn rect(&self, key: &str) -> Option<[f32; 4]> {
        self.rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.rect)
    }

    /// The texts inside the element with this key, with their places, in the order they were drawn.
    pub fn texts_in(&self, key: &str) -> Vec<(String, [f32; 4])> {
        let elements = self.rt.elements();
        let Some(path) = elements.iter().find(|e| e.key.as_deref() == Some(key)).map(|e| format!("{}/", e.path)) else {
            return Vec::new();
        };
        elements.into_iter().filter(|e| e.path.starts_with(&path)).filter_map(|e| Some((e.text?, e.rect))).collect()
    }

    pub fn shows(&self, key: &str, words: &str) -> bool {
        self.texts_in(key).iter().any(|(text, _)| text == words)
    }

    pub fn click(&mut self, x: f32, y: f32) {
        self.rt.pointer_move(x, y);
        self.rt.pointer_down(x, y);
        self.frame();
        self.rt.pointer_up(x, y);
        self.settle();
    }

    /// Every key in one frame, as a fast typist or a slow machine gives them.
    pub fn burst(&mut self, keys: &[(Key, Mods)]) {
        for (key, mods) in keys {
            self.rt.key(KeyEvent { key: key.clone(), mods: *mods });
        }
        self.settle();
    }

    pub fn ctrl(&mut self, c: char) {
        self.press(Key::Command(c), CTRL);
    }

    pub fn click_on(&mut self, key: &str) {
        let [x, y, w, h] = self.rect(key).unwrap();
        self.click(x + w / 2.0, y + h / 2.0);
    }

    /// What the open prompt holds.
    pub fn typed(&self) -> &str {
        self.rt.state.prompt.as_ref().expect("no prompt is open").text()
    }

    pub fn right_click(&mut self, x: f32, y: f32) {
        self.rt.pointer_move(x, y);
        self.rt.secondary_down(x, y);
        self.rt.secondary_up(x, y);
        self.settle();
    }

    /// The middle of a row of the middle column.
    pub fn row_at(&self, name: &str) -> (f32, f32) {
        let row = self.names().iter().position(|n| n == name).unwrap_or_else(|| panic!("no row {name}"));
        let [x, y, w, _] = self.rect("current-column").unwrap();
        let height = self.rt.state.look.row_height();
        (x + w / 2.0, y + (row as f32 + 0.5) * height - self.rt.state.current.viewport.offset.get())
    }

    pub fn message(&self) -> &str {
        self.rt.state.message.as_ref().map_or("", |m| m.text.as_str())
    }

    /// Draws until it happens.
    pub fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !done(self) {
            assert!(Instant::now() < deadline, "never happened: {what} (message: {})", self.message());
            std::thread::sleep(Duration::from_millis(2));
            self.frame();
        }
    }
}

/// As Rune reports Ctrl on Linux.
pub const CTRL: Mods = Mods { ctrl: true, cmd: true, ..Mods::NONE };
pub const SHIFT: Mods = Mods { shift: true, ..Mods::NONE };
pub const ALT: Mods = Mods { alt: true, ..Mods::NONE };

/// A key that types `c`.
pub fn plain(c: char) -> (Key, Mods) {
    (Key::Text(c.into()), Mods::NONE)
}
