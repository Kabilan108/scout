//! Installed applications and terminals. Owner: C4. Qt source: desktopentry.cpp.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::clipboard::push_url_byte;
use crate::launcher;
use crate::mime::MimeDatabase;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopApp {
    /// "org.gnome.Loupe.desktop"
    pub id: String,
    pub name: String,
    pub exec: String,
    pub icon: String,
    pub file: PathBuf,
    pub terminal: bool,
    pub mime_types: Vec<String>,
}

impl DesktopApp {
    /// One argv per program to start; %f apps start once per file.
    pub fn command_lines(&self, paths: &[PathBuf]) -> Vec<Vec<OsString>> {
        let terminal = if self.terminal { terminal_program() } else { None };
        self.command_lines_in(terminal.as_deref(), paths)
    }

    /// `terminal` is the program that shows apps with Terminal=true.
    pub fn command_lines_in(&self, terminal: Option<&str>, paths: &[PathBuf]) -> Vec<Vec<OsString>> {
        let tokens = split_exec(&self.exec);
        let mentions = |codes: [&str; 2]| tokens.iter().any(|t| codes.iter().any(|code| t.contains(code)));
        let once_per_file = mentions(["%f", "%u"]);
        let takes_files = once_per_file || mentions(["%F", "%U"]);
        let expand = |files: &[PathBuf]| {
            let mut argv: Vec<OsString> = Vec::new();
            for token in &tokens {
                match token.as_str() {
                    "%F" => argv.extend(files.iter().map(|f| f.clone().into_os_string())),
                    "%U" => argv.extend(files.iter().map(|f| launch_url(f).into())),
                    "%i" if self.icon.is_empty() => {}
                    "%i" => argv.extend(["--icon".into(), self.icon.clone().into()]),
                    _ => {
                        let word = self.expand_word(token, files.first());
                        if !word.is_empty() {
                            argv.push(word);
                        }
                    }
                }
            }
            if !takes_files {
                argv.extend(files.iter().map(|f| f.clone().into_os_string()));
            }
            if let Some(terminal) = terminal.filter(|_| self.terminal) {
                let before = std::iter::once(terminal.to_owned()).chain(terminal_exec_args(terminal));
                argv.splice(0..0, before.map(OsString::from));
            }
            argv
        };
        if once_per_file && paths.len() > 1 {
            paths.iter().map(|path| expand(std::slice::from_ref(path))).collect()
        } else {
            vec![expand(paths)]
        }
    }

    fn expand_word(&self, token: &str, file: Option<&PathBuf>) -> OsString {
        let mut out = OsString::new();
        let mut chars = token.chars();
        while let Some(c) = chars.next() {
            let code = if c == '%' { chars.next() } else { None };
            match code {
                None => out.push(c.encode_utf8(&mut [0; 4])),
                Some('f') => out.push(file.map_or(OsStr::new(""), |f| f.as_os_str())),
                Some('u') => out.push(file.map(|f| launch_url(f)).unwrap_or_default()),
                Some('c') => out.push(&self.name),
                Some('k') => out.push(&self.file),
                Some('%') => out.push("%"),
                Some(_) => {}
            }
        }
        out
    }

    /// `activation_token` lets the new window take the focus.
    pub fn launch(&self, paths: &[PathBuf], folder: &Path, activation_token: Option<&str>) -> Result<(), String> {
        for argv in self.command_lines(paths) {
            if let Some((program, arguments)) = argv.split_first() {
                launcher::start_detached(program, arguments, folder, activation_token)
                    .map_err(|_| format!("could not start {}", crate::display_name(program)))?;
            }
        }
        Ok(())
    }
}

/// A file URL as apps get it: only what would change its meaning is escaped, so spaces stay.
fn launch_url(path: &Path) -> String {
    let mut url = String::from("file://");
    for chunk in path.as_os_str().as_bytes().utf8_chunks() {
        for c in chunk.valid().chars() {
            match u8::try_from(c) {
                Ok(byte) if c.is_ascii() && c != ' ' => push_url_byte(&mut url, byte),
                _ => url.push(c),
            }
        }
        chunk.invalid().iter().for_each(|&b| push_url_byte(&mut url, b));
    }
    url
}

/// The .desktop files and mimeapps.list files, read once.
#[derive(Debug, Default)]
pub struct DesktopApps {
    /// Every id found, also those that can't be used: they hide the same id in later folders.
    apps: HashMap<String, DesktopApp>,
    by_mime: HashMap<String, Vec<String>>,
    levels: Vec<Level>,
    mime: Option<Arc<MimeDatabase>>,
}

/// One mimeapps.list, by MIME type.
#[derive(Debug, Default)]
struct Level {
    defaults: HashMap<String, Vec<String>>,
    added: HashMap<String, Vec<String>>,
    removed: HashMap<String, Vec<String>>,
}

type Groups = HashMap<String, HashMap<String, String>>;

impl DesktopApps {
    /// From the user's XDG folders.
    pub fn load() -> Self {
        let set = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
        let folders = |home: &str, fallback: &str, system: &str, default: &str| {
            let first = set(home).map_or_else(|| home_folder().join(fallback), PathBuf::from);
            let rest = set(system).unwrap_or_else(|| default.into());
            let rest: Vec<_> = std::env::split_paths(&rest).filter(|p| !p.as_os_str().is_empty()).collect();
            std::iter::once(first).chain(rest).collect::<Vec<_>>()
        };
        let desktops = set("XDG_CURRENT_DESKTOP").unwrap_or_default().to_string_lossy().to_lowercase();
        Self::load_from(
            &folders("XDG_DATA_HOME", ".local/share", "XDG_DATA_DIRS", "/usr/local/share:/usr/share"),
            &folders("XDG_CONFIG_HOME", ".config", "XDG_CONFIG_DIRS", "/etc/xdg"),
            &desktops.split(':').filter(|d| !d.is_empty()).map(str::to_owned).collect::<Vec<_>>(),
        )
    }

    /// Folders in order of precedence. `desktops` is XDG_CURRENT_DESKTOP, split and lowercased.
    pub fn load_from(data: &[PathBuf], config: &[PathBuf], desktops: &[String]) -> Self {
        let mut found = Self::default();
        let mut seen = HashSet::new();
        let app_folders: Vec<_> = data.iter().filter(|d| seen.insert(*d)).map(|d| d.join("applications")).collect();
        for folder in &app_folders {
            let mut files = Vec::new();
            find_desktop_files(folder, &mut files);
            for file in files {
                found.add(folder, file);
            }
        }
        for folder in config.iter().chain(&app_folders) {
            let names = desktops.iter().map(|d| format!("{d}-mimeapps.list")).chain(["mimeapps.list".to_owned()]);
            found.levels.extend(names.filter_map(|name| Level::read(&folder.join(name))));
        }
        found
    }

    /// Uses this database for parents and aliases instead of the user's.
    pub fn with_mime(self, mime: Arc<MimeDatabase>) -> Self {
        Self { mime: Some(mime), ..self }
    }

    fn add(&mut self, folder: &Path, file: PathBuf) {
        let id = file.strip_prefix(folder).unwrap_or(&file).to_string_lossy().replace('/', "-");
        if self.apps.contains_key(&id) {
            return;
        }
        let mut groups = read_groups(&file).unwrap_or_default();
        let mut entry = groups.remove("Desktop Entry").unwrap_or_default();
        let kind = entry.remove("Type");
        let mut take = |key: &str| entry.remove(key).unwrap_or_default();
        let usable = kind.is_none_or(|kind| kind == "Application") && take("Hidden") != "true";
        let app = DesktopApp {
            id: id.clone(),
            name: take("Name"),
            exec: if usable { take("Exec") } else { String::new() },
            icon: take("Icon"),
            file,
            terminal: take("Terminal") == "true",
            mime_types: split_list(&take("MimeType")),
        };
        if !app.exec.is_empty() {
            for mime in &app.mime_types {
                self.by_mime.entry(mime.clone()).or_default().push(id.clone());
            }
        }
        self.apps.insert(id, app);
    }

    /// Apps that open every one of these types, the user's default first.
    pub fn apps_for(&self, mime_types: &[String]) -> Vec<&DesktopApp> {
        let Some((first, others)) = mime_types.split_first() else { return Vec::new() };
        let mut apps = self.candidates(first);
        for mime in others {
            let other = self.candidates(mime);
            apps.retain(|app| other.iter().any(|o| o.id == app.id));
        }
        apps
    }

    /// Freedesktop's mime-apps specification: the default is the first installed app in the list
    /// that wins, and a removal only hides associations from its own list and lower ones.
    fn candidates(&self, mime: &str) -> Vec<&DesktopApp> {
        let database = self.mime.clone().unwrap_or_else(MimeDatabase::shared);
        let mut chain = vec![mime.to_owned()];
        if let Some(known) = database.for_mime(mime) {
            chain.extend(database.aliases_of(&known.name));
            chain.extend(database.ancestors(&known.name));
        }
        let mut found: Vec<&DesktopApp> = Vec::new();
        let mut push = |id: &String| {
            let app = self.find(id);
            if let Some(app) = app.filter(|app| !found.iter().any(|f| f.id == app.id)) {
                found.push(app);
            }
        };
        let none = Vec::new();
        for mime in &chain {
            let mut defaults = self.levels.iter().filter_map(|level| level.defaults.get(mime)).flatten();
            if let Some(default) = defaults.find(|id| self.find(id).is_some()) {
                push(default);
            }
            let mut removed: HashSet<&String> = HashSet::new();
            for level in &self.levels {
                level.added.get(mime).unwrap_or(&none).iter().filter(|id| !removed.contains(id)).for_each(&mut push);
                removed.extend(level.removed.get(mime).unwrap_or(&none));
            }
            self.by_mime.get(mime).unwrap_or(&none).iter().filter(|id| !removed.contains(id)).for_each(&mut push);
        }
        found
    }

    /// By name.
    pub fn all(&self) -> Vec<&DesktopApp> {
        let mut apps: Vec<_> = self.apps.values().filter(|app| !app.exec.is_empty()).collect();
        apps.sort_by_cached_key(|app| (app.name.to_lowercase(), app.id.clone()));
        apps
    }

    pub fn find(&self, id: &str) -> Option<&DesktopApp> {
        self.apps.get(id).filter(|app| !app.exec.is_empty())
    }
}

impl Level {
    fn read(file: &Path) -> Option<Self> {
        let mut groups = read_groups(file)?;
        let mut take = |group: &str| {
            let keys = groups.remove(group).unwrap_or_default();
            keys.into_iter().map(|(mime, ids)| (mime, split_list(&ids))).collect()
        };
        Some(Self {
            defaults: take("Default Applications"),
            added: take("Added Associations"),
            removed: take("Removed Associations"),
        })
    }
}

/// Sorted, so that apps with equal claims to a type keep their order between runs.
/// Skips hidden files and folders, and doesn't follow links to folders.
fn find_desktop_files(folder: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    let mut entries: Vec<_> = entries.flatten().filter(|e| !e.file_name().as_bytes().starts_with(b".")).collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            find_desktop_files(&path, found);
        } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("desktop")) && path.is_file() {
            found.push(path);
        }
    }
}

/// The groups of an INI file. The first of two equal keys counts.
fn read_groups(file: &Path) -> Option<Groups> {
    let bytes = std::fs::read(file).ok()?;
    let text = String::from_utf8_lossy(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes));
    let mut groups = Groups::new();
    let mut group = String::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            name.clone_into(&mut group);
        } else if let Some((key, value)) = line.split_once('=').filter(|(key, _)| !key.is_empty()) {
            let keys = groups.entry(group.clone()).or_default();
            keys.entry(key.trim().to_owned()).or_insert_with(|| value.trim().to_owned());
        }
    }
    Some(groups)
}

fn split_list(value: &str) -> Vec<String> {
    value.split(';').filter(|item| !item.is_empty()).map(str::to_owned).collect()
}

/// `\s`, `\n`, `\t` and `\\` in a .desktop file's value.
fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        let escaped = if c == '\\' { chars.next() } else { None };
        out.push(match escaped {
            None => c,
            Some('s') => ' ',
            Some('n') => '\n',
            Some('t') => '\t',
            Some(other) => other,
        });
    }
    out
}

pub fn split_exec(exec: &str) -> Vec<String> {
    let exec = unescape(exec);
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quoted = false;
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                word.get_or_insert_default();
            }
            '\\' if quoted => word.get_or_insert_default().push(chars.next().unwrap_or(c)),
            c if !quoted && c.is_whitespace() => words.extend(word.take()),
            c => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    words
}

pub fn terminal_program() -> Option<String> {
    let terminal = std::env::var("TERMINAL").ok();
    terminal_program_from(terminal.as_deref(), std::env::var_os("PATH").as_deref())
}

/// `terminal` is $TERMINAL and `path` is $PATH.
pub fn terminal_program_from(terminal: Option<&str>, path: Option<&OsStr>) -> Option<String> {
    let known = ["ghostty", "kitty", "foot", "alacritty", "wezterm", "konsole", "gnome-terminal", "xterm"];
    let mut candidates = terminal.filter(|t| !t.is_empty()).into_iter().chain(known);
    candidates.find(|name| launcher::find_executable(OsStr::new(name), path).is_some()).map(str::to_owned)
}

fn program_name(terminal: &str) -> &str {
    terminal.rsplit('/').next().unwrap_or(terminal)
}

pub fn terminal_folder_args(terminal: &str, folder: &Path) -> Vec<OsString> {
    let joined = || {
        let mut option = OsString::from("--working-directory=");
        option.push(folder);
        vec![option]
    };
    let folder = || folder.as_os_str().to_owned();
    match program_name(terminal) {
        "ghostty" | "foot" | "alacritty" | "gnome-terminal" => joined(),
        "kitty" => vec!["--directory".into(), folder()],
        "wezterm" => vec!["start".into(), "--cwd".into(), folder()],
        "konsole" => vec!["--workdir".into(), folder()],
        _ => Vec::new(),
    }
}

/// Arguments that go before the command a terminal should run.
pub fn terminal_exec_args(terminal: &str) -> Vec<String> {
    let args: &[&str] = match program_name(terminal) {
        "kitty" => &[],
        "wezterm" => &["start", "--"],
        "gnome-terminal" => &["--"],
        _ => &["-e"],
    };
    args.iter().map(|&arg| arg.to_owned()).collect()
}

fn home_folder() -> PathBuf {
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map_or_else(|| "/".into(), PathBuf::from)
}

/// The folder `gd` opens: XDG_DOWNLOAD_DIR from user-dirs.dirs, as QStandardPaths reads it. Any
/// value counts, even `""` or a relative one, and "$HOME" is replaced whatever follows it.
pub fn downloads_folder() -> PathBuf {
    let home = home_folder();
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|c| c.is_absolute());
    downloads_folder_in(&home, &config.unwrap_or_else(|| home.join(".config")))
}

pub fn downloads_folder_in(home: &Path, config: &Path) -> PathBuf {
    let text = std::fs::read(config.join("user-dirs.dirs")).unwrap_or_default();
    let lines = text.split(|&b| b == b'\n').map(|line| line.strip_suffix(b"\r").unwrap_or(line));
    let Some(value) = lines.filter_map(|line| line.strip_prefix(b"XDG_DOWNLOAD_DIR=")).next_back() else {
        return home.join("Downloads");
    };
    let quoted = value.strip_prefix(b"\"").and_then(|v| v.strip_suffix(b"\"")).filter(|v| !v.is_empty());
    let value = quoted.unwrap_or(value);
    let mut folder = match value.strip_prefix(b"$HOME") {
        Some(rest) => [home.as_os_str().as_bytes(), rest].concat(),
        None => value.to_vec(),
    };
    if folder.len() > 1 && folder.ends_with(b"/") {
        folder.pop();
    }
    OsString::from_vec(folder).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(exec: &str) -> DesktopApp {
        DesktopApp { id: "a.desktop".into(), name: "A".into(), exec: exec.into(), ..DesktopApp::default() }
    }

    fn write(path: PathBuf, content: impl AsRef<[u8]>) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn mime_database() -> Arc<MimeDatabase> {
        let data = std::env::var_os("SCOUT_MIME_DIR").expect("SCOUT_MIME_DIR names shared-mime-info's share folder");
        Arc::new(MimeDatabase::load(&[data.into()]))
    }

    fn ids(apps: &[&DesktopApp]) -> Vec<String> {
        apps.iter().map(|a| a.id.clone()).collect()
    }

    #[test]
    fn exec_lines_expand_to_commands() {
        assert_eq!(split_exec("foo --title \"a b\" %F"), ["foo", "--title", "a b", "%F"]);
        let paths: [PathBuf; 2] = ["/a".into(), "/b".into()];
        assert_eq!(app("m %F").command_lines(&paths).len(), 1);
        let lines = app("s --open=%u").command_lines(&paths);
        assert_eq!(lines, [["s", "--open=file:///a"], ["s", "--open=file:///b"]]);
        assert_eq!(app("b").command_lines(&paths[..1]), [["b", "/a"]]);
    }

    #[test]
    fn odd_exec_lines() {
        assert_eq!(split_exec(""), [""; 0]);
        assert_eq!(split_exec("  a\\tb  \"\" c\"d e\"f \"open"), ["a", "b", "", "cd ef", "open"]);
        assert_eq!(split_exec("a \"b\\\\\\\\c\" \\"), ["a", "b\\c", "\\"]);
        let file = [PathBuf::from("/a")];
        assert_eq!(app("a % %x \"\" 5%").command_lines(&file), [["a", "%", "5%", "/a"]]);
        assert_eq!(app("a %i %f").command_lines(&file), [["a", "/a"]]);
        assert_eq!(app("a %f %u").command_lines(&[]), [["a"]]);
        assert_eq!(app("").command_lines(&[]), [[""; 0]]);
    }

    #[test]
    fn names_that_are_not_utf8_reach_the_program() {
        let file = [PathBuf::from(OsStr::from_bytes(b"/t/caf\xe9 \xc3\xa9"))];
        let one = |exec: &str| app(exec).command_lines(&file)[0][1].as_bytes().to_vec();
        for exec in ["a", "a %f", "a %F"] {
            assert_eq!(one(exec), b"/t/caf\xe9 \xc3\xa9", "{exec}");
        }
        assert_eq!(one("a --file=%f"), b"--file=/t/caf\xe9 \xc3\xa9");
        for exec in ["a %u", "a %U"] {
            assert_eq!(one(exec), b"file:///t/caf%E9 \xc3\xa9", "{exec}");
        }
    }

    #[test]
    fn terminal_apps_run_inside_the_terminal() {
        let app = DesktopApp { terminal: true, ..app("top %f") };
        let file = [PathBuf::from("/a")];
        assert_eq!(app.command_lines_in(Some("/bin/wezterm"), &file), [["/bin/wezterm", "start", "--", "top", "/a"]]);
        assert_eq!(app.command_lines_in(Some("foot"), &file), [["foot", "-e", "top", "/a"]]);
        assert_eq!(app.command_lines_in(None, &file), [["top", "/a"]]);
        let plain = DesktopApp { terminal: false, ..app };
        assert_eq!(plain.command_lines_in(Some("foot"), &file), [["top", "/a"]]);
    }

    #[test]
    fn removals_only_affect_lower_lists() {
        let root = tempfile::tempdir().unwrap();
        let at = |name: &str| root.path().join(name);
        for id in ["scout-test-a", "scout-test-b"] {
            let entry = format!("[Desktop Entry]\nType=Application\nName={id}\nExec={id} %f\nMimeType=text/x-scouttest;\n");
            write(at(&format!("data/applications/{id}.desktop")), entry);
        }
        write(at("system/applications/mimeapps.list"), "[Removed Associations]\ntext/x-scouttest=scout-test-a.desktop;\n");
        write(
            at("config/mimeapps.list"),
            "[Default Applications]\ntext/x-scouttest=scout-test-b.desktop;\n\
             [Added Associations]\ntext/x-scouttest=scout-test-a.desktop;\n",
        );
        let apps = DesktopApps::load_from(&[at("data"), at("system")], &[at("config")], &[]).with_mime(mime_database());
        assert_eq!(ids(&apps.apps_for(&["text/x-scouttest".into()])), ["scout-test-b.desktop", "scout-test-a.desktop"]);
    }

    #[test]
    fn equal_apps_keep_one_order_and_linked_folders_are_skipped() {
        let root = tempfile::tempdir().unwrap();
        let entry = |name: &str| format!("[Desktop Entry]\nName={name}\nExec=x\nMimeType=x/y;\n");
        for name in ["c", "a", "b"] {
            write(root.path().join(format!("applications/{name}.desktop")), entry(name));
        }
        write(root.path().join("elsewhere/d.desktop"), entry("d"));
        write(root.path().join("elsewhere/bad.desktop"), b"[Desktop Entry]\nName=\xff\nExec=x\nMimeType=x/bad\n");
        let link =
            |to: &str, name: &str| std::os::unix::fs::symlink(root.path().join(to), root.path().join("applications").join(name));
        link("elsewhere", "folder").unwrap();
        link("elsewhere/d.desktop", "linked.desktop").unwrap();
        link("elsewhere/bad.desktop", "bad.desktop").unwrap();
        link("nowhere", "broken.desktop").unwrap();
        let apps = DesktopApps::load_from(&[root.path().into()], &[], &[]).with_mime(mime_database());
        assert_eq!(ids(&apps.apps_for(&["x/y".into()])), ["a.desktop", "b.desktop", "c.desktop", "linked.desktop"]);
        assert_eq!(apps.find("bad.desktop").unwrap().name, "\u{fffd}");
        assert!(apps.find("broken.desktop").is_none());
    }

    #[test]
    fn the_terminal_is_the_users_or_the_first_known_one() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let program = |name: &str, mode: u32| {
            let file = root.path().join(name);
            write(file.clone(), "");
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
            file.to_str().unwrap().to_owned()
        };
        let mine = program("mine", 0o755);
        program("ghostty", 0o644);
        program("foot", 0o755);
        program("xterm", 0o755);
        let find = |terminal: Option<&str>| terminal_program_from(terminal, Some(root.path().as_os_str()));
        assert_eq!(find(Some("mine")).as_deref(), Some("mine"));
        assert_eq!(find(Some(&mine)), Some(mine));
        for terminal in [None, Some(""), Some("missing"), Some("ghostty")] {
            assert_eq!(find(terminal).as_deref(), Some("foot"));
        }
        assert_eq!(terminal_program_from(None, Some(OsStr::new("/nonexistent"))), None);
    }

    #[test]
    fn the_downloads_folder_follows_user_dirs() {
        let config = tempfile::tempdir().unwrap();
        let ask = |content: &[u8]| {
            std::fs::write(config.path().join("user-dirs.dirs"), content).unwrap();
            downloads_folder_in(Path::new("/home/you"), config.path())
        };
        let rows: [(&[u8], &[u8]); 9] = [
            (b"", b"/home/you/Downloads"),
            (b"XDG_DESKTOP_DIR=\"$HOME/x\"\n", b"/home/you/Downloads"),
            (b"#XDG_DOWNLOAD_DIR=\"$HOME/x\"\n XDG_DOWNLOAD_DIR=\"/y\"\n", b"/home/you/Downloads"),
            (b"XDG_DOWNLOAD_DIR=\"$HOME/downloads\"\n", b"/home/you/downloads"),
            (b"XDG_DOWNLOAD_DIR=\"$HOME/\"\n", b"/home/you"),
            (b"XDG_DOWNLOAD_DIR=\"/data/a b/\"\r\n", b"/data/a b"),
            (b"XDG_DOWNLOAD_DIR=/plain", b"/plain"),
            (b"XDG_DOWNLOAD_DIR=\"/first\"\nXDG_DOWNLOAD_DIR=\"/last\"\n", b"/last"),
            (b"XDG_DOWNLOAD_DIR=\"$HOME/caf\xe9\"\n", b"/home/you/caf\xe9"),
        ];
        for (content, expected) in rows {
            assert_eq!(ask(content).as_os_str().as_bytes(), expected);
        }
        assert_eq!(downloads_folder_in(Path::new("/h"), Path::new("/nonexistent")), Path::new("/h/Downloads"));
    }
}
