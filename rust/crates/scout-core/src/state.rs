//! state.json, readable by the Qt build and written the way it does. Qt source: state.cpp.

use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::{clipboard, commands};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub tabs: Vec<PathBuf>,
    pub active: usize,
}

/// $XDG_STATE_HOME/scout/state.json
pub fn default_path() -> PathBuf {
    commands::xdg_dir(std::env::var_os("XDG_STATE_HOME"), &commands::home_dir(), ".local/state").join("scout/state.json")
}

/// What scout remembers between runs. Kept apart from scout.conf so a config managed by Nix never fights it.
/// A missing or broken file counts as empty, and the next change replaces it.
pub struct StateFile {
    pub path: PathBuf,
}

const FONT_SIZE: &str = "font-size";
const SESSION: &str = "session";
/// Beside "tabs" when a folder's name isn't valid UTF-8, which the text there can't hold.
const TAB_URLS: &str = "tab-urls";

impl StateFile {
    pub fn font_size(&self) -> Option<f64> {
        self.load().ok()?.get(FONT_SIZE)?.as_f64()
    }
    pub fn set_font_size(&self, points: Option<f64>) -> io::Result<()> {
        self.update(|root| {
            match points {
                Some(points) => root.insert(FONT_SIZE.to_owned(), json!(points)),
                None => root.remove(FONT_SIZE),
            };
        })
    }
    /// The tabs of the window closed last. There may be none in it.
    pub fn session(&self) -> Option<Session> {
        let root = self.load().ok()?;
        let session = root.get(SESSION)?.as_object()?;
        let strings = |key| session.get(key).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
        let mut tabs: Vec<PathBuf> = strings("tabs").map(PathBuf::from).collect();
        let exact: Vec<PathBuf> = strings(TAB_URLS).filter_map(clipboard::path_from_url).collect();
        // Someone may have edited one list and not the other; `tabs` is the one both builds know.
        if exact.iter().map(|tab| tab.to_string_lossy()).eq(strings("tabs")) {
            tabs = exact;
        }
        let active = session.get("active").and_then(Value::as_f64).filter(|n| n.fract() == 0.0 && *n <= f64::from(i32::MAX));
        // Negative numbers become 0.
        Some(Session { tabs, active: active.unwrap_or_default() as usize })
    }
    pub fn set_session(&self, session: &Session) -> io::Result<()> {
        let tabs: Vec<_> = session.tabs.iter().map(|tab| tab.to_string_lossy()).collect();
        let mut value = json!({"tabs": tabs, "active": session.active});
        if session.tabs.iter().any(|tab| tab.to_str().is_none()) {
            value[TAB_URLS] = session.tabs.iter().map(|tab| clipboard::file_url(tab)).collect();
        }
        self.update(|root| {
            root.insert(SESSION.to_owned(), value);
        })
    }

    fn load(&self) -> io::Result<Map<String, Value>> {
        let bytes = match fs::read(&self.path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Map::new()),
            read => read?,
        };
        let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
        Ok(match serde_json::from_slice(text) {
            Ok(Value::Object(root)) => root,
            _ => Map::new(),
        })
    }

    /// The new file replaces the old one in one step. The lock, which the Qt build takes too, keeps another scout
    /// process from saving in between our read and our write.
    fn update(&self, change: impl FnOnce(&mut Map<String, Value>)) -> io::Result<()> {
        fs::create_dir_all(folder_of(&self.path))?;
        let mut lock_path = self.path.clone().into_os_string();
        lock_path.push(".lock");
        // Some network file systems have no locks. Saving matters more there than the rare lost update.
        let lock = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(lock_path);
        let _held = lock.and_then(|file| file.lock().map(|()| file));
        let mut root = self.load()?;
        change(&mut root);
        let mut text = String::new();
        write_json(&Value::Object(root), 0, &mut text);
        text.push('\n');
        replace(&self.path, text.as_bytes())
    }
}

/// A bare file name is in the current folder.
fn folder_of(path: &Path) -> &Path {
    match path.parent() {
        Some(folder) if folder.as_os_str().is_empty() => Path::new("."),
        Some(folder) => folder,
        None => Path::new("/"),
    }
}

/// Keeps a symlink, the file's permissions, and a file made read-only on purpose.
fn replace(path: &Path, contents: &[u8]) -> io::Result<()> {
    let target = follow_links(path)?;
    let permissions = match OpenOptions::new().write(true).open(&target).and_then(|old: File| old.metadata()) {
        Ok(old) => Some(old.permissions()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let mode = if permissions.is_some() { 0o600 } else { 0o666 };
    let mut file = tempfile::Builder::new()
        .prefix("state.json.")
        .permissions(Permissions::from_mode(mode))
        .tempfile_in(folder_of(&target))?;
    if let Some(permissions) = permissions {
        file.as_file().set_permissions(permissions)?;
    }
    file.write_all(contents)?;
    // Not synced: on a busy disk that takes seconds, in which a window can't zoom or close. Only a power cut could lose
    // the file, and then it counts as empty.
    file.persist(&target)?;
    Ok(())
}

/// The file a chain of symlinks ends at, whether or not it exists yet.
fn follow_links(path: &Path) -> io::Result<PathBuf> {
    let mut target = path.to_owned();
    for _ in 0..40 {
        if !target.is_symlink() {
            return Ok(target);
        }
        let next = fs::read_link(&target)?;
        target = folder_of(&target).join(next);
    }
    Err(io::Error::other("Too many levels of symbolic links"))
}

/// The layout of `QJsonDocument::toJson`, so the two builds don't rewrite each other's formatting.
fn write_json(value: &Value, indent: usize, out: &mut String) {
    let mut list = |open: char, close: char, items: Vec<(Option<&String>, &Value)>| {
        out.push(open);
        let last = items.len();
        for (i, (key, item)) in items.into_iter().enumerate() {
            out.push('\n');
            out.push_str(&" ".repeat(4 * (indent + 1)));
            if let Some(key) = key {
                write_json(&Value::String(key.clone()), 0, out);
                out.push_str(": ");
            }
            write_json(item, indent + 1, out);
            if i + 1 < last {
                out.push(',');
            }
        }
        out.push('\n');
        out.push_str(&" ".repeat(4 * indent));
        out.push(close);
    };
    match value {
        Value::Object(map) => {
            let mut items: Vec<_> = map.iter().map(|(key, item)| (Some(key), item)).collect();
            items.sort_by_key(|(key, _)| *key);
            list('{', '}', items);
        }
        Value::Array(items) => list('[', ']', items.iter().map(|item| (None, item)).collect()),
        Value::Number(number) => match number.as_f64() {
            Some(whole) if number.is_f64() && whole.fract() == 0.0 && whole.abs() < 1e15 => {
                out.push_str(&(whole as i64).to_string());
            }
            _ => out.push_str(&number.to_string()),
        },
        other => out.push_str(&other.to_string()),
    }
}

impl Session {
    /// Without folders that are gone, and with `active` still on the same tab, or on the one before it if that
    /// tab is gone. `None` when none is left; if there were tabs to begin with, the window then opens at home.
    /// Qt source: restoreSession in mainwindow.cpp.
    pub fn resolve(&self) -> Option<Self> {
        let mut active = 0;
        let mut tabs = Vec::new();
        for (i, tab) in self.tabs.iter().enumerate().filter(|(_, tab)| tab.is_dir()) {
            if i <= self.active {
                active = tabs.len();
            }
            tabs.push(tab.clone());
        }
        (!tabs.is_empty()).then_some(Self { tabs, active })
    }
}

/// The text size: configured, or what zoom left behind. Qt source: setFontSize, zoom, resetZoom in theme.cpp.
/// `zoomed` is what belongs in the state file after each change.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Zoom {
    pub configured: f64,
    pub zoomed: Option<f64>,
}

const POINTS: (f64, f64) = (6.0, 32.0);

impl Zoom {
    /// `remembered` is [`StateFile::font_size`], which anyone may have edited.
    pub fn new(configured: f64, remembered: Option<f64>) -> Self {
        Self { configured, zoomed: remembered.map(|points| points.clamp(POINTS.0, POINTS.1)) }
    }
    pub fn points(&self) -> f64 {
        self.zoomed.unwrap_or(self.configured)
    }
    /// Stays within 6 to 32.
    pub fn by(&mut self, points: f64) {
        self.zoomed = Some((self.points() + points).clamp(POINTS.0, POINTS.1));
    }
    /// `set font-size`. From scout.conf it is only the default; typed, it replaces any remembered zoom.
    pub fn configure(&mut self, points: f64, forget_zoom: bool) {
        self.configured = points.clamp(POINTS.0, POINTS.1);
        if forget_zoom {
            self.reset();
        }
    }
    pub fn reset(&mut self) {
        self.zoomed = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::symlink;

    fn state(root: &tempfile::TempDir) -> StateFile {
        StateFile { path: root.path().join("scout/state.json") }
    }

    fn write(state: &StateFile, text: &str) {
        fs::create_dir_all(state.path.parent().unwrap()).unwrap();
        fs::write(&state.path, text).unwrap();
    }

    #[test]
    fn remembers_font_size_and_session() {
        let root = tempfile::tempdir().unwrap();
        let state = state(&root);
        assert_eq!((state.font_size(), state.session()), (None, None));
        state.set_font_size(Some(11.0)).unwrap();
        let session = Session { tabs: vec!["/a \"b\"".into(), "/ü".into()], active: 1 };
        state.set_session(&session).unwrap();
        assert_eq!((state.font_size(), state.session()), (Some(11.0), Some(session)));
        let expected = r#"{
    "font-size": 11,
    "session": {
        "active": 1,
        "tabs": [
            "/a \"b\"",
            "/ü"
        ]
    }
}
"#;
        assert_eq!(fs::read_to_string(&state.path).unwrap(), expected);
        state.set_font_size(None).unwrap();
        assert_eq!(state.font_size(), None);
        assert!(state.session().is_some());
    }

    #[test]
    fn keeps_keys_it_does_not_know() {
        let root = tempfile::tempdir().unwrap();
        let state = state(&root);
        write(&state, r#"{"zebra": [1, 2.5, {}, []], "apple": {"n": null, "t": "\u0001"}, "font-size": "big"}"#);
        assert_eq!(state.font_size(), None);
        state.set_font_size(Some(10.5)).unwrap();
        let root: Value = serde_json::from_slice(&fs::read(&state.path).unwrap()).unwrap();
        let expected = json!({"zebra": [1, 2.5, {}, []], "apple": {"n": null, "t": "\u{1}"}, "font-size": 10.5});
        assert_eq!(root, expected);
    }

    #[test]
    fn a_broken_file_counts_as_empty_and_is_replaced() {
        let root = tempfile::tempdir().unwrap();
        let state = state(&root);
        for broken in ["", "{\"font-size\": 12", "[12]", "{\"session\": []}", "\"\\ud800\""] {
            write(&state, broken);
            assert_eq!((state.font_size(), state.session()), (None, None), "{broken}");
        }
        state.set_font_size(Some(12.0)).unwrap();
        assert_eq!(state.font_size(), Some(12.0));
        write(&state, "{\"session\": {\"tabs\": [\"/a\", 3, \"/b\"], \"active\": -2}}");
        assert_eq!(state.session(), Some(Session { tabs: vec!["/a".into(), "/b".into()], active: 0 }));
        write(&state, "{\"session\": {\"tabs\": 1, \"active\": 1.5}}");
        assert_eq!(state.session(), Some(Session { tabs: vec![], active: 0 }));
    }

    #[test]
    fn folders_that_are_not_utf8_come_back() {
        let root = tempfile::tempdir().unwrap();
        let state = state(&root);
        let odd = PathBuf::from(OsStr::from_bytes(b"/t/b\xffd%"));
        let session = Session { tabs: vec!["/a".into(), odd], active: 1 };
        state.set_session(&session).unwrap();
        assert_eq!(state.session(), Some(session));
        let saved: Value = serde_json::from_slice(&fs::read(&state.path).unwrap()).unwrap();
        assert_eq!(saved["session"]["tabs"], json!(["/a", "/t/b\u{fffd}d%"]));

        write(&state, r#"{"session": {"tabs": ["/a", "/new"], "tab-urls": ["file:///a", "file:///old"]}}"#);
        assert_eq!(state.session().unwrap().tabs, [Path::new("/a"), Path::new("/new")]);
    }

    /// scout -> elsewhere/folder and state.json -> ../real.json: that is elsewhere/real.json, not xdg/real.json.
    #[test]
    fn follows_links_as_the_kernel_does() {
        let root = tempfile::tempdir().unwrap();
        let at = |below: &str| root.path().join(below);
        fs::create_dir(at("xdg")).unwrap();
        fs::create_dir_all(at("elsewhere/folder")).unwrap();
        symlink("../elsewhere/folder", at("xdg/scout")).unwrap();
        let state = StateFile { path: at("xdg/scout/state.json") };
        symlink("../real.json", &state.path).unwrap();
        fs::write(at("xdg/real.json"), "someone else's").unwrap();
        state.set_font_size(Some(6.5)).unwrap();
        assert_eq!(state.font_size(), Some(6.5));
        assert!(state.path.is_symlink());
        assert!(fs::read_to_string(at("elsewhere/real.json")).unwrap().contains("6.5"));
        assert_eq!(fs::read_to_string(at("xdg/real.json")).unwrap(), "someone else's");
    }

    #[test]
    fn replaces_the_file_a_link_names_and_keeps_its_mode() {
        let root = tempfile::tempdir().unwrap();
        let state = state(&root);
        let real = root.path().join("real.json");
        fs::create_dir(root.path().join("scout")).unwrap();
        symlink("../real.json", &state.path).unwrap();
        state.set_font_size(Some(9.0)).unwrap();
        fs::set_permissions(&real, Permissions::from_mode(0o640)).unwrap();
        state.set_font_size(Some(8.0)).unwrap();
        assert!(state.path.is_symlink());
        assert_eq!(fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o640);
        assert_eq!(state.font_size(), Some(8.0));

        fs::set_permissions(&real, Permissions::from_mode(0o440)).unwrap();
        if OpenOptions::new().write(true).open(&real).is_ok() {
            println!("running as root, so a read-only file can't be tested");
            return;
        }
        let error = state.set_font_size(Some(7.0)).unwrap_err();
        assert_eq!(crate::os_message(&error), "Permission denied");
        assert_eq!(state.font_size(), Some(8.0));
        let left = fs::read_dir(root.path()).unwrap().count();
        assert_eq!(left, 2, "no temporary files stay behind");
    }

    #[test]
    fn an_unreadable_file_is_left_alone() {
        let root = tempfile::tempdir().unwrap();
        let state = state(&root);
        write(&state, "{\"font-size\": 9}");
        fs::set_permissions(&state.path, Permissions::from_mode(0o200)).unwrap();
        if fs::read(&state.path).is_ok() {
            println!("running as root, so an unreadable file can't be tested");
            return;
        }
        assert_eq!((state.font_size(), state.session()), (None, None));
        let error = state.set_font_size(Some(7.0)).unwrap_err();
        assert_eq!(crate::os_message(&error), "Permission denied");
        fs::set_permissions(&state.path, Permissions::from_mode(0o600)).unwrap();
        assert_eq!(state.font_size(), Some(9.0));
    }

    #[test]
    fn concurrent_saves_all_land() {
        let root = tempfile::tempdir().unwrap();
        let path = state(&root).path;
        std::thread::scope(|scope| {
            for i in 0..8 {
                let state = StateFile { path: path.clone() };
                scope.spawn(move || state.update(|root| drop(root.insert(format!("key{i}"), json!(i)))).unwrap());
            }
        });
        assert_eq!(StateFile { path }.load().unwrap().len(), 8);
    }

    #[test]
    fn a_session_loses_folders_that_are_gone() {
        let root = tempfile::tempdir().unwrap();
        let folder = |name: &str| root.path().join(name);
        for name in ["a", "b"] {
            fs::create_dir(folder(name)).unwrap();
        }
        let resolve = |names: &[&str], active| {
            Session { tabs: names.iter().map(|n| folder(n)).collect(), active }.resolve().map(|s| (s.tabs.len(), s.active))
        };
        assert_eq!(resolve(&["a", "gone", "b"], 2), Some((2, 1)));
        assert_eq!(resolve(&["a", "gone", "b"], 1), Some((2, 0)));
        assert_eq!(resolve(&["gone", "b"], 0), Some((1, 0)));
        assert_eq!(resolve(&["a", "b"], 9), Some((2, 1)));
        assert_eq!(resolve(&["gone"], 0), None);
        assert_eq!(resolve(&[], 0), None);
    }

    #[test]
    fn zoom_stays_in_range_and_resets() {
        let mut zoom = Zoom::new(10.5, None);
        zoom.by(1.0);
        zoom.configure(9.0, false);
        assert_eq!((zoom.points(), zoom.zoomed), (11.5, Some(11.5)));
        zoom.by(100.0);
        assert_eq!(zoom.points(), 32.0);
        zoom.by(-100.0);
        assert_eq!(zoom.points(), 6.0);
        zoom.reset();
        assert_eq!(zoom.points(), 9.0);
        zoom.by(1.0);
        zoom.configure(12.0, true);
        assert_eq!((zoom.points(), zoom.zoomed), (12.0, None));
        assert_eq!(Zoom::new(10.0, Some(400.0)).points(), 32.0);
    }
}
