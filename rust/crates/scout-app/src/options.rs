//! scout.conf and `set`. Qt source: loadConfig and the `set` and `sort` commands in mainwindow.cpp.

use rune::{Tx, tok::Family};
use scout_core::config::{self, Setting};

use crate::window::Scout;

impl Scout {
    pub(crate) fn load_config(&mut self, tx: &mut Tx) {
        let Some(path) = self.places.config.clone() else { return };
        let Ok(text) = config::read(&path) else { return };
        let report = config::analyze(&text, &self.default_keys, &self.places.home);
        self.loading_config = true;
        for line in report.lines.iter().filter(|l| l.run) {
            self.run_line(&line.text, None, tx);
        }
        self.loading_config = false;
        if !report.errors.is_empty() {
            self.error(format!("scout.conf: {}", report.errors.join("; ")), tx);
        }
    }

    pub(crate) fn apply(&mut self, setting: Setting, tx: &mut Tx) {
        let flip = |old: bool, new: Option<bool>| new.unwrap_or(!old);
        match setting {
            Setting::Hidden(v) => self.options.show_hidden = flip(self.options.show_hidden, v),
            Setting::DirsFirst(v) => self.options.dirs_first = flip(self.options.dirs_first, v),
            Setting::Reverse(v) => self.options.reverse = flip(self.options.reverse, v),
            Setting::Preview(v) => {
                self.show_preview = flip(self.show_preview, v);
                self.let_go_of_hidden_preview();
            }
            Setting::LineNumbers(v) => self.line_numbers = flip(self.line_numbers, v),
            Setting::Sort(Some(key), reverse) => {
                self.options.sort = key;
                self.options.reverse |= reverse;
            }
            Setting::Sort(None, _) => self.options.reverse = !self.options.reverse,
            Setting::Theme(mode) => {
                self.look.mode = mode;
                self.look.refresh();
            }
            Setting::Font(name) => self.look.family = Family::intern(&name),
            Setting::FontSize(points) => {
                self.look.zoom.configure(points, !self.loading_config);
                // Another window may have saved a zoom this one never saw.
                if !self.loading_config {
                    self.remember_zoom(tx);
                }
            }
            Setting::Editor(command) => self.editor = command,
            Setting::Diagnostics(_) if self.loading_config => {}
            Setting::Diagnostics(_) => self.info("put it into scout.conf: diagnostics begin when scout starts", tx),
        }
        tx.instant();
        self.rearrange(tx);
    }
}
