//! The command table and default key bindings, as plain data.
//! `tests/golden.rs` holds both to what the Qt build has.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

macro_rules! commands {
    ($($id:ident $name:literal $description:literal $usage:literal $requires_args:literal)*) => {
        /// Every command. The app matches on this, so a command without a handler doesn't compile.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum CommandId { $($id),* }

        /// Sorted by name.
        pub const COMMANDS: &[CommandDef] = &[
            $(CommandDef { id: CommandId::$id, name: $name, description: $description, usage: $usage, requires_args: $requires_args }),*
        ];
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommandDef {
    pub id: CommandId,
    pub name: &'static str,
    pub description: &'static str,
    /// Argument hint such as "<path>"; empty when the command takes none.
    pub usage: &'static str,
    pub requires_args: bool,
}

commands! {
    Action "action" "Add a program to the right-click menu" "<name> <label> [options] <program>" true
    Back "back" "Go back in history" "" false
    Bottom "bottom" "Go to the last entry (or line N)" "" false
    BulkRename "bulk-rename" "Rename marked items (or the whole folder) in $EDITOR" "" false
    Cd "cd" "Change directory" "<path>" false
    Choose "choose" "File chooser: accept the marked items, this folder, or the file name" "" false
    ChooseFilter "choose-filter" "File chooser: next file type filter" "" false
    CloseTab "close-tab" "Close this tab (the window, if it is the last)" "" false
    Command "command" "Open the command palette" "" false
    Copy "copy" "Copy to the clipboard" "" false
    CopyDebugReport "copy-debug-report" "Copy debug report" "" false
    CopyDir "copy-dir" "Copy this folder's path as text" "" false
    CopyName "copy-name" "Copy the file name as text" "" false
    CopyPath "copy-path" "Copy the full path as text" "" false
    Create "create" "Create a file, or a folder if it ends with /" "[name]" false
    CreateFolder "create-folder" "Create a folder" "" false
    Cut "cut" "Cut to the clipboard" "" false
    Delete "delete" "Delete permanently (asks first)" "" false
    Down "down" "Move the cursor down" "" false
    EmptyTrash "empty-trash" "Permanently delete everything in the trash (asks first)" "" false
    Enter "enter" "Enter the folder or open the file" "" false
    Filter "filter" "Filter this folder as you type" "[text]" false
    Find "find" "Fuzzy find files below this folder" "" false
    Forward "forward" "Go forward in history" "" false
    HalfPageDown "half-page-down" "Move half a page down" "" false
    HalfPageUp "half-page-up" "Move half a page up" "" false
    Help "help" "Open the command palette" "" false
    InvertMarks "invert-marks" "Invert marks in this folder" "" false
    Keymap "keymap" "Show key map" "" false
    Leave "leave" "Go to the parent folder" "" false
    Map "map" "Bind keys to a command line" "<keys> <command>" true
    MarkAll "mark-all" "Mark everything in this folder" "" false
    Menu "menu" "Choose and order the right-click menu's items" "<items>" true
    Mkdir "mkdir" "Create a folder" "<name>" true
    NewTab "new-tab" "Open a tab here (or at a path)" "[path]" false
    NewWindow "new-window" "Open another window here" "" false
    NextTab "next-tab" "Go to the next tab" "" false
    Open "open" "Open with the default application" "" false
    OpenWith "open-with" "Choose an application to open with" "" false
    PageDown "page-down" "Move a page down" "" false
    PageUp "page-up" "Move a page up" "" false
    Paste "paste" "Paste here" "" false
    PasteLink "paste-link" "Paste as symbolic links" "" false
    PrevTab "prev-tab" "Go to the previous tab" "" false
    PreviewDown "preview-down" "Scroll the preview down, or turn to the next PDF page" "" false
    PreviewUp "preview-up" "Scroll the preview up, or turn to the previous PDF page" "" false
    Properties "properties" "Show or hide details and total size under the preview" "" false
    Quit "quit" "Close the window" "" false
    Reload "reload" "Reload the listing" "" false
    Rename "rename" "Rename the entry under the cursor (several marked: bulk rename)" "[name]" false
    ReopenTab "reopen-tab" "Reopen the last closed tab" "" false
    Restore "restore" "Restore trashed items to where they came from" "" false
    RunAction "run-action" "Run an action from scout.conf on the selected files" "<name>" true
    Search "search" "Jump to a matching name" "" false
    SearchBack "search-back" "Jump to a matching name, backwards" "" false
    SearchNext "search-next" "Next search match" "" false
    SearchPrev "search-prev" "Previous search match" "" false
    Set "set" "Change an option" "<option> <value>" true
    Sort "sort" "Sort by name, size, modified or extension" "<key>" true
    Tab "tab" "Go to tab N" "<n>" true
    Tasks "tasks" "Show copy, move and delete progress" "" false
    Terminal "terminal" "Open a terminal in this folder" "" false
    ToggleHidden "toggle-hidden" "Show or hide dotfiles" "" false
    ToggleMark "toggle-mark" "Mark or unmark, then move down" "" false
    TogglePreview "toggle-preview" "Show or hide the preview column" "" false
    Top "top" "Go to the first entry (or line N)" "" false
    Touch "touch" "Create an empty file" "<name>" true
    Trash "trash" "Move to the trash" "" false
    Undo "undo" "Undo the last trash, move, rename or copy" "" false
    Unmap "unmap" "Remove a key binding" "<keys>" true
    UnmarkAll "unmark-all" "Clear all marks" "" false
    Up "up" "Move the cursor up" "" false
    Visual "visual" "Visual mode: mark everything between here and the cursor as it moves" "" false
    ZoomIn "zoom-in" "Bigger text" "" false
    ZoomOut "zoom-out" "Smaller text" "" false
    ZoomReset "zoom-reset" "Text back to the configured size" "" false
}

/// `(keys, command line, description)`. `gd` is missing: its folder depends on the user, see [`default_bindings`].
const DEFAULT_BINDINGS: &[(&str, &str, &str)] = &[
    ("*", "invert-marks", "Invert marks in this folder"),
    ("-", "leave", "Go to the parent folder"),
    ("/", "search", "Jump to a matching name"),
    ("<A-1>", "tab 1", "Go to tab 1"),
    ("<A-2>", "tab 2", "Go to tab 2"),
    ("<A-3>", "tab 3", "Go to tab 3"),
    ("<A-4>", "tab 4", "Go to tab 4"),
    ("<A-5>", "tab 5", "Go to tab 5"),
    ("<A-6>", "tab 6", "Go to tab 6"),
    ("<A-7>", "tab 7", "Go to tab 7"),
    ("<A-8>", "tab 8", "Go to tab 8"),
    ("<A-9>", "tab 9", "Go to tab 9"),
    ("<A-CR>", "properties", "Show or hide details and total size under the preview"),
    ("<A-Left>", "back", "Go back in history"),
    ("<A-Right>", "forward", "Go forward in history"),
    ("<BS>", "leave", "Go to the parent folder"),
    ("<C-+>", "zoom-in", "Bigger text"),
    ("<C-->", "zoom-out", "Smaller text"),
    ("<C-0>", "zoom-reset", "Text back to the configured size"),
    ("<C-=>", "zoom-in", "Bigger text"),
    ("<C-S-Tab>", "prev-tab", "Go to the previous tab"),
    ("<C-Tab>", "next-tab", "Go to the next tab"),
    ("<C-a>", "mark-all", "Mark everything in this folder"),
    ("<C-c>", "copy", "Copy to the clipboard"),
    ("<C-d>", "half-page-down", "Move half a page down"),
    ("<C-f>", "find", "Fuzzy find files below this folder"),
    ("<C-h>", "toggle-hidden", "Show or hide dotfiles"),
    ("<C-k>", "command", "Open the command palette"),
    ("<C-n>", "new-window", "Open another window here"),
    ("<C-q>", "quit", "Close the window"),
    ("<C-r>", "reload", "Reload the listing"),
    ("<C-t>", "new-tab", "Open a tab here (or at a path)"),
    ("<C-u>", "half-page-up", "Move half a page up"),
    ("<C-v>", "paste", "Paste here"),
    ("<C-w>", "close-tab", "Close this tab (the window, if it is the last)"),
    ("<C-x>", "cut", "Cut to the clipboard"),
    ("<C-z>", "undo", "Undo the last trash, move, rename or copy"),
    ("<CR>", "open", "Open with the default application"),
    ("<Del>", "trash", "Move to the trash"),
    ("<Down>", "down", "Move the cursor down"),
    ("<End>", "bottom", "Go to the last entry (or line N)"),
    ("<F2>", "rename", "Rename the entry under the cursor (several marked: bulk rename)"),
    ("<Home>", "top", "Go to the first entry (or line N)"),
    ("<Left>", "leave", "Go to the parent folder"),
    ("<PageDown>", "page-down", "Move a page down"),
    ("<PageUp>", "page-up", "Move a page up"),
    ("<Right>", "enter", "Enter the folder or open the file"),
    ("<S-Del>", "delete", "Delete permanently (asks first)"),
    ("<Space>", "toggle-mark", "Mark or unmark, then move down"),
    ("<Up>", "up", "Move the cursor up"),
    ("A", "create-folder", "Create a folder"),
    ("G", "bottom", "Go to the last entry (or line N)"),
    ("H", "back", "Go back in history"),
    ("J", "preview-down", "Scroll the preview down, or turn to the next PDF page"),
    ("K", "preview-up", "Scroll the preview up, or turn to the previous PDF page"),
    ("L", "forward", "Go forward in history"),
    ("N", "search-prev", "Previous search match"),
    ("O", "open-with", "Choose an application to open with"),
    ("R", "bulk-rename", "Rename marked items (or the whole folder) in $EDITOR"),
    ("T", "terminal", "Open a terminal in this folder"),
    ("V", "visual", "Visual mode: mark everything between here and the cursor as it moves"),
    ("a", "create", "Create a file, or a folder if it ends with /"),
    ("cw", "rename", "Rename the entry under the cursor (several marked: bulk rename)"),
    ("dD", "trash", "Move to the trash"),
    ("dX", "delete", "Delete permanently (asks first)"),
    ("dd", "cut", "Cut to the clipboard"),
    ("f", "filter", "Filter this folder as you type"),
    ("g/", "cd /", "Root /"),
    ("gb", "cd ~/.local/share/Trash/files", "Trash (bin)"),
    ("gc", "cd ~/.config", "~/.config"),
    ("gg", "top", "Go to the first entry (or line N)"),
    ("gh", "cd ~", "Home"),
    ("gn", "new-tab", "Open a tab here (or at a path)"),
    ("gp", "prev-tab", "Go to the previous tab"),
    ("gr", "cd ~/repos", "~/repos"),
    ("gt", "next-tab", "Go to the next tab"),
    ("gx", "open", "Open with the default application"),
    ("h", "leave", "Go to the parent folder"),
    ("j", "down", "Move the cursor down"),
    ("k", "up", "Move the cursor up"),
    ("l", "enter", "Enter the folder or open the file"),
    ("n", "search-next", "Next search match"),
    ("o", "open-with", "Choose an application to open with"),
    ("pl", "paste-link", "Paste as symbolic links"),
    ("pp", "paste", "Paste here"),
    ("q", "close-tab", "Close this tab (the window, if it is the last)"),
    ("r", "rename", "Rename the entry under the cursor (several marked: bulk rename)"),
    ("se", "sort extension", "Sort by extension"),
    ("sm", "sort modified", "Sort by modified time"),
    ("sn", "sort name", "Sort by name"),
    ("sr", "sort reverse", "Reverse the sort"),
    ("ss", "sort size", "Sort by size"),
    ("uq", "reopen-tab", "Reopen the last closed tab"),
    ("ur", "restore", "Restore from trash"),
    ("uu", "undo", "Undo the last trash, move, rename or copy"),
    ("uv", "unmark-all", "Clear all marks"),
    ("v", "visual", "Visual mode: mark everything between here and the cursor as it moves"),
    ("w", "tasks", "Show copy, move and delete progress"),
    ("yd", "copy-dir", "Copy this folder's path as text"),
    ("yn", "copy-name", "Copy the file name as text"),
    ("yp", "copy-path", "Copy the full path as text"),
    ("yy", "copy", "Copy to the clipboard"),
    ("zf", "filter", "Filter this folder as you type"),
    ("zh", "toggle-hidden", "Show or hide dotfiles"),
    ("zp", "toggle-preview", "Show or hide the preview column"),
    ("~", "cd ~", "Home"),
];

/// Every default binding, with `gd` going to `downloads`.
pub fn default_bindings(downloads: &Path) -> Vec<(String, String, String)> {
    let mut all: Vec<_> = DEFAULT_BINDINGS
        .iter()
        .map(|(keys, command, description)| ((*keys).into(), (*command).into(), (*description).into()))
        .collect();
    all.push(("gd".into(), format!("cd {}", quote(&downloads.to_string_lossy())), "Downloads".into()));
    all
}

pub fn find(name: &str) -> Option<&'static CommandDef> {
    COMMANDS.iter().find(|c| c.name == name)
}

/// Whether a key that is held down runs it again and again. The rest needs a press each time, as the system can also
/// repeat a key that was let go: the release can reach the window late.
pub fn runs_while_held(line: &str) -> bool {
    use CommandId::*;
    find(line).is_some_and(|command| {
        matches!(
            command.id,
            Up | Down
                | PageUp
                | PageDown
                | HalfPageUp
                | HalfPageDown
                | Top
                | Bottom
                | PreviewUp
                | PreviewDown
                | SearchNext
                | SearchPrev
                | Leave
                | Back
                | Forward
                | NextTab
                | PrevTab
                | ZoomIn
                | ZoomOut
                | ToggleMark
        )
    })
}

/// Splits a command line with shell-like quoting: 'single', "double", \escapes. `#` is an ordinary character.
pub fn split(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        // A backslash at the end of the line stands for itself.
        let escaped = if c == '\\' && quote != Some('\'') { chars.next_if(|_| true) } else { None };
        if let Some(next) = escaped {
            word.get_or_insert_default().push(next);
        } else if quote == Some(c) {
            quote = None;
        } else if quote.is_none() && matches!(c, '\'' | '"') {
            quote = Some(c);
            word.get_or_insert_default();
        } else if quote.is_none() && c.is_whitespace() {
            words.extend(word.take());
        } else {
            word.get_or_insert_default().push(c);
        }
    }
    words.extend(word);
    words
}

pub fn quote(argument: &str) -> String {
    if !argument.is_empty() && !argument.contains(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '\\')) {
        return argument.to_owned();
    }
    format!("'{}'", argument.replace('\'', r"'\''"))
}

/// `~` and `~/...` under `home`; anything else unchanged.
pub fn expand_home(path: &str, home: &Path) -> PathBuf {
    match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            let mut full = home.as_os_str().to_owned();
            full.push(rest);
            full.into()
        }
        _ => path.into(),
    }
}

/// `$HOME`, or `/` without one.
pub fn home_dir() -> PathBuf {
    match std::env::var_os("HOME") {
        Some(home) if !home.is_empty() => Path::new(&home).components().collect(),
        _ => "/".into(),
    }
}

/// The folder an XDG variable names. Relative values don't count, as the specification says.
pub(crate) fn xdg_dir(value: Option<OsString>, home: &Path, fallback: &str) -> PathBuf {
    value.map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home.join(fallback))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Qt build's list, without `enter`, which depends on what is under the cursor.
    #[test]
    fn only_moving_scrolling_zooming_and_marking_run_while_a_key_is_held() {
        let mut held: Vec<_> = COMMANDS.iter().map(|command| command.name).filter(|name| runs_while_held(name)).collect();
        held.sort_unstable();
        let expected = [
            "back",
            "bottom",
            "down",
            "forward",
            "half-page-down",
            "half-page-up",
            "leave",
            "next-tab",
            "page-down",
            "page-up",
            "prev-tab",
            "preview-down",
            "preview-up",
            "search-next",
            "search-prev",
            "toggle-mark",
            "top",
            "up",
            "zoom-in",
            "zoom-out",
        ];
        assert_eq!(held, expected);
        assert!(!runs_while_held("down 2") && !runs_while_held("cd ~"), "one with arguments needs a press each time");
    }

    #[test]
    fn splits_command_lines() {
        assert_eq!(split("cd \"my dir\""), ["cd", "my dir"]);
        assert_eq!(split("map gw 'cd ~/work'"), ["map", "gw", "cd ~/work"]);
        let tricky = "it's here";
        assert_eq!(split(&format!("x {}", quote(tricky)))[1], tricky);
    }

    #[test]
    fn home_is_expanded_only_at_the_start() {
        let home = Path::new("/home/you");
        assert_eq!(expand_home("~", home), home);
        assert_eq!(expand_home("~//a", home).as_os_str(), "/home/you//a");
        for same in ["~you/a", "/a/~", "a", ""] {
            assert_eq!(expand_home(same, home), Path::new(same));
        }
    }

    #[test]
    fn relative_xdg_folders_are_ignored() {
        let home = Path::new("/home/you");
        assert_eq!(xdg_dir(Some("/c".into()), home, ".config"), Path::new("/c"));
        for value in [None, Some("".into()), Some("c".into())] {
            assert_eq!(xdg_dir(value, home, ".config"), Path::new("/home/you/.config"));
        }
    }
}
