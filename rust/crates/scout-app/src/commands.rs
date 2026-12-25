//! Running commands. Every [`CommandId`] is matched here, so none can be forgotten.
//! Qt source: registerCommands and runCommandLine in mainwindow.cpp.

use std::sync::Arc;

use rune::Tx;
use scout_core::commands::{CommandId as Id, find, split};
use scout_core::config::{Setting, map_command, parse_option, parse_sort};
use scout_core::state::StateFile;

use crate::programs::TextOf;
use crate::visual::keeps_visual;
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
        if !keeps_visual(command.id) {
            self.end_visual(tx);
        }
        if command.requires_args && words.is_empty() {
            self.open_palette(&format!("{} ", command.name), tx);
            return true;
        }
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
                use crate::navigation::Slot::{Current, Parent};
                [Current, Parent].into_iter().for_each(|slot| self.list(slot));
                self.apps = Arc::default();
            }
            Id::ToggleMark => {
                for _ in 0..n {
                    let Some(path) = self.current.at_cursor().map(|e| e.path.clone()) else { break };
                    self.marks.toggle(&path);
                    self.set_cursor(self.current.cursor as i64 + 1, tx);
                }
            }
            Id::MarkAll => self.marks.add(self.current.rows().map(|e| e.path.clone())),
            Id::InvertMarks => self.current.rows().for_each(|e| self.marks.toggle(&e.path)),
            Id::UnmarkAll => self.marks.clear(),
            Id::ToggleHidden => {
                self.apply(Setting::Hidden(None), tx);
                self.info(if self.options.show_hidden { "showing hidden files" } else { "hiding hidden files" }, tx);
            }
            Id::TogglePreview => self.apply(Setting::Preview(None), tx),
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
            Id::Map => {
                let line = map_command(args);
                let description = self.action_label(&line).unwrap_or_else(|| line.clone());
                self.keys.bind(&args[0], &line, &description, self.loading_config);
            }
            Id::Unmap => self.keys.unbind(args.first().map_or("", String::as_str)),
            Id::ZoomIn => self.zoom(1.0, tx),
            Id::ZoomOut => self.zoom(-1.0, tx),
            Id::ZoomReset => {
                self.look.zoom.reset();
                self.remember_zoom(tx);
            }
            Id::CloseTab if self.tabs.count() > 1 => self.close_tab(&self.trigger("close-tab"), tx),
            Id::CloseTab => self.quit(self.trigger("close-tab on the last tab"), tx),
            Id::Quit => self.quit(self.trigger("quit"), tx),
            Id::OpenWith => self.open_with(tx),
            Id::Command | Id::Help => self.open_palette("", tx),
            Id::Find => self.open_finder(tx),
            Id::Filter if rest.is_empty() => self.open_filter(tx),
            Id::Filter => {
                self.current.set_filter(&rest);
                self.rearrange(tx);
            }
            Id::Search => self.open_search(false, tx),
            Id::SearchBack => self.open_search(true, tx),
            Id::SearchNext => self.search_next(1, tx),
            Id::SearchPrev => self.search_next(-1, tx),
            Id::Tasks => self.show_tasks(tx),
            Id::Keymap => self.show_keymap(tx),
            Id::PreviewDown => self.scroll_preview(n, tx),
            Id::PreviewUp => self.scroll_preview(-n, tx),
            Id::Properties => self.toggle_properties(tx),
            Id::NewTab => self.new_tab((!rest.is_empty()).then_some(rest.as_str()), tx),
            Id::NextTab => self.next_tab(count, tx),
            Id::PrevTab => self.previous_tab(count.unwrap_or(1), tx),
            Id::Tab => self.go_to_tab(args.first().map_or("", String::as_str), tx),
            Id::ReopenTab => self.reopen_tab(tx),
            Id::Visual => self.toggle_visual(tx),
            Id::BulkRename => self.bulk_rename(tx),
            Id::Copy => self.yank(false, tx),
            Id::Cut => self.yank(true, tx),
            Id::Paste => self.paste(false, tx),
            Id::PasteLink => self.paste(true, tx),
            Id::Trash => self.trash_targets(tx),
            Id::Delete => self.delete_targets(tx),
            Id::Undo => self.undo(tx),
            Id::Restore => self.restore_targets(tx),
            Id::EmptyTrash => self.empty_trash(tx),
            Id::Rename => self.rename(&rest, tx),
            Id::Create if rest.is_empty() => self.ask_to_create(tx),
            Id::Create | Id::Touch => self.create(&rest, tx),
            Id::CreateFolder => self.ask_to_create_folder(tx),
            Id::Mkdir if rest.ends_with('/') => self.create(&rest, tx),
            Id::Mkdir => self.create(&format!("{rest}/"), tx),
            Id::CopyPath => self.copy_text(TextOf::Paths, tx),
            Id::CopyName => self.copy_text(TextOf::Names, tx),
            Id::CopyDir => self.copy_text(TextOf::Folder, tx),
            Id::CopyDebugReport => self.copy_text(TextOf::DebugReport, tx),
            Id::Terminal => self.open_terminal(tx),
            Id::NewWindow => self.new_window(tx),
            Id::Action => self.define_action(args, tx),
            Id::Menu => self.set_menu(args, tx),
            Id::RunAction => self.run_action(args.first().map_or("", String::as_str), tx),
            Id::Choose => self.choose(tx),
            Id::ChooseFilter => self.next_file_filter(tx),
        }
    }

    pub(crate) fn unported(&mut self, what: &str, tx: &mut Tx) {
        self.error(format!("{what} is not ported yet"), tx);
    }

    /// How a command was started, for the log: "quit (key <C-q>)".
    fn trigger(&self, name: &str) -> String {
        if self.trigger.is_empty() { format!("{name} (command)") } else { format!("{name} (key {})", self.trigger) }
    }

    fn zoom(&mut self, points: f64, tx: &mut Tx) {
        self.look.zoom.by(points);
        self.remember_zoom(tx);
    }

    pub(crate) fn remember_zoom(&mut self, tx: &mut Tx) {
        tx.instant();
        let zoomed = self.look.zoom.zoomed;
        if let Err(e) = (StateFile { path: self.places.state.clone() }).set_font_size(zoomed) {
            self.error(format!("can't remember the text size: {}", scout_core::os_message(&e)), tx);
        }
        self.set_cursor(self.current.cursor as i64, tx);
    }
}
