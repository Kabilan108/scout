//! Running commands. Every [`CommandId`] is matched here, so none can be forgotten.
//! Qt source: registerCommands and runCommandLine in mainwindow.cpp.

use rune::Tx;
use scout_core::commands::{CommandId as Id, find, split};
use scout_core::config::{map_command, parse_option, parse_sort};
use scout_core::state::StateFile;

use crate::window::Scout;

impl Scout {
    /// Runs a command line such as "cd ~/work". False, with a message, if it can't.
    pub fn run_line(&mut self, line: &str, count: Option<u32>, tx: &mut Tx) -> bool {
        self.settle(tx);
        let mut words = split(line);
        if words.is_empty() {
            return true;
        }
        let name = words.remove(0);
        let Some(command) = find(&name) else {
            self.error(format!("unknown command: {name}"), tx);
            return false;
        };
        self.run(command.id, &words, count, tx);
        true
    }

    fn run(&mut self, id: Id, args: &[String], count: Option<u32>, tx: &mut Tx) {
        let n = i64::from(count.unwrap_or(1));
        let page = self.current.visible_rows(self.look.row_height()) as i64;
        let here = self.current.cursor as i64;
        let last = self.current.len() as i64 - 1;
        let rest = args.join(" ");
        match id {
            Id::Down => self.set_cursor(here + n, tx),
            Id::Up => self.set_cursor(here - n, tx),
            Id::Top => self.set_cursor(n - 1, tx),
            Id::Bottom => self.set_cursor(count.map_or(last, |_| n - 1), tx),
            Id::HalfPageDown => self.set_cursor(here + n * (page / 2).max(1), tx),
            Id::HalfPageUp => self.set_cursor(here - n * (page / 2).max(1), tx),
            Id::PageDown => self.set_cursor(here + n * page, tx),
            Id::PageUp => self.set_cursor(here - n * page, tx),
            Id::Enter => self.enter(tx),
            Id::Leave => (0..n).for_each(|_| self.leave(tx)),
            Id::Open => self.open_targets(tx),
            Id::Cd => {
                self.cd_typed(if rest.is_empty() { "~" } else { &rest }, tx);
            }
            Id::Back => self.go_back(tx),
            Id::Forward => self.go_forward(tx),
            Id::Reload => {
                use crate::navigation::Slot::{Current, Inside, Parent};
                [Parent, Current, Inside].into_iter().for_each(|slot| self.list(slot));
            }
            Id::ToggleMark => {
                if let Some(path) = self.current.at_cursor().map(|e| e.path.clone()) {
                    self.marks.toggle(&path);
                    self.set_cursor(here + 1, tx);
                }
            }
            Id::MarkAll => self.marks.add(self.current.rows().map(|e| e.path.clone())),
            Id::InvertMarks => self.current.rows().for_each(|e| self.marks.toggle(&e.path)),
            Id::UnmarkAll => self.marks.clear(),
            Id::ToggleHidden => {
                self.options.show_hidden = !self.options.show_hidden;
                self.rearrange(tx);
            }
            Id::TogglePreview => self.show_preview = !self.show_preview,
            Id::Sort => match parse_sort(args) {
                Ok(setting) => self.apply(setting, tx),
                Err(problem) => self.error(problem, tx),
            },
            Id::Set => {
                match parse_option(args.first().map_or("", String::as_str), &args.get(1..).unwrap_or_default().join(" ")) {
                    Ok(setting) => self.apply(setting, tx),
                    Err(problem) => self.error(problem, tx),
                }
            }
            Id::Map if args.len() < 2 => self.error("usage: map <keys> <command>", tx),
            Id::Map => self.keys.bind(&args[0], &map_command(args), "", true),
            Id::Unmap => self.keys.unbind(args.first().map_or("", String::as_str)),
            Id::ZoomIn => self.zoom(1.0, tx),
            Id::ZoomOut => self.zoom(-1.0, tx),
            Id::ZoomReset => {
                self.look.zoom.reset();
                self.remember_zoom(tx);
            }
            Id::Quit | Id::CloseTab => self.close(self.reason(id), tx),
            Id::OpenWith
            | Id::Visual
            | Id::Copy
            | Id::Cut
            | Id::Paste
            | Id::PasteLink
            | Id::Trash
            | Id::Delete
            | Id::Undo
            | Id::Restore
            | Id::EmptyTrash
            | Id::BulkRename
            | Id::Rename
            | Id::Create
            | Id::CreateFolder
            | Id::Mkdir
            | Id::Touch
            | Id::CopyPath
            | Id::CopyName
            | Id::CopyDir
            | Id::CopyDebugReport
            | Id::Find
            | Id::Filter
            | Id::Search
            | Id::SearchBack
            | Id::SearchNext
            | Id::SearchPrev
            | Id::PreviewDown
            | Id::PreviewUp
            | Id::Command
            | Id::Terminal
            | Id::Tasks
            | Id::Properties
            | Id::Help
            | Id::Keymap
            | Id::NewWindow
            | Id::NewTab
            | Id::NextTab
            | Id::PrevTab
            | Id::Tab
            | Id::ReopenTab
            | Id::Choose
            | Id::ChooseFilter
            | Id::Action
            | Id::Menu
            | Id::RunAction => self.unported(name_of(id), tx),
        }
    }

    pub(crate) fn unported(&mut self, what: &str, tx: &mut Tx) {
        self.error(format!("{what} is not ported yet"), tx);
    }

    /// How a command was started, for the log: "quit (key <C-q>)".
    fn reason(&self, id: Id) -> String {
        let name = if id == Id::CloseTab { "close-tab on the last tab" } else { name_of(id) };
        if self.trigger.is_empty() { name.into() } else { format!("{name} (key {})", self.trigger) }
    }

    fn zoom(&mut self, points: f64, tx: &mut Tx) {
        self.look.zoom.by(points);
        self.remember_zoom(tx);
    }

    fn remember_zoom(&mut self, tx: &mut Tx) {
        tx.instant();
        let zoomed = self.look.zoom.zoomed;
        if let Err(e) = (StateFile { path: self.places.state.clone() }).set_font_size(zoomed) {
            self.error(format!("can't remember the text size: {}", scout_core::os_message(&e)), tx);
        }
        self.info(format!("text size {}", self.look.zoom.points()), tx);
        self.set_cursor(self.current.cursor as i64, tx);
    }
}

fn name_of(id: Id) -> &'static str {
    scout_core::commands::COMMANDS.iter().find(|c| c.id == id).map_or("", |c| c.name)
}
