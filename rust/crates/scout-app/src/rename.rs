//! Bulk rename through an editor. Owner: U4. Qt source: bulkRename to finishBulkRename in mainwindow.cpp.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use rune::Tx;
use scout_core::fileops::rename_all;
use scout_core::{Cancel, bulk_rename as names, desktop, display_name, launcher, os_message};
use tempfile::TempDir;

use crate::navigation::Slot;
use crate::prompt::{Item, Question};
use crate::status::{Level, count};
use crate::window::Scout;

const POLL: Duration = Duration::from_millis(250);

/// An editor is open on some names. Dropping this forgets about it and deletes its file, so saving there does nothing.
pub(crate) struct OpenEditor {
    _folder: TempDir,
    forgotten: Cancel,
}

impl Drop for OpenEditor {
    fn drop(&mut self) {
        self.forgotten.cancel();
    }
}

impl Scout {
    /// `R`: the marked items, or everything here. A second one replaces the first.
    pub(crate) fn bulk_rename(&mut self, tx: &mut Tx) {
        self.settle(tx);
        let paths = self.paths_to_rename();
        if paths.is_empty() {
            return;
        }
        if let Err(problem) = self.open_editor(paths, tx) {
            self.error(problem, tx);
        }
    }

    /// Marks in this folder keep their order on screen, and the others follow.
    fn paths_to_rename(&self) -> Vec<PathBuf> {
        let rows = self.current.rows().map(|e| &e.path);
        if self.marks.is_empty() {
            return rows.cloned().collect();
        }
        let mut paths: Vec<PathBuf> = rows.filter(|path| self.marks.contains(path)).cloned().collect();
        let mut others = self.marks.clone();
        paths.iter().for_each(|path| others.remove(path));
        paths.extend(others.paths());
        paths
    }

    fn open_editor(&mut self, paths: Vec<PathBuf>, tx: &mut Tx) -> Result<(), String> {
        let folder = self.current.path.clone();
        let text = names::to_text(&paths, &folder)?;
        self.editor_open = None;
        let own = tempfile::Builder::new()
            .prefix("scout-rename-")
            .tempdir_in(&self.places.temp)
            .map_err(|_| "could not create a temporary folder")?;
        let (file, done) = (own.path().join("names.txt"), own.path().join("done"));
        std::fs::write(&file, text).map_err(|_| format!("could not write {}", file.display()))?;

        let set = |name| std::env::var(name).ok();
        let path = std::env::var_os("PATH");
        let (visual, editor) = (set("VISUAL"), set("EDITOR"));
        let editor = names::editor(&self.editor, visual.as_deref(), editor.as_deref(), path.as_deref(), &file, &done);
        let mut argv = editor.argv;
        if editor.in_terminal {
            let terminal = desktop::terminal_program_from(self.places.terminal.as_deref(), path.as_deref())
                .ok_or_else(|| format!("no terminal found for {}; set $TERMINAL", editor.command))?;
            let options = desktop::terminal_exec_args(&terminal);
            argv.splice(0..0, std::iter::once(terminal).chain(options).map(Into::into));
        }
        let (program, arguments) = argv.split_first().ok_or("there is no editor")?;
        launcher::start_detached(program, arguments, &folder, None)
            .map_err(|_| format!("could not start {}", program.display()))?;

        let forgotten = Cancel::default();
        let (number, handle, still) = (paths.len(), self.handle.clone(), forgotten.clone());
        let wait = move || {
            let Some(status) = wait_for_status(&done, &still) else { return };
            let edited = std::fs::read(&file);
            handle.update_if(move |s, tx| {
                // The window may have closed, or opened another editor, since.
                if still.is_cancelled() {
                    return false;
                }
                s.editor_open = None;
                match edited {
                    _ if status != "0" => {
                        s.error(format!("the editor exited with status {status}; nothing renamed"), tx);
                    }
                    Err(e) if e.kind() != ErrorKind::NotFound => {
                        s.error(format!("could not read the names: {}; nothing renamed", os_message(&e)), tx);
                    }
                    edited => s.finish_bulk_rename(&paths, &edited.unwrap_or_default(), &folder, tx),
                }
                true
            });
        };
        let thread = std::thread::Builder::new().name("wait-for-editor".into()).spawn(wait);
        thread.map_err(|e| format!("could not wait for {}: {}", editor.command, os_message(&e)))?;
        self.editor_open = Some(OpenEditor { _folder: own, forgotten });
        self.info(format!("editing {} in {}; save and quit to rename", count(number, "name"), editor.command), tx);
        Ok(())
    }

    /// Asks before renaming. `edited` is what [`names::to_text`] gave, after the user changed it.
    pub fn finish_bulk_rename(&mut self, paths: &[PathBuf], edited: &[u8], folder: &Path, tx: &mut Tx) {
        let renames = match names::from_text(paths, edited, folder) {
            Ok(renames) if renames.is_empty() => return self.info("no names changed", tx),
            Ok(renames) => renames,
            Err(problem) => return self.error(problem, tx),
        };
        let item = |(from, to): &(PathBuf, PathBuf)| {
            let elsewhere = from.parent().filter(|parent| *parent != self.current.path);
            Item {
                text: format!("{}  →  {}", name_of(from), name_of(to)),
                description: elsewhere.map(|parent| self.tilde(parent)).unwrap_or_default(),
                ..Item::default()
            }
        };
        let question = Question {
            title: format!("Rename {}?", count(renames.len(), "item")),
            meta: "bulk rename".into(),
            items: renames.iter().map(item).collect(),
            body: String::new(),
            yes: "rename".into(),
            accept: Rc::new(move |s, tx| {
                s.apply_renames(&renames, true, tx);
            }),
            reject: Some(Rc::new(|s, tx| s.info("bulk rename cancelled", tx))),
        };
        self.ask(question, tx);
    }

    /// Runs here and not in the background: a window that closed halfway would leave files under temporary names.
    /// Marks and the cursor go along. False, with a message, if something couldn't be renamed.
    pub fn apply_renames(&mut self, renames: &[(PathBuf, PathBuf)], record: bool, tx: &mut Tx) -> bool {
        self.settle(tx);
        let (done, problems) = rename_all(renames);
        let here = self.current.path.clone();
        let under_cursor = self.last_selected.get(&here).map(|name| here.join(name));
        let marked: Vec<&PathBuf> = done.iter().filter(|(from, _)| self.marks.contains(from)).map(|(_, to)| to).collect();
        done.iter().for_each(|(from, _)| self.marks.remove(from));
        self.marks.add(marked.into_iter().cloned());
        if let Some((_, to)) = done.iter().find(|(from, _)| Some(from) == under_cursor.as_ref())
            && to.parent() == Some(&here)
        {
            self.wanted = to.file_name().map(Into::into);
        }
        if record {
            self.undo_stack.record_renames(&done);
        }
        self.list(Slot::Current);
        if let Some(first) = problems.first() {
            let more = if problems.len() > 1 { format!(" (+{} more)", problems.len() - 1) } else { String::new() };
            self.error(format!("{first}{more}"), tx);
            return false;
        }
        if record {
            self.say(Level::Success, format!("renamed {}", count(done.len(), "item")), tx);
        }
        true
    }
}

fn name_of(path: &Path) -> String {
    display_name(path.file_name().unwrap_or(path.as_os_str()))
}

/// The editor's exit status, once it is closed. `None` if nobody wants to know any more.
fn wait_for_status(done: &Path, forgotten: &Cancel) -> Option<String> {
    let mut was_empty = false;
    while !forgotten.is_cancelled() {
        match std::fs::read(done) {
            // The shell makes the file first and writes to it next. On a full disk it stays empty.
            Ok(status) if status.is_empty() && !was_empty => was_empty = true,
            Ok(status) => return Some(String::from_utf8_lossy(&status).trim().to_owned()),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(_) => return Some("?".into()),
        }
        std::thread::sleep(POLL);
    }
    None
}
