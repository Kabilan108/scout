//! `action` and `menu` lines. Owner: C3. Qt source: actions.cpp, and fillContextMenu in mainwindow.cpp for `menu_rows`.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::commands::expand_home;

/// A program from scout.conf that runs on the selected files:
/// `action <name> <label> [options] <program> [arguments]`
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Action {
    pub name: String,
    pub label: String,
    pub icon: Option<PathBuf>,
    pub files_only: bool,
    pub confirm: bool,
    pub copy_output: bool,
    /// The selected paths are added when it runs.
    pub command: Vec<OsString>,
}

/// In a menu, every action the line doesn't name.
const ACTIONS: &str = "actions";
const DIVIDER: &str = "|";

/// Reads the words after `action`. With a problem, `name` is still set if it was usable.
/// `~` stands for `home`.
pub fn parse(words: &[String], home: &Path) -> (Action, Option<String>) {
    let mut action = Action::default();
    let problem = read_words(&mut action, words, home).err();
    (action, problem)
}

fn read_words(action: &mut Action, words: &[String], home: &Path) -> Result<(), String> {
    let mut words = words.iter().map(String::as_str).peekable();
    let name = words.next().unwrap_or_default();
    let valid = name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    if !valid {
        return Err("action needs a name made of letters, digits, - and _".to_owned());
    }
    if name == ACTIONS || builtin_items().contains(&name) {
        return Err(format!("action {name}: that name belongs to a built-in menu item"));
    }
    action.name = name.to_owned();
    action.label = words.next().unwrap_or_default().trim().to_owned();
    if action.label.is_empty() || action.label.starts_with("--") {
        return Err(format!("action {name} needs a label after its name"));
    }
    while let Some(option) = words.next_if(|word| word.starts_with("--")) {
        match option {
            "--files-only" => action.files_only = true,
            "--confirm" => action.confirm = true,
            "--copy-output" => action.copy_output = true,
            "--icon" => {
                let icon = words.next().map(|path| expand_home(path, home));
                let usable = icon.as_ref().is_some_and(|path| path.is_absolute());
                action.icon = icon;
                if !usable {
                    return Err(format!("action {name}: --icon needs an image path starting with / or ~/"));
                }
            }
            _ => return Err(format!("action {name}: unknown option {option}")),
        }
    }
    action.command = words.map(|word| expand_home(word, home).into_os_string()).collect();
    if action.command.first().is_none_or(|program| program.is_empty()) {
        return Err(format!("action {name} needs a program to run"));
    }
    Ok(())
}

/// What `menu` accepts besides action names, `actions` and `|`.
pub fn builtin_items() -> &'static [&'static str] {
    &[
        "open",
        "open-with",
        "copy",
        "cut",
        "paste",
        "rename",
        "trash",
        "copy-path",
        "create-folder",
        "create",
        "terminal",
        "toggle-hidden",
        "properties",
    ]
}

pub fn default_menu() -> Vec<String> {
    "open open-with | actions | copy cut paste | rename trash copy-path | create-folder create terminal toggle-hidden | properties"
        .split(' ')
        .map(str::to_owned)
        .collect()
}

pub fn check_menu(items: &[String], action_names: &BTreeSet<String>) -> Option<String> {
    let mut seen = BTreeSet::new();
    for item in items.iter().filter(|item| *item != DIVIDER) {
        if item != ACTIONS && !builtin_items().contains(&item.as_str()) && !action_names.contains(item) {
            return Some(format!("menu: no item or action named {item}"));
        }
        if !seen.insert(item) {
            return Some(format!("menu lists {item} twice"));
        }
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuRow {
    Divider,
    /// One of [`builtin_items`].
    Builtin(String),
    /// An action's name, and whether it can run on the selection.
    Action {
        name: String,
        enabled: bool,
    },
}

/// The entry a menu was opened on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Clicked {
    pub is_folder: bool,
    /// Whether any of the files a command would act on, which may be the marked ones, is a folder.
    pub folder_selected: bool,
}

/// The menu to show: `actions` expanded, no stray dividers, no actions in a file chooser.
/// `clicked` is `None` below the last entry, where only what needs no file is offered.
pub fn menu_rows(menu: &[String], actions: &[Action], clicked: Option<Clicked>, in_chooser: bool) -> Vec<MenuRow> {
    let action_row = |action: &Action| {
        clicked
            .filter(|_| !in_chooser)
            .map(|on| MenuRow::Action { name: action.name.clone(), enabled: !(action.files_only && on.folder_selected) })
    };
    let mut rows = Vec::new();
    let mut divide = false;
    for item in menu {
        let found: Vec<MenuRow> = match item.as_str() {
            DIVIDER => {
                divide = true;
                continue;
            }
            ACTIONS => actions.iter().filter(|a| !menu.contains(&a.name)).filter_map(action_row).collect(),
            name if builtin_items().contains(&name) => {
                let shown = match name {
                    "paste" | "create-folder" | "create" | "terminal" | "toggle-hidden" => true,
                    "open-with" => clicked.is_some_and(|on| !on.is_folder),
                    _ => clicked.is_some(),
                };
                shown.then(|| MenuRow::Builtin(name.to_owned())).into_iter().collect()
            }
            name => actions.iter().find(|a| a.name == name).and_then(action_row).into_iter().collect(),
        };
        if !found.is_empty() {
            if divide && !rows.is_empty() {
                rows.push(MenuRow::Divider);
            }
            divide = false;
            rows.extend(found);
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::split;

    fn action(line: &str) -> Action {
        let (action, problem) = parse(&split(line), Path::new("/home/you"));
        assert_eq!(problem, None);
        action
    }

    #[test]
    fn options_end_where_the_program_starts() {
        let a = action("x 'My X' --icon ~/x.svg --files-only --copy-output ~/bin/x --confirm ~/y");
        assert_eq!(a.icon.as_deref(), Some(Path::new("/home/you/x.svg")));
        assert!(a.files_only && a.copy_output && !a.confirm);
        assert_eq!(a.command, ["/home/you/bin/x", "--confirm", "/home/you/y"]);
    }

    fn labels(menu: &str, clicked: Option<Clicked>, in_chooser: bool) -> String {
        let actions = [action("share Share --files-only share-it"), action("nas NAS send-it")];
        let rows = menu_rows(&split(menu), &actions, clicked, in_chooser).into_iter().map(|row| match row {
            MenuRow::Divider => "|".to_owned(),
            MenuRow::Builtin(name) | MenuRow::Action { name, enabled: true } => name,
            MenuRow::Action { name, enabled: false } => format!("({name})"),
        });
        rows.collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn menu_rows_follow_the_click() {
        let file = Some(Clicked::default());
        let folder = Some(Clicked { is_folder: true, folder_selected: true });
        let menu = default_menu().join(" ");
        assert_eq!(
            labels(&menu, file, false),
            "open open-with | share nas | copy cut paste | rename trash copy-path | create-folder create terminal toggle-hidden | properties"
        );
        assert!(labels(&menu, folder, false).starts_with("open | (share) nas | copy"));
        assert_eq!(labels(&menu, None, false), "paste | create-folder create terminal toggle-hidden");
        assert!(labels(&menu, file, true).starts_with("open open-with | copy"));
        let marked_folder = Some(Clicked { is_folder: false, folder_selected: true });
        assert_eq!(labels("open-with actions", marked_folder, false), "open-with (share) nas");

        let custom = "| nas | open-with | | copy actions |";
        assert_eq!(labels(custom, folder, false), "nas | copy (share)");
        assert_eq!(labels(custom, folder, true), "copy");
        assert_eq!(labels("gone | open", file, false), "open");
    }
}
