//! Actions, terminals, new windows and copying as text. Qt source: runAction to copyActionOutput in mainwindow.cpp.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use rune::{ClipboardOffer, Tx};
use scout_core::actions::{self, Action};
use scout_core::clipboard::PLAIN;
use scout_core::commands::split;
use scout_core::desktop;
use scout_core::diagnostics::{self, Operation, Outcome};
use scout_core::launcher::{self, RunResult};
use scout_core::{config, display_name, logging, os_message, report};

use crate::files::PLAIN_UTF8;
use crate::prompt::Question;
use crate::status::{Level, count};
use crate::window::Scout;

#[derive(Clone, Copy, Debug)]
pub(crate) enum TextOf {
    Paths,
    Names,
    Folder,
    DebugReport,
}

pub struct Programs {
    /// The words of the `menu` line.
    pub menu: Vec<String>,
    /// Labels of the actions running now.
    pub running: Vec<String>,
    /// How many times files are being opened with their default apps.
    pub(crate) opening: usize,
    /// Whether the window has the keyboard.
    active: bool,
    /// An action's label and output, copied once the window is active.
    waiting_copy: Option<(String, String)>,
}

impl Default for Programs {
    fn default() -> Self {
        Self { menu: actions::default_menu(), running: Vec::new(), opening: 0, active: false, waiting_copy: None }
    }
}

impl Programs {
    /// "Send…" or "2 actions running…"
    pub fn status(&self) -> Option<String> {
        match self.running.as_slice() {
            [] => None,
            [only] => Some(format!("{only}…")),
            several => Some(format!("{} running…", count(several.len(), "action"))),
        }
    }
}

fn joined<'a>(parts: impl IntoIterator<Item = &'a OsStr>) -> Vec<u8> {
    parts.into_iter().map(OsStr::as_bytes).collect::<Vec<_>>().join(&b'\n')
}

fn base_name(path: &Path) -> &OsStr {
    path.file_name().unwrap_or(path.as_os_str())
}

impl Scout {
    pub(crate) fn action(&self, name: &str) -> Option<&Action> {
        self.actions.iter().find(|a| a.name == name)
    }

    /// The label of the action a "run-action" line names, to describe a key bound to it.
    pub(crate) fn action_label(&self, line: &str) -> Option<String> {
        let words = split(line);
        let [run, name, ..] = words.as_slice() else { return None };
        self.action(name).filter(|_| run == "run-action").map(|a| a.label.clone())
    }

    /// An `action` line.
    pub(crate) fn define_action(&mut self, words: &[String], tx: &mut Tx) {
        let (action, problem) = actions::parse(words, &self.places.home);
        if let Some(problem) = problem {
            self.error(problem, tx);
            return;
        }
        // Keys mapped before the action existed show its label too.
        self.keys.describe(&format!("run-action {}", action.name), &action.label);
        if let Some(icon) = action.icon.clone() {
            let name = action.name.clone();
            self.on_thread("check-icon", move || {
                if std::fs::File::open(&icon).is_err() {
                    logging::warning(&format!("action {name}: can't read the icon {}", icon.display()));
                }
            });
        }
        match self.actions.iter_mut().find(|a| a.name == action.name) {
            Some(old) => *old = action,
            None => self.actions.push(action),
        }
    }

    /// A `menu` line.
    pub(crate) fn set_menu(&mut self, items: &[String], tx: &mut Tx) {
        let names = self.actions.iter().map(|a| a.name.clone()).collect();
        // The whole config was checked before it runs, so its lines may name actions defined further down.
        match actions::check_menu(items, &names) {
            Some(problem) if !self.loading_config => self.error(problem, tx),
            _ => self.programs.menu = items.to_vec(),
        }
    }

    /// On the targets.
    pub(crate) fn run_action(&mut self, name: &str, tx: &mut Tx) {
        self.settle(tx);
        self.run_action_on(name, self.targets(), tx);
    }

    pub(crate) fn run_action_on(&mut self, name: &str, paths: Vec<PathBuf>, tx: &mut Tx) {
        let Some(action) = self.action(name).cloned() else {
            self.error(format!("no action named {name}"), tx);
            return;
        };
        if self.in_chooser {
            self.error("actions don't run in file dialogs", tx);
        } else if paths.is_empty() {
            self.info(format!("nothing selected for {}", action.label), tx);
        } else if action.files_only && paths.iter().any(|p| p.is_dir()) {
            self.error(format!("{} takes files, not folders", action.label), tx);
        } else if action.confirm {
            self.confirm_action(action, paths, tx);
        } else {
            self.start_action(action, paths, tx);
        }
    }

    fn confirm_action(&mut self, action: Action, paths: Vec<PathBuf>, tx: &mut Tx) {
        let cancelled = format!("{} cancelled", action.label);
        let question = Question {
            title: format!("{}?", action.label),
            meta: count(paths.len(), "item"),
            items: self.items_about(&paths),
            body: String::new(),
            yes: "run".into(),
            accept: Rc::new(move |s, tx| s.start_action(action.clone(), paths.clone(), tx)),
            reject: Some(Rc::new(move |s, tx| s.info(cancelled.clone(), tx))),
        };
        self.ask(question, tx);
    }

    fn start_action(&mut self, action: Action, paths: Vec<PathBuf>, _: &mut Tx) {
        let Some((program, fixed)) = action.command.split_first() else { return };
        logging::info(&format!("action {} started on {}", action.name, count(paths.len(), "item")));
        self.programs.running.push(action.label.clone());
        let arguments: Vec<OsString> = fixed.iter().cloned().chain(paths.into_iter().map(PathBuf::into_os_string)).collect();
        let (handle, program) = (self.handle.clone(), program.clone());
        launcher::run(&program, &arguments, &self.current.path, move |result| {
            handle.update(move |s, tx| s.finish_action(&action, &result, tx));
        });
    }

    fn finish_action(&mut self, action: &Action, result: &RunResult, tx: &mut Tx) {
        let label = &action.label;
        if let Some(at) = self.programs.running.iter().position(|l| l == label) {
            self.programs.running.remove(at);
        }
        let failed = !result.started || result.crashed || result.exit_code != 0;
        diagnostics::operation(Operation::Action, if failed { Outcome::Failed } else { Outcome::Done });
        if failed {
            let meta = match result {
                RunResult { started: false, .. } => "didn't start".into(),
                RunResult { crashed: true, .. } => "crashed".into(),
                _ => format!("exit {}", result.exit_code),
            };
            let output = if result.err.trim_ascii().is_empty() { &result.out } else { &result.err };
            let lines = launcher::readable_tail(output).join("\n");
            logging::error(&format!("action {} failed ({meta}): {lines}", action.name));
            self.show_failure(&format!("{label} failed"), &meta, output, tx);
            return;
        }
        logging::info(&format!("action {} finished", action.name));
        let text = String::from_utf8_lossy(&result.out).trim().to_owned();
        if !action.copy_output {
            self.say(Level::Success, format!("{label}: done"), tx);
        } else if result.out_truncated {
            self.say(Level::Warning, format!("{label}: done, but it printed too much to copy"), tx);
        } else if text.is_empty() {
            self.say(Level::Warning, format!("{label}: done, but it printed nothing to copy"), tx);
        } else if self.programs.active {
            self.copy_action_output(label, text, tx);
        } else {
            // Wayland ignores clipboard changes from a window without focus.
            self.programs.waiting_copy = Some((label.clone(), text));
            self.say(Level::Success, format!("{label}: done, copies when you return here"), tx);
        }
    }

    fn copy_action_output(&mut self, label: &str, text: String, tx: &mut Tx) {
        let link = !text.contains('\n') && (text.starts_with("https://") || text.starts_with("http://"));
        self.set_clipboard_text(text.into_bytes(), tx);
        self.say(Level::Success, format!("{label}: {} copied", if link { "link" } else { "output" }), tx);
    }

    /// The window got or lost the keyboard. True if that changed what it shows.
    pub(crate) fn window_activated(&mut self, active: bool, tx: &mut Tx) -> bool {
        self.programs.active = active;
        if !active {
            let open = self.menu.open.is_some();
            if open {
                self.close_menu(tx);
            }
            return open;
        }
        let Some((label, text)) = self.programs.waiting_copy.take() else { return false };
        self.copy_action_output(&label, text, tx);
        true
    }

    /// `T`
    pub(crate) fn open_terminal(&mut self, tx: &mut Tx) {
        let path = std::env::var_os("PATH");
        let Some(terminal) = desktop::terminal_program_from(self.places.terminal.as_deref(), path.as_deref()) else {
            self.error("no terminal found; set $TERMINAL", tx);
            return;
        };
        let folder = self.current.path.clone();
        self.start_program(terminal.clone().into(), desktop::terminal_folder_args(&terminal, &folder), folder);
    }

    /// `Ctrl-n`: another process, so that no window depends on this one.
    pub(crate) fn new_window(&mut self, tx: &mut Tx) {
        let scout = std::env::args_os().next().map_or_else(std::env::current_exe, |name| Ok(name.into()));
        match scout {
            Ok(scout) => self.start_program(scout.into(), vec![self.current.path.clone().into()], PathBuf::new()),
            Err(e) => self.error(format!("could not start scout: {}", os_message(&e)), tx),
        }
    }

    fn start_program(&self, program: OsString, arguments: Vec<OsString>, folder: PathBuf) {
        let handle = self.handle.clone();
        self.on_thread("start-program", move || {
            if let Err(e) = launcher::start_detached(&program, &arguments, &folder, None) {
                let problem = format!("could not start {}: {}", display_name(&program), os_message(&e));
                handle.update(move |s, tx| s.error(problem, tx));
            }
        });
    }

    pub(crate) fn on_thread(&self, name: &str, work: impl FnOnce() + Send + 'static) {
        if let Err(e) = rune::task::spawn(name, work) {
            logging::error(&format!("can't start a thread for {name}: {}", os_message(&e)));
        }
    }

    /// As text, on the clipboard.
    pub(crate) fn copy_text(&mut self, what: TextOf, tx: &mut Tx) {
        self.settle(tx);
        let targets = self.targets();
        let said = match what {
            TextOf::Paths => {
                self.set_clipboard_text(joined(targets.iter().map(|p| p.as_os_str())), tx);
                match targets.as_slice() {
                    [only] => self.tilde(only),
                    several => count(several.len(), "path"),
                }
            }
            TextOf::Names => {
                self.set_clipboard_text(joined(targets.iter().map(|p| base_name(p))), tx);
                targets.iter().map(|p| display_name(base_name(p))).collect::<Vec<_>>().join(", ")
            }
            TextOf::Folder => {
                self.set_clipboard_text(self.current.path.as_os_str().as_bytes().to_vec(), tx);
                self.tilde(&self.current.path)
            }
            TextOf::DebugReport => {
                self.copy_debug_report();
                return;
            }
        };
        self.info(format!("copied {said}"), tx);
    }

    /// Bytes, because a file name may not be valid UTF-8.
    fn set_clipboard_text(&mut self, text: Vec<u8>, tx: &mut Tx) {
        self.offer_clipboard(ClipboardOffer::new().mime(PLAIN_UTF8, text.clone()).mime(PLAIN, text), tx);
    }

    fn copy_debug_report(&self) {
        let environment = report::Environment {
            home: self.places.home.clone(),
            config_path: self.places.config.clone().unwrap_or_else(config::default_path),
            log_path: logging::path().unwrap_or_else(|| self.places.state.with_file_name("scout.log")),
            ..report::Environment::current("wayland")
        };
        let (keys, handle) = (self.default_keys.clone(), self.handle.clone());
        self.on_thread("debug-report", move || {
            let home = environment.home.clone();
            let text = report::build(&environment, |text| config::analyze(text, &keys, &home));
            handle.update(move |s, tx| {
                s.set_clipboard_text(text.into_bytes(), tx);
                s.info("copied the debug report; paste it into a bug report", tx);
            });
        });
    }
}
