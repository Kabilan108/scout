//! File dialogs without the dialog. Owner: C6. Qt source: chooser.cpp and the chooser parts of mainwindow.cpp.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use crate::entry::FileEntry;
use crate::mime::{self, MimeType};
use crate::{display_name, fileops, os_message};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilterRule {
    /// "*.png"
    Glob(String),
    /// "image/*"
    Mime(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileFilter {
    pub name: String,
    pub rules: Vec<FilterRule>,
}

impl FileFilter {
    /// Goes by the name alone, for folders too: callers show folders whatever the filter says.
    pub fn accepts(&self, entry: &FileEntry) -> bool {
        self.accepts_with(entry, &SystemTypes)
    }

    fn accepts_with(&self, entry: &FileEntry, types: &impl Types) -> bool {
        let name = display_name(&entry.name);
        let mut found = None;
        self.rules.is_empty()
            || self.rules.iter().any(|rule| match rule {
                FilterRule::Glob(pattern) => glob_accepts(pattern, &name),
                FilterRule::Mime(pattern) if pattern == "*/*" || pattern == "*" => true,
                FilterRule::Mime(pattern) => {
                    let mime = found.get_or_insert_with(|| types.of(&name));
                    match pattern.strip_suffix('*').filter(|group| group.ends_with('/')) {
                        Some(group) => mime.name.starts_with(group) || types.ancestors(mime).iter().any(|a| a.starts_with(group)),
                        None => types.inherits(mime, pattern),
                    }
                }
            })
    }
}

/// The MIME database, so that tests can bring their own instead of the user's.
trait Types {
    fn of(&self, name: &str) -> MimeType;
    fn ancestors(&self, mime: &MimeType) -> Vec<String>;
    fn inherits(&self, mime: &MimeType, pattern: &str) -> bool;
}

struct SystemTypes;

impl Types for SystemTypes {
    fn of(&self, name: &str) -> MimeType {
        mime::for_name(name)
    }
    fn ancestors(&self, mime: &MimeType) -> Vec<String> {
        mime.ancestors()
    }
    fn inherits(&self, mime: &MimeType, pattern: &str) -> bool {
        mime.inherits(pattern)
    }
}

/// Ignores case. Going back only to the last `*` keeps a hostile pattern from taking exponential time.
fn glob_accepts(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    let (mut p, mut n) = (0, 0);
    let mut star = None;
    loop {
        if pattern.get(p) == Some(&'*') {
            star = Some((p + 1, n));
            p += 1;
            continue;
        }
        if n == name.len() {
            return p == pattern.len();
        }
        let step = match pattern.get(p) {
            Some('?') => Some(1),
            Some('[') => match class_accepts(&pattern[p + 1..], name[n]) {
                Some((true, length)) => Some(length + 1),
                Some((false, _)) => None,
                None => return false,
            },
            Some(&c) => same_letter(c, name[n]).then_some(1),
            None => None,
        };
        if let Some(step) = step {
            p += step;
            n += 1;
        } else if let Some((after, from)) = star {
            star = Some((after, from + 1));
            (p, n) = (after, from + 1);
        } else {
            return false;
        }
    }
}

fn same_letter(a: char, b: char) -> bool {
    a == b || a.to_lowercase().eq(b.to_lowercase()) || a.to_uppercase().eq(b.to_uppercase())
}

/// `class` starts after the "[". Returns whether `c` is in it and its length with the "]", or `None` when it never ends.
fn class_accepts(class: &[char], c: char) -> Option<(bool, usize)> {
    let start = usize::from(matches!(class.first(), Some('!' | '^')));
    let end = start + 1 + class.get(start + 1..)?.iter().position(|&c| c == ']')?;
    let set = &class[start..end];
    let cases: Vec<char> = [c].into_iter().chain(c.to_lowercase()).chain(c.to_uppercase()).collect();
    let mut inside = false;
    let mut i = 0;
    while i < set.len() {
        if i + 2 < set.len() && set[i + 1] == '-' {
            inside |= cases.iter().any(|c| (set[i]..=set[i + 2]).contains(c));
            i += 3;
        } else {
            inside |= cases.contains(&set[i]);
            i += 1;
        }
    }
    Some((inside != (start == 1), end + 1))
}

/// A checkbox when it has no options, otherwise a list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Choice {
    pub id: String,
    pub label: String,
    /// `(id, label)`
    pub options: Vec<(String, String)>,
    pub selected: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChooserMode {
    #[default]
    Open,
    Save,
    SaveFiles,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChooserRequest {
    pub mode: ChooserMode,
    pub title: String,
    pub accept_label: String,
    pub multiple: bool,
    pub directory: bool,
    pub filters: Vec<FileFilter>,
    pub current_filter: Option<usize>,
    pub choices: Vec<Choice>,
    /// Save: the suggested name.
    pub current_name: String,
    pub current_folder: PathBuf,
    /// Save: an existing file to start from.
    pub current_file: Option<PathBuf>,
    /// SaveFiles: the names being saved.
    pub files: Vec<OsString>,
    /// The portal's window handle, "wayland:..." or "x11:...".
    pub parent_window: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChooserResult {
    pub paths: Vec<PathBuf>,
    pub filter: Option<usize>,
    /// `(id, selected)`
    pub choices: Vec<(String, String)>,
}

/// What a dialog starts with. Qt source: setChooser in mainwindow.cpp.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Start {
    pub window_title: String,
    pub folder: PathBuf,
    pub select: Option<OsString>,
    pub name: String,
    /// Bytes of `name` to preselect: the part before the extension.
    pub name_selection: std::ops::Range<usize>,
}
pub fn start(request: &ChooserRequest) -> Start {
    let window_title = match (request.title.as_str(), request.mode, request.directory) {
        ("", ChooserMode::Open, true) => "Select Folder",
        ("", ChooserMode::Open, false) => "Open File",
        ("", _, _) => "Save File",
        (title, _, _) => title,
    };
    let file = request.current_file.as_deref();
    let file_name = file.and_then(Path::file_name);
    let (folder, select) = match file.and_then(Path::parent) {
        Some(parent) if parent.is_dir() => (parent, file_name),
        _ => (request.current_folder.as_path(), None),
    };
    let name = match request.mode {
        ChooserMode::Save if request.current_name.is_empty() => file_name.map(display_name).unwrap_or_default(),
        ChooserMode::Save => request.current_name.clone(),
        _ => String::new(),
    };
    let stem = name.rfind('.').filter(|&dot| dot > 0).unwrap_or(name.len());
    Start {
        window_title: window_title.into(),
        folder: folder.into(),
        select: select.map(OsStr::to_owned),
        name,
        name_selection: 0..stem,
    }
}

/// `(hint, accept button)`. Qt source: updateChooserHint, and ChooserBar for the button's mnemonics.
pub fn labels(request: &ChooserRequest, folder: &Path, home: &Path) -> (String, String) {
    let or = |default: &str| match without_mnemonics(&request.accept_label) {
        label if label.is_empty() => default.to_owned(),
        label => label,
    };
    let (mut hint, accept) = match request.mode {
        ChooserMode::Open if request.directory => {
            let name = match folder.file_name() {
                _ if folder == home => "~".into(),
                Some(name) => display_name(name),
                None => "/".into(),
            };
            let hint = "l open folder · Ctrl-Enter select this folder · Esc cancel";
            (hint.to_owned(), format!("{} “{name}”", or("Select")))
        }
        ChooserMode::Open if request.multiple => {
            ("Enter choose · Space mark several · Ctrl-Enter choose marked · Esc cancel".into(), or("Open"))
        }
        ChooserMode::Open => ("Enter choose · Esc cancel".into(), or("Open")),
        ChooserMode::Save => ("Tab name ⇄ folders · Enter save · Esc cancel".into(), or("Save")),
        ChooserMode::SaveFiles => {
            let count = request.files.len();
            let files = if count == 1 { "file" } else { "files" };
            (format!("l open folder · Ctrl-Enter save {count} {files} here · Esc cancel"), or("Save here"))
        }
    };
    if !request.filters.is_empty() {
        hint.push_str(" · Alt-f file type");
    }
    (hint, as_on_a_button(&accept))
}

/// The portal marks a mnemonic with "_" and writes a real underscore as "__".
fn without_mnemonics(label: &str) -> String {
    let mut chars = label.chars().peekable();
    let mut out = String::new();
    while let Some(c) = chars.next() {
        if c != '_' || chars.peek() == Some(&'_') {
            out.push(c);
        }
    }
    out
}

/// A button takes "&" as its own mnemonic mark, in folder names too, and shows "&&" as "&".
fn as_on_a_button(text: &str) -> String {
    let mut chars = text.chars();
    let mut out = String::new();
    while let Some(c) = chars.next() {
        out.extend(if c == '&' { chars.next() } else { Some(c) });
    }
    out
}

/// What accepting does. Qt source: chooserAccept and chooserSave in mainwindow.cpp.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Accept(Vec<PathBuf>),
    /// Ask first; accept this path on yes.
    ConfirmReplace(PathBuf),
    /// The name is a folder: go there and put the suggested name back.
    EnterFolder(PathBuf),
    /// Put this name in the field and focus it.
    UseName(OsString),
    Problem(String),
}

/// The window when the user accepts.
#[derive(Clone, Copy, Debug)]
pub struct Situation<'a> {
    pub folder: &'a Path,
    /// In the order the user sees.
    pub marks: &'a [PathBuf],
    pub cursor: Option<&'a FileEntry>,
    /// The text of the name field.
    pub name: &'a str,
    /// A file was opened, rather than the accept button pressed.
    pub from_cursor: bool,
    pub home: &'a Path,
}
pub fn accept(request: &ChooserRequest, now: Situation<'_>) -> Decision {
    let file = now.cursor.filter(|e| !e.is_dir);
    match request.mode {
        ChooserMode::Open => {
            let paths: Vec<PathBuf> = if request.multiple && !now.marks.is_empty() {
                now.marks.iter().filter(|p| p.is_dir() == request.directory).cloned().collect()
            } else if request.directory {
                if !now.folder.is_dir() {
                    return no_such_folder(now.folder, now.home);
                }
                vec![now.folder.into()]
            } else {
                file.iter().map(|e| e.path.clone()).collect()
            };
            match (paths.is_empty(), request.directory) {
                (false, _) => Decision::Accept(paths),
                (true, true) => Decision::Problem("mark folders to choose them".into()),
                (true, false) => Decision::Problem("pick a file".into()),
            }
        }
        ChooserMode::Save => match file {
            Some(entry) if now.from_cursor => Decision::UseName(entry.name.clone()),
            _ => save(request, now),
        },
        ChooserMode::SaveFiles if !now.folder.is_dir() => no_such_folder(now.folder, now.home),
        ChooserMode::SaveFiles => save_files(&request.files, now.folder),
    }
}

fn no_such_folder(folder: &Path, home: &Path) -> Decision {
    Decision::Problem(format!("no such folder: {}", tilde(folder, home)))
}

fn save(request: &ChooserRequest, now: Situation<'_>) -> Decision {
    let typed = now.name.trim();
    if typed.is_empty() {
        return Decision::Problem("type a file name".into());
    }
    let shown = [request.current_file.as_deref().and_then(Path::file_name), now.cursor.map(|e| e.name.as_os_str())];
    // The field shows U+FFFD for bytes that aren't UTF-8, so such a name stands for the one it was filled with.
    let unclear = now.name.contains(char::REPLACEMENT_CHARACTER);
    let path = match shown.into_iter().flatten().find(|name| unclear && display_name(name) == now.name) {
        Some(name) => now.folder.join(name),
        None if typed == "~" => now.home.into(),
        None => match typed.strip_prefix("~/") {
            Some(rest) => now.home.join(rest.trim_start_matches('/')),
            None => now.folder.join(typed),
        },
    };
    let path = clean_path(&path);
    if path.is_dir() {
        return Decision::EnterFolder(path);
    }
    if typed.ends_with('/') || typed.ends_with("/.") {
        return no_such_folder(&path, now.home);
    }
    match path.parent() {
        Some(parent) if !parent.is_dir() => no_such_folder(parent, now.home),
        _ => match is_free(&path) {
            Ok(true) => Decision::Accept(vec![path]),
            Ok(false) => Decision::ConfirmReplace(path),
            Err(problem) => Decision::Problem(problem),
        },
    }
}

/// Only "not found" means free. After any other error the file may well be there.
fn is_free(path: &Path) -> Result<bool, String> {
    match path.symlink_metadata() {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => {
            let name = display_name(path.file_name().unwrap_or(path.as_os_str()));
            Err(format!("cannot save {name}: {}", os_message(&e)))
        }
    }
}

/// The name a caller wants a file saved under: up to the first NUL, without any folders.
/// `None` when what's left names no file.
pub fn plain_file_name(name: &OsStr) -> Option<&OsStr> {
    let bytes = name.as_bytes().split(|&b| b == 0).next()?;
    let last = bytes.rsplit(|&b| b == b'/').next()?;
    (!matches!(last, b"" | b"." | b"..")).then(|| OsStr::from_bytes(last))
}

fn save_files(names: &[OsString], folder: &Path) -> Decision {
    let mut taken = HashSet::new();
    let mut paths = Vec::new();
    for given in names {
        let Some(name) = plain_file_name(given).map(OsStr::to_owned) else {
            return Decision::Problem(format!("not a file name: “{}”", display_name(given)));
        };
        let numbered = (2..1000).map(|i| {
            let mut other = name.clone();
            other.push(format!(" ({i})"));
            other
        });
        // Two files with the same name must not get the same destination.
        let free = std::iter::once(name.clone())
            .chain(numbered)
            .filter_map(|name| fileops::unique_destination(folder, &name))
            .find(|path| !taken.contains(path));
        let Some(path) = free else {
            return Decision::Problem(format!("no free name for {}", display_name(&name)));
        };
        if let Err(problem) = is_free(&path) {
            return Decision::Problem(problem);
        }
        taken.insert(path.clone());
        paths.push(path);
    }
    Decision::Accept(paths)
}

/// Resolves "." and ".." by name, without looking at the disk.
pub fn clean_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir if matches!(out.components().next_back(), Some(Component::Normal(_))) => {
                out.pop();
            }
            Component::ParentDir if out.has_root() => {}
            part => out.push(part),
        }
    }
    out
}

fn tilde(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) if !home.as_os_str().is_empty() => format!("~/{}", display_name(rest.as_os_str())),
        _ => display_name(path.as_os_str()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mime::MimeDatabase;
    use std::os::unix::ffi::OsStringExt;

    struct TestTypes(MimeDatabase);

    impl Types for TestTypes {
        fn of(&self, name: &str) -> MimeType {
            self.0.for_path(&Path::new("/nonexistent").join(name))
        }
        fn ancestors(&self, mime: &MimeType) -> Vec<String> {
            self.0.ancestors(&mime.name)
        }
        fn inherits(&self, mime: &MimeType, pattern: &str) -> bool {
            mime.name == pattern || self.ancestors(mime).iter().any(|a| a == pattern)
        }
    }

    fn entry(path: &Path) -> FileEntry {
        FileEntry { name: path.file_name().unwrap().to_owned(), path: path.into(), is_dir: path.is_dir(), ..FileEntry::default() }
    }

    /// notes.md, file2.txt, alpha/one.md and beta/ under a folder that is also the home.
    struct Tree(tempfile::TempDir);

    impl Tree {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            for folder in ["alpha", "beta"] {
                std::fs::create_dir(root.path().join(folder)).unwrap();
            }
            for file in ["notes.md", "file2.txt", "alpha/one.md"] {
                std::fs::write(root.path().join(file), "").unwrap();
            }
            Self(root)
        }
        fn at(&self, name: &str) -> PathBuf {
            self.0.path().join(name)
        }
        fn now<'a>(&'a self, folder: &'a Path) -> Situation<'a> {
            Situation { folder, marks: &[], cursor: None, name: "", from_cursor: false, home: self.0.path() }
        }
    }

    #[test]
    fn filters_match_qt() {
        let data = std::env::var_os("SCOUT_MIME_DIR").expect("SCOUT_MIME_DIR names shared-mime-info's share folder");
        let types = TestTypes(MimeDatabase::load(&[data.into()]));
        let golden = concat!(env!("CARGO_MANIFEST_DIR"), "/../../golden/file_filters.json");
        let rows: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(golden).unwrap()).unwrap();
        assert!(!rows.is_empty());
        for row in rows {
            let rule = |rule: &serde_json::Value| match (rule[0].as_u64().unwrap(), rule[1].as_str().unwrap().to_owned()) {
                (0, pattern) => FilterRule::Glob(pattern),
                (_, pattern) => FilterRule::Mime(pattern),
            };
            let filter = FileFilter { name: "F".into(), rules: row["rules"].as_array().unwrap().iter().map(rule).collect() };
            let name = row["name"].as_str().unwrap();
            let entry = FileEntry { name: name.into(), is_dir: row["dir"].as_bool().unwrap(), ..FileEntry::default() };
            assert_eq!(filter.accepts_with(&entry, &types), row["accepts"].as_bool().unwrap(), "{row}");
        }
    }

    #[test]
    fn globs() {
        for (pattern, name, accepts) in [
            ("", "", true),
            ("", "a", false),
            ("*", "", true),
            ("a?c", "ABC", true),
            ("a?c", "ac", false),
            ("*.tar.*", "x.tar.tar.gz", true),
            ("*a*b", "xaxbxab", true),
            ("*a*b", "xaxbxa", false),
            ("[!a-c]x", "dx", true),
            ("[!a-c]x", "Bx", false),
            ("[^a]x", "ax", false),
            ("[]x]y", "]y", true),
            ("[a-]", "-", true),
            ("[ab", "a", false),
            ("É*", "été", true),
            ("É*", "ete", false),
            ("a.c", "abc", false),
        ] {
            assert_eq!(glob_accepts(pattern, name), accepts, "{pattern} {name}");
        }
        assert!(!glob_accepts(&"*a".repeat(50), &format!("{}b", "a".repeat(200))), "and quickly");
        let odd = FileEntry { name: OsString::from_vec(b"caf\xe9.PNG".to_vec()), ..FileEntry::default() };
        let filter = FileFilter { name: String::new(), rules: vec![FilterRule::Glob("*.png".into())] };
        assert!(filter.accepts(&odd));
    }

    #[test]
    fn opening() {
        let tree = Tree::new();
        let base = tree.0.path();
        let (notes, alpha) = (entry(&tree.at("notes.md")), entry(&tree.at("alpha")));
        let open = ChooserRequest::default();
        let on = |cursor| Situation { cursor, ..tree.now(base) };
        assert_eq!(accept(&open, on(Some(&notes))), Decision::Accept(vec![notes.path.clone()]));
        assert_eq!(accept(&open, on(Some(&alpha))), Decision::Problem("pick a file".into()));
        assert_eq!(accept(&open, on(None)), Decision::Problem("pick a file".into()));

        let several = ChooserRequest { multiple: true, ..open.clone() };
        let marks = [tree.at("notes.md"), tree.at("alpha"), tree.at("file2.txt"), tree.at("gone")];
        let marked = Situation { marks: &marks, ..on(Some(&notes)) };
        let files = vec![marks[0].clone(), marks[2].clone(), marks[3].clone()];
        assert_eq!(accept(&several, marked), Decision::Accept(files));
        assert_eq!(accept(&open, marked), Decision::Accept(vec![notes.path.clone()]), "marks count only for several");
        assert_eq!(accept(&several, Situation { marks: &marks[1..2], ..marked }), Decision::Problem("pick a file".into()));

        let folder = ChooserRequest { directory: true, ..open };
        assert_eq!(accept(&folder, tree.now(&alpha.path)), Decision::Accept(vec![alpha.path.clone()]));
        let folders = ChooserRequest { multiple: true, ..folder };
        assert_eq!(accept(&folders, marked), Decision::Accept(vec![alpha.path.clone()]));
        assert_eq!(
            accept(&folders, Situation { marks: &marks[..1], ..marked }),
            Decision::Problem("mark folders to choose them".into())
        );
    }

    #[test]
    fn saving() {
        let tree = Tree::new();
        let beta = tree.at("beta");
        let request = ChooserRequest { mode: ChooserMode::Save, current_name: "report.pdf".into(), ..ChooserRequest::default() };
        let save = |name| accept(&request, Situation { name, ..tree.now(&beta) });
        assert_eq!(save("../notes.md"), Decision::ConfirmReplace(tree.at("notes.md")));
        assert_eq!(save(" fresh.txt "), Decision::Accept(vec![tree.at("beta/fresh.txt")]));
        assert_eq!(save("  "), Decision::Problem("type a file name".into()));
        assert_eq!(save("../alpha"), Decision::EnterFolder(tree.at("alpha")));
        assert_eq!(save("~"), Decision::EnterFolder(tree.0.path().into()));
        assert_eq!(save("~/x"), Decision::Accept(vec![tree.at("x")]));
        assert_eq!(save("~/none/x"), Decision::Problem("no such folder: ~/none".into()));
        assert_eq!(save("/no/such/x"), Decision::Problem("no such folder: /no/such".into()));
        std::os::unix::fs::symlink("nowhere", tree.at("beta/dangling")).unwrap();
        assert_eq!(save("dangling"), Decision::ConfirmReplace(tree.at("beta/dangling")));

        let (notes, alpha) = (entry(&tree.at("notes.md")), entry(&tree.at("alpha")));
        let opened = |cursor| Situation { cursor, name: "x", from_cursor: true, ..tree.now(&beta) };
        assert_eq!(accept(&request, opened(Some(&notes))), Decision::UseName("notes.md".into()));
        assert_eq!(accept(&request, opened(Some(&alpha))), Decision::Accept(vec![tree.at("beta/x")]));
    }

    #[test]
    fn saving_under_a_name_that_is_not_utf8() {
        let tree = Tree::new();
        let folder = tree.0.path();
        let odd = folder.join(OsString::from_vec(b"caf\xe9.txt".to_vec()));
        std::fs::write(&odd, "").unwrap();
        let shown = display_name(odd.file_name().unwrap());
        let request = ChooserRequest { mode: ChooserMode::Save, current_file: Some(odd.clone()), ..ChooserRequest::default() };
        assert_eq!(start(&request).name, shown);
        let now = Situation { name: &shown, ..tree.now(folder) };
        assert_eq!(accept(&request, now), Decision::ConfirmReplace(odd.clone()));

        let plain = ChooserRequest { current_file: None, ..request };
        let cursor = entry(&odd);
        assert_eq!(accept(&plain, Situation { cursor: Some(&cursor), ..now }), Decision::ConfirmReplace(odd));
        assert_eq!(accept(&plain, now), Decision::Accept(vec![folder.join(&shown)]), "typed by hand");
    }

    #[test]
    fn folders_that_are_not_there() {
        let tree = Tree::new();
        let folder = tree.0.path();
        let gone = |shown: &str| Decision::Problem(format!("no such folder: {shown}"));
        let save = ChooserRequest { mode: ChooserMode::Save, ..ChooserRequest::default() };
        for name in ["ghost/", "ghost//", "ghost/."] {
            assert_eq!(accept(&save, Situation { name, ..tree.now(folder) }), gone("~/ghost"));
        }
        assert_eq!(accept(&save, Situation { name: "notes.md/", ..tree.now(folder) }), gone("~/notes.md"));
        let enter = Decision::EnterFolder(tree.at("alpha"));
        assert_eq!(accept(&save, Situation { name: "alpha/", ..tree.now(folder) }), enter);

        let here = tree.at("gone");
        let several = ChooserRequest { mode: ChooserMode::SaveFiles, files: vec!["a".into()], ..ChooserRequest::default() };
        assert_eq!(accept(&several, tree.now(&here)), gone("~/gone"));
        let choose = ChooserRequest { directory: true, ..ChooserRequest::default() };
        assert_eq!(accept(&choose, tree.now(&here)), gone("~/gone"));
    }

    #[test]
    fn saving_several_files() {
        let tree = Tree::new();
        let folder = tree.0.path();
        let files = ["new.txt", "notes.md", "new.txt", "new.txt"].map(OsString::from).to_vec();
        let request = ChooserRequest { mode: ChooserMode::SaveFiles, files, ..ChooserRequest::default() };
        let names = ["new.txt", "notes (2).md", "new.txt (2)", "new.txt (3)"];
        assert_eq!(accept(&request, tree.now(folder)), Decision::Accept(names.map(|n| folder.join(n)).to_vec()));
    }

    #[test]
    fn saved_names_stay_in_the_folder() {
        let tree = Tree::new();
        let folder = tree.0.path();
        let save = |name: &str| {
            let files = vec!["fine.txt".into(), name.into()];
            accept(&ChooserRequest { mode: ChooserMode::SaveFiles, files, ..ChooserRequest::default() }, tree.now(folder))
        };
        for name in ["", ".", "..", "a/..", "a/", "\0a", "../..\0a"] {
            assert!(matches!(save(name), Decision::Problem(_)), "{name:?}: {:?}", save(name));
        }
        for (name, saved) in [("../x", "x"), ("/etc/passwd", "passwd"), ("notes.md\0x", "notes (2).md"), ("...", "...")] {
            assert_eq!(save(name), Decision::Accept(vec![folder.join("fine.txt"), folder.join(saved)]), "{name:?}");
        }
    }

    #[test]
    fn names_that_cannot_be_checked_are_not_free() {
        let tree = Tree::new();
        let folder = tree.0.path();
        let long = "x".repeat(300);
        let save = ChooserRequest { mode: ChooserMode::Save, ..ChooserRequest::default() };
        let problem = Decision::Problem(format!("cannot save {long}: File name too long"));
        assert_eq!(accept(&save, Situation { name: &long, ..tree.now(folder) }), problem);
        assert!(matches!(accept(&save, Situation { name: "a\0b", ..tree.now(folder) }), Decision::Problem(_)));
        let several = ChooserRequest { mode: ChooserMode::SaveFiles, files: vec![(&long).into()], ..save };
        assert_eq!(accept(&several, tree.now(folder)), problem);
    }

    #[test]
    fn where_a_dialog_starts() {
        let tree = Tree::new();
        let title = |mode, directory, title: &str| {
            start(&ChooserRequest { mode, directory, title: title.into(), ..ChooserRequest::default() }).window_title
        };
        assert_eq!(title(ChooserMode::Open, false, "Pick"), "Pick");
        assert_eq!(title(ChooserMode::Open, false, ""), "Open File");
        assert_eq!(title(ChooserMode::Open, true, ""), "Select Folder");
        assert_eq!(title(ChooserMode::Save, false, ""), "Save File");
        assert_eq!(title(ChooserMode::SaveFiles, false, ""), "Save File");

        let mut request = ChooserRequest {
            mode: ChooserMode::Save,
            current_name: "report.pdf".into(),
            current_folder: tree.at("beta"),
            ..ChooserRequest::default()
        };
        let begun = start(&request);
        assert_eq!((begun.folder, begun.select), (tree.at("beta"), None));
        assert_eq!(&begun.name[begun.name_selection], "report");
        for (name, selected) in [(".bashrc", ".bashrc"), ("a.tar.gz", "a.tar"), ("été", "été")] {
            request.current_name = name.into();
            assert_eq!(&name[start(&request).name_selection], selected);
        }

        request.current_name.clear();
        request.current_file = Some(tree.at("alpha/one.md"));
        let begun = start(&request);
        assert_eq!((begun.folder, begun.select, begun.name.as_str()), (tree.at("alpha"), Some("one.md".into()), "one.md"));
        request.current_file = Some(tree.at("gone/one.md"));
        let begun = start(&request);
        assert_eq!((begun.folder, begun.select, begun.name.as_str()), (tree.at("beta"), None, "one.md"));
        request.mode = ChooserMode::Open;
        assert_eq!(start(&request).name, "");
    }

    #[test]
    fn hints_and_buttons() {
        let home = Path::new("/home/me");
        let button = |label: &str, directory, folder: &str| {
            let request = ChooserRequest { accept_label: label.into(), directory, ..ChooserRequest::default() };
            labels(&request, Path::new(folder), home).1
        };
        assert_eq!(button("", false, "/"), "Open");
        assert_eq!(button("_Upload", false, "/"), "Upload");
        assert_eq!(button("a__b_", false, "/"), "a_b");
        assert_eq!(button("Save && _quit", false, "/"), "Save & quit");
        assert_eq!(button("", true, "/home/me"), "Select “~”");
        assert_eq!(button("", true, "/"), "Select “/”");
        assert_eq!(button("_Use", true, "/x/some_dir"), "Use “some_dir”");
        assert_eq!(button("", true, "/x/R&D"), "Select “RD”");

        let hint = |request: ChooserRequest| labels(&request, home, home).0;
        let save =
            |count| ChooserRequest { mode: ChooserMode::SaveFiles, files: vec!["a".into(); count], ..ChooserRequest::default() };
        assert_eq!(hint(save(1)), "l open folder · Ctrl-Enter save 1 file here · Esc cancel");
        assert_eq!(hint(save(2)), "l open folder · Ctrl-Enter save 2 files here · Esc cancel");
        let filtered = ChooserRequest { filters: vec![FileFilter::default()], ..ChooserRequest::default() };
        assert_eq!(hint(filtered), "Enter choose · Esc cancel · Alt-f file type");
    }

    #[test]
    fn cleaned_paths() {
        for (path, clean) in [("/a/./b//c/", "/a/b/c"), ("/a/../../b", "/b"), ("/..", "/"), ("../a/..", "..")] {
            assert_eq!(clean_path(Path::new(path)), Path::new(clean), "{path}");
        }
    }
}
