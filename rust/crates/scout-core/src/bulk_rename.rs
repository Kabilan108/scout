//! Renaming many files as lines of text. Owner: C1. Qt source: bulkRenameLines to finishBulkRename and
//! editorCommand in mainwindow.cpp.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use rustix::fs::Access;

use crate::fileops::{base_name, clean};

/// The text to edit. Names that can't be a line of UTF-8 are refused.
pub fn to_text(paths: &[PathBuf], folder: &Path) -> Result<String, String> {
    Ok(lines(paths, folder)?.join("\n") + "\n")
}

/// Entries of `folder` are shown by name, the others by their full path.
fn lines<'a>(paths: &'a [PathBuf], folder: &Path) -> Result<Vec<&'a str>, String> {
    let line = |path: &'a PathBuf| {
        if path.as_os_str().as_encoded_bytes().contains(&b'\n') {
            return Err(format!("can't bulk rename names with line breaks: {}", base_name(path)));
        }
        let name = path.file_name().filter(|_| path.parent() == Some(folder)).unwrap_or(path.as_os_str());
        name.to_str().ok_or_else(|| format!("can't bulk rename names that aren't valid UTF-8: {}", base_name(path)))
    };
    paths.iter().map(line).collect()
}

/// The renames the edited text asks for; unchanged lines are left out.
pub fn from_text(paths: &[PathBuf], edited: &[u8], folder: &Path) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    let originals = lines(paths, folder)?;
    let text = std::str::from_utf8(edited).map_err(|error| {
        let line = edited[..error.valid_up_to()].iter().filter(|&&b| b == b'\n').count() + 1;
        format!("line {line} isn't valid UTF-8; nothing renamed")
    })?;
    // Some editors put a byte order mark in front.
    let marked = text.strip_prefix('\u{feff}').filter(|_| !originals.first().is_some_and(|name| name.starts_with('\u{feff}')));
    let mut edited: Vec<&str> = marked.unwrap_or(text).trim_end_matches('\n').split('\n').collect();

    // An editor set to CRLF adds a \r to every line, but on Linux a \r can also end a real name.
    let crlf = edited.iter().all(|line| line.ends_with('\r'));
    while let Some(last) = edited.last()
        && (last.is_empty() || crlf && *last == "\r" && originals.get(edited.len() - 1) != Some(last))
    {
        edited.pop();
    }
    for (line, original) in edited.iter_mut().zip(&originals) {
        if line == original {
            continue;
        }
        match line.strip_suffix('\r') {
            Some(stripped) if crlf || stripped == *original => *line = stripped,
            _ => {}
        }
    }

    if edited.len() != paths.len() {
        return Err(format!("expected {} lines but got {}; nothing renamed", paths.len(), edited.len()));
    }
    let mut renames = Vec::new();
    for (i, (from, line)) in paths.iter().zip(edited).enumerate() {
        let number = i + 1;
        if matches!(line, "" | "." | "..") || line.contains('\0') {
            return Err(format!("line {number} is not a usable name; nothing renamed"));
        }
        let to = if from.parent() == Some(folder) {
            if line.contains('/') {
                return Err(format!("line {number}: names can't contain /; nothing renamed"));
            }
            folder.join(line)
        } else {
            let to = clean(Path::new(line));
            if to.parent() != from.parent() {
                return Err(format!("line {number}: bulk rename can't move items between folders"));
            }
            to
        };
        if to != *from {
            renames.push((from.clone(), to));
        }
    }
    Ok(renames)
}

/// How to open the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Editor {
    /// For messages: "nvim", or whatever the user configured.
    pub command: String,
    pub argv: Vec<OsString>,
    pub in_terminal: bool,
}

const GRAPHICAL: [&str; 13] = [
    "code",
    "codium",
    "cursor",
    "subl",
    "zed",
    "zeditor",
    "gedit",
    "gnome-text-editor",
    "kate",
    "kwrite",
    "mousepad",
    "gvim",
    "neovide",
];

/// `configured` is `set editor`; `visual` and `editor` are $VISUAL and $EDITOR. Falls back to nvim, vim, vi and nano
/// in `path`, and to vi if none is there. Once the editor is closed, its exit status is in the file `done`: a terminal
/// may hand the command to a running instance and exit right away, so its own exit says nothing.
pub fn editor(
    configured: &str,
    visual: Option<&str>,
    editor: Option<&str>,
    path: Option<&OsStr>,
    file: &Path,
    done: &Path,
) -> Editor {
    editor_with(crate::commands::split, [Some(configured), visual, editor], path, file, done)
}

fn editor_with(
    split: impl Fn(&str) -> Vec<String>,
    candidates: [Option<&str>; 3],
    path: Option<&OsStr>,
    file: &Path,
    done: &Path,
) -> Editor {
    let chosen = candidates.into_iter().flatten().map(str::trim).find(|command| !command.is_empty());
    let command = chosen.unwrap_or_else(|| {
        ["nvim", "vim", "vi", "nano"].into_iter().find(|name| path.is_some_and(|path| on_path(name, path))).unwrap_or("vi")
    });
    let program = split(command).into_iter().next().unwrap_or_default();
    // sh runs it, so that commands with arguments such as "code --wait" work.
    let script = format!("{command} \"$1\"; printf '%s' \"$?\" > \"$2\"");
    Editor {
        command: command.to_owned(),
        argv: vec!["sh".into(), "-c".into(), script.into(), "sh".into(), file.into(), done.into()],
        in_terminal: !GRAPHICAL.contains(&base_name(Path::new(&program)).as_str()),
    }
}

fn on_path(program: &str, path: &OsStr) -> bool {
    std::env::split_paths(path)
        .map(|folder| folder.join(program))
        .any(|file| file.is_file() && rustix::fs::access(&file, Access::EXEC_OK).is_ok())
}

#[cfg(test)]
mod tests {
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    const FOLDER: &str = "/work";

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(|name| Path::new(FOLDER).join(name)).collect()
    }

    /// The new names, for entries of the folder.
    fn edit(names: &[&str], edited: &str) -> Result<Vec<(String, String)>, String> {
        let renames = from_text(&paths(names), edited.as_bytes(), Path::new(FOLDER))?;
        Ok(renames.iter().map(|(from, to)| (base_name(from), base_name(to))).collect())
    }

    fn pairs(renames: &[(&str, &str)]) -> Result<Vec<(String, String)>, String> {
        Ok(renames.iter().map(|(from, to)| ((*from).into(), (*to).into())).collect())
    }

    #[test]
    fn bulk_rename_keeps_carriage_return_names() {
        let names = ["notes.md", "odd\r", "z"];
        let text = to_text(&paths(&names), Path::new(FOLDER)).unwrap();
        assert_eq!(text, "notes.md\nodd\r\nz\n");
        assert_eq!(edit(&names, &text), pairs(&[]));
        // An editor that writes CRLF adds a \r to every line, odd\r included.
        assert_eq!(edit(&names, "notes.md\r\nodd\r\r\nz\r\n"), pairs(&[]));
        // An edited name loses only the editor's \r.
        assert_eq!(edit(&names, "notes2.md\r\nodd\r\r\nz\r\n"), pairs(&[("notes.md", "notes2.md")]));
        assert_eq!(edit(&names, "notes.md\r\nodd2\r\r\nz\r\n\r\n"), pairs(&[("odd\r", "odd2\r")]));
        assert_eq!(edit(&names, "notes.md\r\nodd\r\r\nz\r\n\r\n\r\n"), pairs(&[]));
        // A name can be nothing but a \r.
        assert_eq!(edit(&["a\r", "\r"], "a\r\n\r\n"), pairs(&[]));
        assert_eq!(edit(&["a", "\r"], "b\r\n\r\r\n"), pairs(&[("a", "b")]));
        // Without CRLF, a \r is part of the name.
        assert_eq!(edit(&names, "notes.md\nodd\r\nz2\r\n"), pairs(&[("z", "z2\r")]));
    }

    #[test]
    fn edited_text_becomes_renames() {
        assert_eq!(edit(&["a", "b"], "b\na\n\n\n"), pairs(&[("a", "b"), ("b", "a")]));
        assert_eq!(edit(&["a", "b"], "a\n b "), pairs(&[("b", " b ")]));
        assert_eq!(edit(&["a"], "\u{feff}a\n"), pairs(&[]));
        assert_eq!(edit(&["\u{feff}a"], "\u{feff}a\n"), pairs(&[]));
        for (edited, problem) in [
            ("a\n", "expected 2 lines but got 1; nothing renamed"),
            ("", "expected 2 lines but got 0; nothing renamed"),
            ("a\nb\nc\n", "expected 2 lines but got 3; nothing renamed"),
            // A line with only a \r is blank for an editor that writes CRLF, and a line of its own otherwise.
            ("a\nb\n\r\n", "expected 2 lines but got 3; nothing renamed"),
            ("a\r\n\r\n", "expected 2 lines but got 1; nothing renamed"),
            ("a\r\n\r\n\r\n\r\n", "expected 2 lines but got 1; nothing renamed"),
            ("\r\n\r\n", "expected 2 lines but got 0; nothing renamed"),
            ("\nb\n", "line 1 is not a usable name; nothing renamed"),
            ("a\n..\n", "line 2 is not a usable name; nothing renamed"),
            ("a\nb\0c\n", "line 2 is not a usable name; nothing renamed"),
            ("a\nx/y\n", "line 2: names can't contain /; nothing renamed"),
        ] {
            assert_eq!(edit(&["a", "b"], edited), Err(problem.into()), "{edited:?}");
        }
        let problem = from_text(&paths(&["a", "b"]), b"a\ncaf\xe9\n", Path::new(FOLDER));
        assert_eq!(problem, Err("line 2 isn't valid UTF-8; nothing renamed".into()));
    }

    #[test]
    fn entries_of_other_folders_are_edited_by_path() {
        let (folder, paths) = (Path::new(FOLDER), paths(&["a", "/other/b"]));
        assert_eq!(to_text(&paths, folder).unwrap(), "a\n/other/b\n");
        let renames = from_text(&paths, b"a\n/other/./c\n", folder).unwrap();
        assert_eq!(renames, [(PathBuf::from("/other/b"), PathBuf::from("/other/c"))]);
        for line in ["/elsewhere/b", "b", "/other/deeper/b", "/other/../b"] {
            let problem = from_text(&paths, format!("a\n{line}\n").as_bytes(), folder);
            assert_eq!(problem, Err("line 2: bulk rename can't move items between folders".into()), "{line}");
        }
    }

    #[test]
    fn names_that_are_no_line_of_text_are_refused() {
        let folder = Path::new(FOLDER);
        let problem = to_text(&paths(&["ok", "two\nlines"]), folder);
        assert_eq!(problem, Err("can't bulk rename names with line breaks: two\nlines".into()));
        let latin1 = folder.join(OsString::from_vec(b"caf\xe9".to_vec()));
        let problem = to_text(&[latin1], folder);
        assert_eq!(problem, Err("can't bulk rename names that aren't valid UTF-8: caf\u{fffd}".into()));
    }

    #[test]
    fn the_editor_comes_from_the_settings_the_environment_or_the_path() {
        let programs = tempfile::Builder::new().prefix("scout-C1-").tempdir().unwrap();
        for (name, mode) in [("nvim", 0o644), ("nano", 0o755)] {
            std::fs::write(programs.path().join(name), "").unwrap();
            std::fs::set_permissions(programs.path().join(name), std::fs::Permissions::from_mode(mode)).unwrap();
        }
        let split = |command: &str| command.split(' ').map(str::to_owned).collect();
        let editor = |candidates, path| editor_with(split, candidates, path, Path::new("/t/names.txt"), Path::new("/t/done"));
        let command = |candidates| editor(candidates, Some(programs.path().as_os_str())).command;
        assert_eq!(command([Some(" hx "), Some("vim"), Some("ed")]), "hx");
        assert_eq!(command([Some(" "), Some("vim"), Some("ed")]), "vim");
        assert_eq!(command([Some(""), None, Some("ed")]), "ed");
        // The nvim there isn't executable.
        assert_eq!(command([Some(""), None, None]), "nano");
        assert_eq!(editor([None; 3], None).command, "vi");

        let code = editor([Some("/usr/bin/code --wait"), None, None], None);
        let script = "/usr/bin/code --wait \"$1\"; printf '%s' \"$?\" > \"$2\"";
        assert_eq!(code.argv, ["sh", "-c", script, "sh", "/t/names.txt", "/t/done"]);
        assert!(!code.in_terminal);
        assert!(editor([Some("nvim -p"), None, None], None).in_terminal);
    }
}
