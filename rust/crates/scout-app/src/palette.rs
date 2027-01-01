//! The command palette, the finder and open-with. Qt source: promptCommand, commandItems, updateCommandList, promptFind, updateFinderList and showOpenWith in mainwindow.cpp.

use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use rune::{Tx, WakeKey};
use scout_core::actions::Action;
use scout_core::chooser::clean_path;
use scout_core::commands::{COMMANDS, CommandDef, expand_home, find, quote, split};
use scout_core::desktop::{DesktopApp, DesktopApps};
use scout_core::diagnostics::{self, Operation, Outcome};
use scout_core::entry::{EntryKind, FileEntry};
use scout_core::fuzzy::fuzzy_match;
use scout_core::keymap::{KeyMap, key_label, sorted_for_display};
use scout_core::listing::{list_directory, natural_compare};
use scout_core::{display_name, launcher, logging, mime, os_message};

use crate::finder::{Finder, Results};
use crate::input::PATIENCE;
use crate::prompt::{Answer, Item, Spec, Style};
use crate::status::count;
use crate::window::Scout;

/// What the open prompt has running in the background. Dropped with the prompt.
#[derive(Default)]
pub(crate) struct Work {
    finder: Option<Finder>,
    folders: Option<Folders>,
    apps: Option<Apps>,
}

/// The folders in the one being typed after "cd ".
struct Folders {
    inside: PathBuf,
    asked: f64,
    /// By name; `None` until they are listed.
    names: Option<Vec<FolderName>>,
}

struct FolderName {
    text: String,
    hidden: bool,
}

/// Open-with's choices, once they are read.
enum Apps {
    Reading,
    Read { recommended: Vec<DesktopApp>, everything: Vec<DesktopApp> },
}

const HELD: WakeKey = WakeKey::new(2);

impl Work {
    /// The rows are for something else than the text, so choosing one has to wait.
    pub(crate) fn is_behind(&self, now: f64) -> bool {
        self.has_old_rows() || self.folders.as_ref().is_some_and(|f| f.names.is_none() && now - f.asked < PATIENCE)
    }

    pub(crate) fn is_finding(&self) -> bool {
        self.finder.is_some()
    }

    /// As [`Work::is_behind`], where even Enter depends on the rows.
    pub(crate) fn has_old_rows(&self) -> bool {
        self.finder.as_ref().is_some_and(Finder::is_behind) || matches!(self.apps, Some(Apps::Reading))
    }

    pub(crate) fn is_done(&self) -> bool {
        self.finder.as_ref().is_none_or(Finder::is_done)
            && self.folders.as_ref().is_none_or(|f| f.names.is_some())
            && !matches!(self.apps, Some(Apps::Reading))
    }

    /// Comes back to keys that wait, should the rows never arrive.
    pub(crate) fn hold(tx: &mut Tx) {
        tx.wake_at_key(HELD, tx.clock() + PATIENCE);
    }
}

/// Its argument is a path, completed with folders.
fn takes_folder(command: &CommandDef) -> bool {
    matches!(command.name, "cd" | "mkdir" | "touch" | "create")
}

fn folder_names<'a>(entries: impl IntoIterator<Item = &'a FileEntry>) -> Vec<FolderName> {
    let mut folders: Vec<&FileEntry> = entries.into_iter().filter(|e| e.is_dir).collect();
    folders.sort_by(|a, b| natural_compare(&a.name, &b.name));
    folders.into_iter().map(|e| FolderName { text: display_name(&e.name), hidden: e.is_hidden() }).collect()
}

/// Best first, and equals as they were.
fn ranked(mut rows: Vec<(i32, Item)>) -> Vec<Item> {
    rows.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    rows.into_iter().map(|(_, item)| item).collect()
}

/// A row per command with all of its keys, then one per command line that has a binding or is an action.
pub fn command_items(keys: &KeyMap, actions: &[Action], in_chooser: bool, query: &str) -> Vec<Item> {
    struct Line {
        command: String,
        description: String,
    }
    let bindings = sorted_for_display(keys);
    let mut lines: Vec<Line> = Vec::new();
    for b in &bindings {
        let words = split(&b.command);
        let bare = matches!(words.as_slice(), [name] if find(name).is_some());
        let hidden = in_chooser && words.first().is_some_and(|w| w == "run-action");
        if !bare && !hidden && !lines.iter().any(|l| l.command == b.command) {
            let description = if b.description.is_empty() { &b.command } else { &b.description };
            lines.push(Line { command: b.command.clone(), description: description.clone() });
        }
    }
    for action in actions.iter().filter(|_| !in_chooser) {
        let command = format!("run-action {}", action.name);
        match lines.iter_mut().find(|l| l.command == command) {
            Some(line) => line.description.clone_from(&action.label),
            None => lines.push(Line { command, description: action.label.clone() }),
        }
    }

    let keys_of = |command: &str| {
        // A leading dot marks keys that come from scout.conf rather than the defaults.
        let label = |config: bool, keys: &[String]| format!("{}{}", if config { "•" } else { "" }, key_label(keys));
        let own = bindings.iter().filter(|b| b.command == command);
        own.map(|b| label(b.from_config, &b.keys)).collect::<Vec<_>>().join("  ")
    };
    let row = |text: &str, command: &str, kind: &str| Item {
        text: text.into(),
        description: command.into(),
        keys: keys_of(command),
        data: format!("{kind}:{command}").into(),
        ..Item::default()
    };
    let listed = |c: &&CommandDef| !matches!(c.name, "command" | "help") && !(in_chooser && c.name == "run-action");
    let commands = COMMANDS.iter().filter(listed).map(|c| row(c.description, c.name, "cmd"));
    let rows = commands.chain(lines.iter().map(|l| row(&l.description, &l.command, "line")));

    let score = |mut item: Item| {
        if query.is_empty() {
            return Some((0, item));
        }
        let text = fuzzy_match(query, &item.text);
        let name = fuzzy_match(query, &item.description);
        let keys = fuzzy_match(query, &item.keys).filter(|_| !item.keys.is_empty());
        let best = [&text, &name, &keys].into_iter().flatten().map(|m| m.score).max()?;
        if let Some(m) = text.filter(|m| m.score == best) {
            item.highlights = m.positions;
        } else if let Some(m) = name.filter(|m| m.score == best) {
            item.description_highlights = m.positions;
        }
        Some((best, item))
    };
    let mut rows: Vec<_> = rows.filter_map(score).collect();
    rows.sort_by_cached_key(|(_, item)| item.text.to_lowercase());
    ranked(rows)
}

/// In the order the palette offers them.
const OPTIONS: [&str; 11] =
    ["hidden", "theme", "font", "font-size", "sort", "reverse", "dirs-first", "preview", "line-numbers", "editor", "diagnostics"];

impl Scout {
    /// `initial` is the text to start with, such as "cd ".
    pub(crate) fn open_palette(&mut self, initial: &str, tx: &mut Tx) {
        let spec = Spec {
            style: Style::Palette,
            label: "›".into(),
            placeholder: "Search commands and keys, or type a command line".into(),
            text: initial.into(),
            on_change: Some(Rc::new(|s, text, tx| s.list_commands(text, tx))),
            on_complete: Some(Rc::new(|_, _, item| {
                let data = item?.data.to_str()?;
                match data.split_once(':')? {
                    ("cmd", name) => Some(format!("{name} ")),
                    ("line" | "complete", line) => Some(line.into()),
                    _ => None,
                }
            })),
            on_accept: Some(Rc::new(|s, answer, tx| s.run_answer(answer, tx))),
            ..Spec::default()
        };
        self.open_prompt(spec, tx);
    }

    fn run_answer(&mut self, answer: &Answer, tx: &mut Tx) {
        let line = answer.text.trim();
        let words = split(line);
        // A typed command line with arguments runs as typed, unless a row was picked with the arrows.
        let takes_arguments = words.len() > 1 && find(&words[0]).is_some_and(|c| !c.usage.is_empty());
        if takes_arguments && !(answer.picked && answer.item.is_some()) {
            self.run_line(line, None, tx);
            return;
        }
        let data = answer.item.as_ref().and_then(|i| i.data.to_str()).unwrap_or_default();
        match data.split_once(':') {
            Some(("cmd", name)) if find(name).is_some_and(|c| c.requires_args) => {
                self.open_palette(&format!("{name} "), tx);
            }
            Some(("cmd" | "line", command)) => {
                self.run_line(command, None, tx);
            }
            Some(("complete", command)) => {
                self.run_line(command.trim(), None, tx);
            }
            _ if data == "line" => {
                self.run_line(line, None, tx);
            }
            // A search with no matching row runs nothing: "trash notes" must not trash the selection.
            _ if !line.is_empty() => self.info(format!("no command matches “{line}”"), tx),
            _ => {}
        }
    }

    fn list_commands(&mut self, text: &str, tx: &mut Tx) {
        let words = split(text);
        let query = text.trim();
        // Text is a command line once it starts with a command that takes arguments
        // and goes past its name; anything else searches, spaces and all.
        let typed = words.first().and_then(|name| find(name)).filter(|c| !c.usage.is_empty());
        let typed = typed.filter(|_| words.len() > 1 || text.ends_with(' '));
        if typed.is_none_or(|command| !takes_folder(command)) {
            self.work.folders = None;
        }
        let commands = command_items(&self.keys, &self.actions, self.in_chooser, query);
        let (items, header, meta, empty) = match typed {
            None => {
                let every = || command_items(&self.keys, &self.actions, self.in_chooser, "").len();
                let meta = match query {
                    "" => count(commands.len(), "command"),
                    _ => format!("{} of {}", commands.len(), every()),
                };
                (commands, "Commands".to_owned(), meta, format!("No commands match “{query}”"))
            }
            Some(command) => {
                let mut items = self.arguments(command, &words, text.ends_with(' '), tx);
                if items.is_empty() {
                    items.push(Item {
                        text: format!("{} {}", command.name, command.usage),
                        description: command.description.into(),
                        data: "line".into(),
                        ..Item::default()
                    });
                }
                // "sort by size" may be a search for a description rather than arguments.
                items.extend(commands.into_iter().take(5));
                (items, command.description.to_owned(), format!("{} {}", command.name, command.usage), String::new())
            }
        };
        let configured = self.keys.bindings().any(|b| b.from_config);
        let Some(picker) = self.picker() else { return };
        picker.set_items(items);
        (picker.header, picker.meta) = (header, meta);
        let hint = "Try a word from the description, a command name, or a key";
        picker.empty_hint = if empty.is_empty() { String::new() } else { hint.into() };
        picker.empty = empty;
        picker.footer = "↑↓ move · Tab complete · Enter run · Esc close".into();
        if configured {
            picker.footer.push_str(" · • from scout.conf");
        }
    }

    /// What could come next on a command line.
    fn arguments(&mut self, command: &CommandDef, words: &[String], new_word: bool, tx: &mut Tx) -> Vec<Item> {
        let (typed, fixed) = match words {
            [_, fixed @ .., last] if !new_word => (last.as_str(), fixed),
            [_, fixed @ ..] => ("", fixed),
            [] => return Vec::new(),
        };
        let completion = |value: String, icon: Option<EntryKind>, highlights: Vec<usize>| {
            let mut line = vec![command.name.to_owned()];
            line.extend(fixed.iter().chain([&value]).map(|word| quote(word)));
            Item { data: format!("complete:{}", line.join(" ")).into(), text: value, icon, highlights, ..Item::default() }
        };
        let options: Vec<&str> = match (command.name, fixed) {
            ("sort", _) => vec!["name", "size", "modified", "extension"],
            ("set", []) => OPTIONS.to_vec(),
            ("set", [option, ..]) if option == "theme" => vec!["auto", "dark", "light"],
            ("run-action", []) if !self.in_chooser => self.actions.iter().map(|a| a.name.as_str()).collect(),
            _ => Vec::new(),
        };
        if !options.is_empty() {
            let matching = options.into_iter().filter_map(|o| Some((o, fuzzy_match(typed, o)?.positions)));
            return matching.map(|(o, positions)| completion(o.into(), None, positions)).collect();
        }
        if !takes_folder(command) {
            return Vec::new();
        }
        let expanded = expand_home(typed, &self.places.home).to_string_lossy().into_owned();
        let (inside, leaf) = expanded.rfind('/').map_or(("", expanded.as_str()), |at| expanded.split_at(at + 1));
        let shown = if inside.is_empty() { "" } else { typed.rfind('/').map_or("", |at| &typed[..=at]) };
        let show_hidden = self.options.show_hidden || leaf.starts_with('.');
        let before = shown.chars().count();
        let inside = clean_path(&self.current.path.join(inside));
        let folders = self.folders_in(&inside, tx).iter().filter(|f| show_hidden || !f.hidden);
        let matching = folders.filter_map(|f| Some((&f.text, fuzzy_match(leaf, &f.text)?.positions)));
        let item = |(name, positions): (&String, Vec<usize>)| {
            let highlights = positions.into_iter().map(|p| p + before).collect();
            completion(format!("{shown}{name}/"), Some(EntryKind::Directory), highlights)
        };
        matching.take(200).map(item).collect()
    }

    /// The folders in `inside`: none until they are listed, which updates the palette.
    fn folders_in(&mut self, inside: &Path, tx: &mut Tx) -> &[FolderName] {
        if self.work.folders.as_ref().is_none_or(|f| f.inside != inside) {
            let here = inside == self.current.path && self.current.loaded;
            let mut names = here.then(|| folder_names(self.current.all()));
            if names.is_none() {
                let (id, folder) = (self.prompt_id, inside.to_owned());
                let started = self.in_background("list-folders", move || {
                    // A folder that can't be read has nothing to offer.
                    let names = folder_names(&list_directory(&folder).unwrap_or_default());
                    move |s: &mut Self, tx: &mut Tx| s.folders_listed(id, &folder, names, tx)
                });
                if !started {
                    names = Some(Vec::new());
                }
            }
            self.work.folders = Some(Folders { inside: inside.to_owned(), asked: tx.clock(), names });
        }
        self.work.folders.as_ref().and_then(|f| f.names.as_deref()).unwrap_or_default()
    }

    /// False if nobody waits for it: going back and forth asks for the same folder twice.
    fn folders_listed(&mut self, id: u64, folder: &Path, names: Vec<FolderName>, tx: &mut Tx) -> bool {
        let waiting = |f: &&mut Folders| self.prompt_id == id && f.inside == folder && f.names.is_none();
        let Some(folders) = self.work.folders.as_mut().filter(waiting) else { return false };
        folders.names = Some(names);
        self.rows_arrived(tx);
        true
    }

    /// Runs `work` on another thread, and what it returns back here, which says whether anything changed.
    /// False if there is no thread to be had.
    fn in_background<F>(&self, name: &'static str, work: impl FnOnce() -> F + Send + 'static) -> bool
    where
        F: FnOnce(&mut Self, &mut Tx) -> bool + Send + 'static,
    {
        let handle = self.handle.clone();
        let started = rune::task::spawn(name, move || handle.update_if(work()));
        started.inspect_err(|e| logging::error(&format!("can't start {name}: {e}"))).is_ok()
    }

    /// Lists again, now that there is more to show, and runs the keys that waited for it.
    fn rows_arrived(&mut self, tx: &mut Tx) {
        self.prompt_changed(tx);
        self.replay_keys(tx);
    }

    /// The finder is open.
    pub fn is_finding(&self) -> bool {
        self.work.is_finding()
    }

    /// `Ctrl-f`
    pub(crate) fn open_finder(&mut self, tx: &mut Tx) {
        let root = self.current.path.clone();
        let below = root.clone();
        let spec = Spec {
            style: Style::Palette,
            label: "›".into(),
            placeholder: format!("Find files and folders below {}", self.tilde(&root)),
            on_change: Some(Rc::new(|s, text, _| {
                if let Some(finder) = &mut s.work.finder {
                    finder.look_for(text);
                }
            })),
            on_accept: Some(Rc::new(move |s, answer, tx| {
                let Some(item) = &answer.item else { return };
                let target = below.join(&item.data);
                if item.data.as_bytes().ends_with(b"/") {
                    s.cd(&target, None, true, tx);
                } else if let Some(folder) = target.parent() {
                    s.cd(folder, target.file_name(), true, tx);
                }
            })),
            ..Spec::default()
        };
        self.open_prompt(spec, tx);
        let (id, handle, shown) = (self.prompt_id, self.handle.clone(), root.clone());
        let report = move |results: Results| {
            let root = shown.clone();
            handle.update_if(move |s, tx| s.prompt_id == id && s.show_found(&root, results, tx));
        };
        match Finder::start(root.clone(), self.options.show_hidden, report) {
            Ok(finder) => self.work.finder = Some(finder),
            Err(e) => self.error(format!("can't search: {}", scout_core::os_message(&e)), tx),
        }
        self.fill_finder(&root, Results::before_the_walk());
    }

    /// False if it changes nothing on screen.
    fn show_found(&mut self, root: &Path, results: Results, tx: &mut Tx) -> bool {
        let Some(same_query) = self.work.finder.as_mut().and_then(|finder| finder.show(&results)) else { return false };
        let row = self.picker().map_or(0, |p| p.selected_row());
        tx.instant();
        self.fill_finder(root, results);
        if let Some(picker) = self.picker().filter(|_| same_query && row > 0) {
            picker.select(row);
        }
        self.replay_keys(tx);
        true
    }

    fn fill_finder(&mut self, root: &Path, results: Results) {
        let place = self.tilde(root);
        let Results { query, rows, matches, total, walking, truncated } = results;
        let Some(picker) = self.picker() else { return };
        let items = rows.into_iter().map(|row| {
            let name = Path::new(&row.path).file_name().unwrap_or_default().to_owned();
            let icon = EntryKind::of(&FileEntry { name, is_dir: row.is_dir, ..FileEntry::default() });
            Item { text: row.text, highlights: row.positions, icon: Some(icon), data: row.path, ..Item::default() }
        });
        picker.set_items(items.collect());
        picker.header = format!("{matches} of {total} files and folders in {place}");
        picker.meta = if walking {
            "scanning…".into()
        } else if truncated {
            "stopped at limit".into()
        } else {
            String::new()
        };
        picker.empty_hint.clear();
        picker.empty = if walking {
            format!("Scanning {place}…")
        } else if query.is_empty() {
            format!("Nothing below {place}")
        } else {
            picker.empty_hint = "Letters match in order, anywhere in the path".into();
            format!("Nothing matches “{query}”")
        };
        picker.footer = "↑↓ move · Enter go · Esc close".into();
    }

    /// `o`: choose an application for the targets.
    pub(crate) fn open_with(&mut self, tx: &mut Tx) {
        self.settle(tx);
        let paths = self.targets();
        let label = match paths.as_slice() {
            [] => return,
            [path] => display_name(path.file_name().unwrap_or(path.as_os_str())),
            _ => count(paths.len(), "item"),
        };
        let targets = paths.clone();
        let spec = Spec {
            style: Style::Palette,
            label: "›".into(),
            placeholder: "Search applications".into(),
            on_change: Some(Rc::new(move |s, text, _| s.list_apps(&label, text))),
            on_accept: Some(Rc::new(move |s, answer, _| {
                let id = answer.item.as_ref().and_then(|i| i.data.to_str());
                if let Some(app) = id.and_then(|id| s.apps.get()?.find(id)) {
                    s.launch(app.clone(), targets.clone());
                }
            })),
            ..Spec::default()
        };
        self.open_prompt(spec, tx);
        self.work.apps = Some(Apps::Reading);
        let (id, apps) = (self.prompt_id, Arc::clone(&self.apps));
        let started = self.in_background("read-apps", move || {
            let read = read_apps(&apps, &paths);
            move |s: &mut Self, tx: &mut Tx| {
                if s.prompt_id != id || s.prompt.is_none() {
                    return false;
                }
                s.work.apps = Some(read);
                s.rows_arrived(tx);
                true
            }
        });
        if !started {
            self.apps_unreadable(tx);
        }
    }

    /// No rows will come for the keys to wait for.
    fn apps_unreadable(&mut self, tx: &mut Tx) {
        self.close_prompt(tx);
        self.error("can't read the applications", tx);
    }

    fn list_apps(&mut self, label: &str, query: &str) {
        let (items, meta) = match &self.work.apps {
            Some(Apps::Read { recommended, everything }) => {
                let others = everything.iter().filter(|app| !recommended.iter().any(|r| r.id == app.id));
                let apps = recommended.iter().map(|app| (app, true)).chain(others.map(|app| (app, false)));
                let row = |(order, (app, fits)): (usize, (&DesktopApp, bool))| {
                    let m = fuzzy_match(query, &app.name)?;
                    let description = match order {
                        _ if !fits => "",
                        0 => "default",
                        _ => "recommended",
                    };
                    let item = Item {
                        text: app.name.clone(),
                        description: description.into(),
                        hint: app.id.clone(),
                        highlights: m.positions,
                        data: app.id.clone().into(),
                        ..Item::default()
                    };
                    let score = if query.is_empty() { 0 } else { m.score + if fits { 40 } else { 0 } };
                    Some((score, item))
                };
                let items = ranked(apps.enumerate().filter_map(row).collect());
                let meta =
                    if query.is_empty() { count(items.len(), "app") } else { format!("{} of {}", items.len(), everything.len()) };
                (items, meta)
            }
            _ => (Vec::new(), String::new()),
        };
        let read = matches!(self.work.apps, Some(Apps::Read { .. }));
        let Some(picker) = self.picker() else { return };
        picker.set_items(items);
        picker.header = format!("Open {label} with");
        picker.meta = meta;
        if read {
            picker.empty = format!("No applications match “{query}”");
            picker.empty_hint = "Search by the application's name".into();
        }
        picker.footer = "↑↓ move · Enter open · Esc close".into();
    }

    /// Opens each file with the app its type is set to, and what no app takes with the desktop's opener.
    pub(crate) fn open_with_defaults(&mut self, paths: Vec<PathBuf>) {
        let (folder, apps) = (self.current.path.clone(), Arc::clone(&self.apps));
        self.programs.opening += 1;
        self.in_background("open", move || {
            let apps = apps.get_or_init(DesktopApps::load);
            let mut by_app: Vec<(&DesktopApp, Vec<PathBuf>)> = Vec::new();
            let mut unhandled = Vec::new();
            for path in paths.into_iter().filter(|p| !p.is_dir()) {
                match apps.apps_for(&[mime::for_path(&path).name]).first() {
                    None => unhandled.push(path),
                    Some(app) => match by_app.iter_mut().find(|(known, _)| known.id == app.id) {
                        Some((_, paths)) => paths.push(path),
                        None => by_app.push((app, vec![path])),
                    },
                }
            }
            let mut names = Vec::new();
            for (app, paths) in by_app {
                match app.launch(&paths, &folder, None) {
                    Ok(()) => {
                        diagnostics::operation(Operation::Open, Outcome::Done);
                        names.push(app.name.clone());
                    }
                    Err(problem) => {
                        logging::warning(&problem);
                        unhandled.extend(paths);
                    }
                }
            }
            for path in unhandled {
                let opened = launcher::open_url(&path, None);
                diagnostics::operation(Operation::Open, if opened.is_ok() { Outcome::Done } else { Outcome::Failed });
                if let Err(e) = opened {
                    logging::error(&format!("can't open {}: {}", path.display(), os_message(&e)));
                }
            }
            move |s: &mut Self, tx: &mut Tx| {
                s.programs.opening -= 1;
                if !names.is_empty() {
                    s.info(format!("opened with {}", names.join(", ")), tx);
                }
                !names.is_empty()
            }
        });
    }

    /// Opens files with an app, and says so.
    pub(crate) fn launch(&mut self, app: DesktopApp, paths: Vec<PathBuf>) {
        let folder = self.current.path.clone();
        self.in_background("open-with", move || {
            // Rune has activation tokens for global shortcuts only, not for a key pressed in a window.
            let launched = app.launch(&paths, &folder, None);
            diagnostics::operation(Operation::Open, if launched.is_ok() { Outcome::Done } else { Outcome::Failed });
            move |s: &mut Self, tx: &mut Tx| {
                match launched {
                    Ok(()) => s.info(format!("opened with {}", app.name), tx),
                    Err(problem) => s.error(problem, tx),
                }
                true
            }
        });
    }
}

fn read_apps(apps: &OnceLock<DesktopApps>, paths: &[PathBuf]) -> Apps {
    let apps = apps.get_or_init(DesktopApps::load);
    let mut types: Vec<String> = Vec::new();
    for path in paths {
        let name = if path.is_dir() { "inode/directory".into() } else { mime::for_path(path).name };
        if !types.contains(&name) {
            types.push(name);
        }
    }
    let owned = |apps: Vec<&DesktopApp>| apps.into_iter().cloned().collect();
    Apps::Read { recommended: owned(apps.apps_for(&types)), everything: owned(apps.all()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window::{Places, app};

    fn window(root: &Path) -> rune::Runtime<Scout> {
        let places = Places {
            home: root.into(),
            here: root.into(),
            downloads: root.join("Downloads"),
            config: None,
            state: root.join("state.json"),
            trash: root.join("Trash"),
            stylix: root.join("palette.json"),
            temp: root.into(),
            terminal: None,
        };
        let mut rt = app(places, Some(root)).headless_runtime((900.0, 600.0), rune::Env { system_dark: true, scale: 1.0 });
        rt.frame(0.0);
        rt
    }

    #[test]
    fn a_folder_listed_twice_leaves_the_selection_alone() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("in")).unwrap();
        let mut rt = window(root.path());
        rt.update(|s, tx| {
            s.open_palette("cd in/", tx);
            let (id, folder) = (s.prompt_id, s.current.path.join("in"));
            let names = || ["one", "two", "six"].map(|n| FolderName { text: n.into(), hidden: false }).into();
            assert!(s.folders_listed(id, &folder, names(), tx));
            s.picker().unwrap().select(2);
            assert!(!s.folders_listed(id, &folder, names(), tx));
            assert_eq!(s.picker().unwrap().selected_row(), 2);
            // Nor does one for a prompt that is gone.
            assert!(!s.folders_listed(id - 1, &folder, names(), tx));
        });
    }

    #[test]
    fn open_with_gives_up_without_a_thread() {
        let root = tempfile::tempdir().unwrap();
        let mut rt = window(root.path());
        rt.update(|s, tx| {
            s.open_prompt(Spec { style: Style::Palette, ..Spec::default() }, tx);
            s.work.apps = Some(Apps::Reading);
            s.apps_unreadable(tx);
            assert!(s.prompt.is_none() && !s.work.has_old_rows());
            assert_eq!(s.message.as_ref().unwrap().text, "can't read the applications");
        });
    }

    #[test]
    fn every_option_is_offered() {
        let (mut offered, mut known) = (OPTIONS.to_vec(), scout_core::config::option_names().to_vec());
        offered.sort_unstable();
        known.sort_unstable();
        assert_eq!(offered, known);
    }

    #[test]
    fn actions_get_a_row_with_their_label_except_in_dialogs() {
        let mut keys = KeyMap::default();
        keys.bind("bs", "run-action nas", "", true);
        let action = |name: &str, label: &str| Action { name: name.into(), label: label.into(), ..Action::default() };
        let actions = [action("nas", "Send to NAS"), action("zip", "Zip it")];
        let rows = |in_chooser| {
            let mut items = command_items(&keys, &actions, in_chooser, "");
            items.retain(|i| i.description.starts_with("run-action"));
            items.into_iter().map(|i| (i.text, i.description, i.keys)).collect::<Vec<_>>()
        };
        let row = |text: &str, command: &str, keys: &str| (text.to_owned(), command.to_owned(), keys.to_owned());
        let own = find("run-action").unwrap().description;
        let mut expected =
            vec![row(own, "run-action", ""), row("Send to NAS", "run-action nas", "•bs"), row("Zip it", "run-action zip", "")];
        expected.sort_by_key(|r| r.0.to_lowercase());
        assert_eq!(rows(false), expected);
        assert!(rows(true).is_empty());
    }
}
