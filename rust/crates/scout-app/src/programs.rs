//! Actions, terminals, new windows and copying as text. Owner: U5. Qt source: runAction to copyActionOutput in mainwindow.cpp.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use rune::{ClipboardOffer, Tx};
use scout_core::actions::{self, Action};
use scout_core::clipboard::PLAIN;
use scout_core::desktop::{self, DesktopApp, DesktopApps};
use scout_core::entry::{EntryKind, FileEntry};
use scout_core::launcher::{self, RunResult};
use scout_core::{config, display_name, logging, os_message, report};

use crate::prompt::{Item, Question};
use crate::status::{Level, count};
use crate::window::Scout;

pub(crate) const PLAIN_UTF8: &str = "text/plain;charset=utf-8";

#[derive(Clone, Copy, Debug)]
pub(crate) enum TextOf {
    Paths,
    Names,
    Folder,
    DebugReport,
}

pub struct Programs {
    /// In the order scout.conf defines them.
    pub actions: Vec<Action>,
    /// The words of the `menu` line.
    pub menu: Vec<String>,
    /// Labels of the actions running now.
    pub running: Vec<String>,
    /// Read when first needed, and again after `reload`.
    pub apps: Option<Arc<DesktopApps>>,
    /// File dialogs offer no actions.
    pub in_chooser: bool,
    /// The whole config was checked before it runs, so its lines may name actions defined further down.
    pub(crate) loading_config: bool,
    /// Whether the window has the keyboard.
    active: bool,
    /// An action's label and output, copied once the window is active.
    waiting_copy: Option<(String, String)>,
}

impl Default for Programs {
    fn default() -> Self {
        Self {
            actions: Vec::new(),
            menu: actions::default_menu(),
            running: Vec::new(),
            apps: None,
            in_chooser: false,
            loading_config: false,
            active: false,
            waiting_copy: None,
        }
    }
}

impl Programs {
    pub fn action(&self, name: &str) -> Option<&Action> {
        self.actions.iter().find(|a| a.name == name)
    }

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
            self.in_background("check-icon", move || {
                if std::fs::File::open(&icon).is_err() {
                    logging::warning(&format!("action {name}: can't read the icon {}", icon.display()));
                }
            });
        }
        match self.programs.actions.iter_mut().find(|a| a.name == action.name) {
            Some(old) => *old = action,
            None => self.programs.actions.push(action),
        }
    }

    /// A `menu` line.
    pub(crate) fn set_menu(&mut self, items: &[String], tx: &mut Tx) {
        let names = self.programs.actions.iter().map(|a| a.name.clone()).collect();
        match actions::check_menu(items, &names) {
            Some(problem) if !self.programs.loading_config => self.error(problem, tx),
            _ => self.programs.menu = items.to_vec(),
        }
    }

    /// On the targets.
    pub(crate) fn run_action(&mut self, name: &str, tx: &mut Tx) {
        self.settle(tx);
        self.run_action_on(name, self.targets(), tx);
    }

    pub(crate) fn run_action_on(&mut self, name: &str, paths: Vec<PathBuf>, tx: &mut Tx) {
        let Some(action) = self.programs.action(name).cloned() else {
            self.error(format!("no action named {name}"), tx);
            return;
        };
        if self.programs.in_chooser {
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
        let item = |path: &PathBuf| Item {
            text: display_name(base_name(path)),
            icon: Some(FileEntry::stat(path).map_or(EntryKind::File, |e| EntryKind::of(&e))),
            description: path.parent().filter(|p| *p != self.current.path).map(|p| self.tilde(p)).unwrap_or_default(),
            data: path.clone().into(),
            ..Item::default()
        };
        let cancelled = format!("{} cancelled", action.label);
        let question = Question {
            title: format!("{}?", action.label),
            meta: count(paths.len(), "item"),
            items: paths.iter().map(item).collect(),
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
        if !result.started || result.crashed || result.exit_code != 0 {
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
        set_clipboard_text(text.into_bytes(), tx);
        self.say(Level::Success, format!("{label}: {} copied", if link { "link" } else { "output" }), tx);
    }

    /// The window got or lost the keyboard.
    pub(crate) fn window_activated(&mut self, active: bool, tx: &mut Tx) {
        self.programs.active = active;
        if active && let Some((label, text)) = self.programs.waiting_copy.take() {
            self.copy_action_output(&label, text, tx);
        }
    }

    /// `T`
    pub(crate) fn open_terminal(&mut self, tx: &mut Tx) {
        let Some(terminal) = desktop::terminal_program() else {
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
        self.in_background("start-program", move || {
            if let Err(e) = launcher::start_detached(&program, &arguments, &folder, None) {
                let problem = format!("could not start {}: {}", display_name(&program), os_message(&e));
                handle.update(move |s, tx| s.error(problem, tx));
            }
        });
    }

    pub(crate) fn launch_app(&mut self, app: &DesktopApp, paths: Vec<PathBuf>, _: &mut Tx) {
        let (app, folder, handle) = (app.clone(), self.current.path.clone(), self.handle.clone());
        self.in_background("start-program", move || {
            let started = app.launch(&paths, &folder, None);
            handle.update(move |s, tx| match started {
                Ok(()) => s.info(format!("opened with {}", app.name), tx),
                Err(problem) => s.error(problem, tx),
            });
        });
    }

    pub(crate) fn in_background(&self, name: &str, work: impl FnOnce() + Send + 'static) {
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
                set_clipboard_text(joined(targets.iter().map(|p| p.as_os_str())), tx);
                match targets.as_slice() {
                    [only] => self.tilde(only),
                    several => count(several.len(), "path"),
                }
            }
            TextOf::Names => {
                set_clipboard_text(joined(targets.iter().map(|p| base_name(p))), tx);
                targets.iter().map(|p| display_name(base_name(p))).collect::<Vec<_>>().join(", ")
            }
            TextOf::Folder => {
                set_clipboard_text(self.current.path.as_os_str().as_bytes().to_vec(), tx);
                self.tilde(&self.current.path)
            }
            TextOf::DebugReport => {
                self.copy_debug_report();
                return;
            }
        };
        self.info(format!("copied {said}"), tx);
    }

    fn copy_debug_report(&self) {
        let environment = report::Environment {
            home: self.places.home.clone(),
            config_path: self.places.config.clone().unwrap_or_else(config::default_path),
            log_path: logging::path().unwrap_or_else(|| self.places.state.with_file_name("scout.log")),
            ..report::Environment::current("wayland")
        };
        let (keys, handle) = (self.default_keys.clone(), self.handle.clone());
        self.in_background("debug-report", move || {
            let home = environment.home.clone();
            let text = report::build(&environment, |text| config::analyze(text, &keys, &home));
            handle.update(move |s, tx| {
                set_clipboard_text(text.into_bytes(), tx);
                s.info("copied the debug report; paste it into a bug report", tx);
            });
        });
    }
}

/// Bytes, because a file name may not be valid UTF-8.
fn set_clipboard_text(text: Vec<u8>, tx: &mut Tx) {
    tx.copy_formats(ClipboardOffer::new().mime(PLAIN_UTF8, text.clone()).mime(PLAIN, text));
}
