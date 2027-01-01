//! The windows of `scout --service`. Qt source: service.cpp.
//! [`Desk`] stands at the bus thread and hands everything to [`Service`] on the UI thread.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rune::{App, AppHandle, AppSpec, CpuFirst, TransientParent, Tx, WindowSpec, col};
use scout_core::chooser::ChooserRequest;
use scout_core::logging::{self, Level};
use scout_core::{fileops, launcher};
use scout_service::{Reply, Show, Windows};

use crate::diagnostics;
use crate::dialog::dialog_app;
use crate::files::wait_for_tasks;
use crate::look::watch_desktop;
use crate::memory;
use crate::window::{Places, Scout, app_with};

/// As long as the Qt service stays without a window.
pub const IDLE: Duration = Duration::from_secs(600);

/// A window about to open.
pub struct Opening {
    pub key: String,
    pub app: App<Scout>,
    /// Lets the compositor focus the window; empty without one.
    pub activation_token: String,
}

/// Puts a window on the screen. Tests take the window instead.
pub type Opener = Box<dyn FnMut(Opening)>;

/// The state behind the service's windows. It has no window itself.
pub struct Service {
    places: Places,
    open: Opener,
    windows: HashMap<u64, AppHandle<Scout>>,
    /// The desktop's preference, once it's known.
    dark: Option<bool>,
}

/// Counts as an open window until it is dropped.
pub struct Ticket {
    number: u64,
    open: Arc<AtomicUsize>,
    service: AppHandle<Service>,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let number = self.number;
        self.service.update_if(move |service, _| {
            memory::release(service.windows.remove(&number));
            false
        });
        self.open.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Dialogs that were withdrawn and may not have a window yet.
type Withdrawn = Arc<Mutex<HashSet<u64>>>;

fn locked(withdrawn: &Withdrawn) -> MutexGuard<'_, HashSet<u64>> {
    withdrawn.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the bus thread talks to.
pub struct Desk {
    service: AppHandle<Service>,
    open: Arc<AtomicUsize>,
    /// "Show in folder" windows are numbered from the top, dialogs by the bus from the bottom.
    shown: AtomicUsize,
    status: Arc<AtomicU8>,
    withdrawn: Withdrawn,
}

impl Desk {
    fn ticket(&self, number: u64) -> Ticket {
        self.open.fetch_add(1, Ordering::SeqCst);
        Ticket { number, open: self.open.clone(), service: self.service.clone() }
    }

    fn end(&self, status: u8) {
        self.status.store(status, Ordering::SeqCst);
        self.service.update_if(|_, tx| {
            tx.quit();
            false
        });
    }
}

impl Windows for Desk {
    fn started(&self, outcome: Result<(), String>) {
        if let Err(problem) = outcome {
            logging::error(&format!("scout --service: {problem}"));
            self.end(1);
        }
    }

    fn choose(&self, id: u64, request: ChooserRequest, reply: Reply) {
        let ticket = self.ticket(id);
        let withdrawn = self.withdrawn.clone();
        self.service.update_if(move |service, _| {
            if !locked(&withdrawn).contains(&id) {
                service.choose(request, reply, ticket);
            }
            false
        });
    }

    fn withdraw(&self, id: u64) {
        locked(&self.withdrawn).insert(id);
        let withdrawn = self.withdrawn.clone();
        self.service.update_if(move |service, _| {
            locked(&withdrawn).remove(&id);
            if let Some(window) = service.windows.get(&id) {
                window.update(Scout::cancel_dialog);
            }
            false
        });
    }

    fn show(&self, show: Show) {
        let number = u64::MAX - self.shown.fetch_add(1, Ordering::SeqCst) as u64;
        let ticket = self.ticket(number);
        self.service.update_if(move |service, _| service.show(show, ticket));
    }

    fn is_idle(&self) -> bool {
        self.open.load(Ordering::SeqCst) == 0 && launcher::running_count() == 0 && fileops::wait_for_all(Duration::ZERO)
    }

    fn quit(&self, status: u8) {
        self.end(status);
    }

    fn log(&self, level: Level, text: &str) {
        logging::write(level, text);
    }
}

impl Service {
    fn choose(&mut self, request: ChooserRequest, reply: Reply, ticket: Ticket) -> bool {
        let number = ticket.number;
        let parent = TransientParent::parse_foreign(&request.parent_window);
        let mut app = dialog_app(self.places.clone(), request, reply, Some(ticket));
        if let Some(parent) = parent {
            app = app.transient_for(parent).modal(true);
        }
        self.open(app, number, String::new())
    }

    fn show(&mut self, show: Show, ticket: Ticket) -> bool {
        let number = ticket.number;
        let Show { folder, items, properties, activation_token } = show;
        let start: PathBuf = items.first().cloned().unwrap_or(folder);
        let app = app_with(self.places.clone(), None, Some(ticket), move |s, tx| {
            s.start(Some(&start), tx);
            if items.len() > 1 {
                s.marks.add(items);
            }
            s.when_listed = properties.then_some("properties");
        });
        self.open(app, number, activation_token)
    }

    fn open(&mut self, app: App<Scout>, number: u64, activation_token: String) -> bool {
        let handle = app.handle();
        if let Some(dark) = self.dark {
            handle.update_if(move |s, tx| s.recolor(tx, |look| look.system_dark = Some(dark)));
        }
        self.windows.insert(number, handle);
        // Opening and closing GPU windows leaks about 5 MiB each time in the driver.
        let app = app.cpu_first(CpuFirst::Only);
        (self.open)(Opening { key: format!("window-{number}"), app, activation_token });
        false
    }

    /// For the windows there are and the ones to come.
    pub fn set_system_dark(&mut self, dark: bool) {
        self.dark = Some(dark);
        for window in self.windows.values() {
            window.update_if(move |s, tx| s.recolor(tx, |look| look.system_dark = Some(dark)));
        }
    }
}

/// The service without its bus: the app that owns the windows, what the bus talks to, and the exit
/// status once the app has ended.
pub fn app(places: Places, open: Opener) -> (App<Service>, Desk, Arc<AtomicU8>) {
    let spec = AppSpec::without_init("scout", (1.0, 1.0), |_: &Service, _| col());
    let app = spec.with_state(Service { places, open, windows: HashMap::new(), dark: None }).args([]).windowless();
    let app = diagnostics::watch(app);
    let status = Arc::new(AtomicU8::new(0));
    let desk = Desk {
        service: app.handle(),
        open: Arc::default(),
        shown: AtomicUsize::new(0),
        status: status.clone(),
        withdrawn: Withdrawn::default(),
    };
    (app, desk, status)
}

fn on_screen(opening: Opening) {
    let window = rune::open_window(WindowSpec::from_app(opening.key, opening.app));
    if !opening.activation_token.is_empty() {
        window.activate(opening.activation_token);
    }
}

/// Runs the service and returns the program's exit status.
pub fn run(places: Places) -> u8 {
    // Otherwise the process ends inside `try_run`, before the last answers are out.
    rune::orderly_exit();
    // Up to 14 calls to the portal, which may be waiting for this process, for settings scout has no use for.
    rune::leave_preferences_to_app();
    let (app, desk, status) = app(places, Box::new(on_screen));
    let service = app.handle();
    let _colors = watch_desktop({
        let service = service.clone();
        move |dark| {
            service.update_if(move |s: &mut Service, _| {
                s.set_system_dark(dark);
                false
            });
        }
    });
    let running = Arc::new(Mutex::new(None));
    let started = running.clone();
    // The names may only be ours once the loop runs and can open what is asked for.
    service.update_if(move |_, tx: &mut Tx| {
        match scout_service::start(desk, None, IDLE) {
            Ok(handle) => *started.lock().unwrap_or_else(PoisonError::into_inner) = Some(handle),
            Err(problem) => {
                logging::error(&format!("scout --service: {problem}"));
                tx.quit();
            }
        }
        false
    });
    let ended = app.try_run();
    let handle = running.lock().unwrap_or_else(PoisonError::into_inner).take();
    let never_started = handle.is_none();
    if let Some(handle) = handle {
        handle.stop();
    }
    wait_for_tasks();
    match ended {
        Ok(()) if never_started => 1,
        Ok(()) => status.load(Ordering::SeqCst),
        Err(e) => {
            logging::error(&format!("scout --service: the windows failed: {e}"));
            1
        }
    }
}
