//! Presses keys in a window without a display and prints its state after each step, for `parity keys`, which compares it
//! with the Qt build. `keys STEPS.json [PATH]`; ../../../../tools/parity/README.md describes both ends.

use std::error::Error;
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rune::{Env, Key, KeyEvent, Mods, Runtime};
use scout_app::menu::Part;
use scout_app::overlays::Overlay;
use scout_app::preview::Shown;
use scout_app::prompt::Style;
use scout_app::ui::columns;
use scout_app::window::{Places, Scout, app};
use scout_core::keymap::parse_sequence;
use scout_core::{display_name, launcher};
use serde_json::{Value, json};

/// Pages move by the rows that fit, so the same number has to fit everywhere.
const ROWS: f32 = 20.0;
const WIDTH: f32 = 1200.0;
/// A folder watcher reports a change some time after it was made.
const STILL: Duration = Duration::from_millis(150);
const LIMIT: Duration = Duration::from_secs(20);

type Launched = Arc<Mutex<Vec<Vec<OsString>>>>;

fn main() -> Result<(), Box<dyn Error>> {
    let mut arguments = std::env::args_os().skip(1);
    let steps = arguments.next().ok_or("usage: keys STEPS.json [PATH]")?;
    let start = arguments.next().map(PathBuf::from);
    if !is_confined() {
        eprintln!("not confined: start this through `parity`");
        std::process::exit(2);
    }
    let steps: Vec<Value> = serde_json::from_slice(&std::fs::read(steps)?)?;
    launcher::prepare_process()?;
    let launched = record_launches();

    let app = app(Places::of_user(), start.as_deref());
    let mut player = Player {
        rt: app.headless_runtime((WIDTH, 600.0), Env { system_dark: true, scale: 1.0 }),
        launched,
        editors_folder: None,
        at: Instant::now(),
        closed: false,
    };
    player.rt.use_clipboard(&rune::clipboard::memory());
    player.rt.window_focus(true);
    player.frame();
    let look = &player.rt.state.look;
    let height = 2.0 * look.bar_height() + ROWS * look.row_height();
    player.rt.set_viewport((WIDTH, height), 1.0);
    player.print()?;
    for step in &steps {
        player.play(step)?;
        player.print()?;
    }
    player.close();
    Ok(())
}

/// This works on whatever files it is told to, so the folder above SCOUT_PARITY_ROOT must be out of reach.
fn is_confined() -> bool {
    let Some(root) = std::env::var_os("SCOUT_PARITY_ROOT") else { return false };
    let probe = Path::new(&root).join("../.confinement-probe");
    match OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(probe);
            false
        }
        Err(e) => e.kind() == ErrorKind::PermissionDenied,
    }
}

/// Only the fixture's own scripts run. A program that isn't there is left to fail.
fn record_launches() -> Launched {
    let launched = Launched::default();
    let (record, scout) = (launched.clone(), std::env::current_exe().ok());
    let bin = scout_core::commands::home_dir().join("bin");
    launcher::set_filter(move |launch| {
        let is_scout = scout.as_deref() == Some(Path::new(&launch.program));
        let program = if is_scout { "scout".into() } else { launch.program.clone() };
        let words = std::iter::once(program).chain(launch.arguments.iter().cloned()).collect();
        record.lock().unwrap().push(words);
        let missing = launcher::find_executable(&launch.program, std::env::var_os("PATH").as_deref()).is_none();
        launch.awaited && (Path::new(&launch.program).starts_with(&bin) || missing)
    });
    launched
}

struct Player {
    rt: Runtime<Scout>,
    launched: Launched,
    /// Of an editor that is done. The window removes it once it has read the names.
    editors_folder: Option<PathBuf>,
    at: Instant,
    closed: bool,
}

impl Player {
    fn frame(&mut self) {
        let passed = self.at.elapsed().as_secs_f64();
        self.at = Instant::now();
        // How long a message shows is not part of the comparison.
        self.rt.state.keep_message();
        self.rt.frame(passed.max(0.001));
    }

    /// What Rune does once a window has asked to be closed, or the window manager has.
    fn close(&mut self) {
        if !self.closed {
            self.closed = true;
            self.rt.update(|s, tx| s.on_close(tx));
        }
    }

    fn play(&mut self, step: &Value) -> Result<(), Box<dyn Error>> {
        if step["menu"] == true {
            let s = &self.rt.state;
            let row = s.current.cursor as f32 * s.look.row_height() - s.current.viewport.offset.get();
            let key = columns::key(scout_app::navigation::Slot::Current);
            let list = self.rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).ok_or("no list")?.rect;
            let (x, y) = (list[0] + list[2] / 2.0, list[1] + row + self.rt.state.look.row_height() / 2.0);
            self.rt.pointer_move(x, y);
            self.rt.secondary_down(x, y);
            self.rt.secondary_up(x, y);
            self.frame();
        }
        if let Some(lines) = step["editor"].as_array() {
            let editor = self.launched.lock().unwrap().last().cloned().ok_or("no editor is waiting")?;
            let [.., names, done] = editor.as_slice() else { return Err("no editor is waiting".into()) };
            let text: String = lines.iter().filter_map(Value::as_str).map(|line| format!("{line}\n")).collect();
            std::fs::write(names, text)?;
            std::fs::write(done, "0")?;
            self.editors_folder = Path::new(names).parent().map(Path::to_owned);
        }
        for token in parse_sequence(step["keys"].as_str().unwrap_or_default()) {
            if self.closed {
                return Err("a key after the window closed".into());
            }
            self.rt.key(event(&token).ok_or_else(|| format!("unknown key {token}"))?);
            self.frame();
            if self.rt.state.closing.is_some() {
                self.close();
            }
        }
        Ok(())
    }

    /// Prints the state once nothing is running and it has held for a while.
    fn print(&mut self) -> Result<(), Box<dyn Error>> {
        let (begun, mut still) = (Instant::now(), Instant::now());
        let mut last = self.state();
        while still.elapsed() < STILL {
            std::thread::sleep(Duration::from_millis(5));
            self.frame();
            let now = self.state();
            let unread = self.editors_folder.as_ref().is_some_and(|folder| folder.exists());
            let busy = self.rt.state.busy_with().or(unread.then_some("the names from the editor")).filter(|_| !self.closed);
            if now != last || busy.is_some() {
                still = Instant::now();
                last = now;
            }
            if begun.elapsed() > LIMIT {
                return Err(format!("the window never settled: {}", busy.unwrap_or("its state keeps changing")).into());
            }
        }
        println!("{last}");
        Ok(())
    }

    fn state(&self) -> Value {
        let s = &self.rt.state;
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let prompt = s.prompt.as_ref();
        let typed = prompt.filter(|p| p.style() != Style::Confirm);
        let failure = s.overlays.failure.as_ref().map(|f| [vec![f.title.clone(), f.meta.clone()], f.lines.clone()].concat());
        let status = s.status_left().into_iter().chain(s.status_right().into_iter().map(|(text, _)| text));
        let launched = self.launched.lock().unwrap();
        let launched = launched.iter().map(|words| words.iter().map(|w| w.to_string_lossy()).collect());
        let points = s.look.zoom.points();
        let row = s.look.row_height();
        let first_row = (s.current.viewport.offset.get() / row + 0.01) as usize + 1;
        json!({
            "folder": text(&s.current.path),
            "cursor": s.current.at_cursor().map(|e| display_name(&e.name)),
            "marks": s.marks.paths().iter().map(|p| text(p)).collect::<Vec<_>>(),
            "tabs": s.tab_folders().iter().map(|p| text(p)).collect::<Vec<_>>(),
            "active_tab": s.tabs.active(),
            "mode": self.mode(),
            "focus": self.focus(),
            "title": self.rt.window_title(),
            "header": [text(&s.current.path), s.current.at_cursor().map(|e| display_name(&e.name)).unwrap_or_default()],
            "prompt": typed.map(|p| p.text()),
            "picker": self.picker(),
            "search": {
                "text": Some(s.search.shown.pattern()).filter(|t| !t.is_empty()),
                "match": prompt.and_then(|p| p.info.as_ref()).map(|i| i.text.clone()),
            },
            "preview": self.preview(),
            "properties": s.shelf.is_open(),
            "text_size": if points.fract() == 0.0 { json!(points as i64) } else { json!(points) },
            "failure": failure,
            "message": s.message.as_ref().map_or("", |m| m.text.as_str()),
            "status": status.collect::<Vec<_>>(),
            "names": s.current.rows().map(|e| display_name(&e.name)).collect::<Vec<_>>(),
            "first_row": (!s.current.is_empty()).then_some(first_row),
            "undo_depth": s.undo_stack.len(),
            "launched": launched.collect::<Vec<Vec<_>>>(),
        })
    }

    fn mode(&self) -> String {
        let s = &self.rt.state;
        if self.closed {
            return "closed".into();
        }
        if s.menu.open.is_some() {
            return "menu".into();
        }
        if let Some(prompt) = &s.prompt {
            return match prompt.style() {
                Style::Confirm => "confirm".into(),
                Style::Bar => format!("prompt {}", prompt.label()),
                // Three cards share this style.
                Style::Palette => match prompt.placeholder() {
                    "Search applications" => "open-with".into(),
                    _ if s.is_finding() => "find".into(),
                    _ => "palette".into(),
                },
            };
        }
        match s.overlays.open {
            Some(Overlay::Tasks) => "tasks",
            Some(Overlay::KeyMap) => "keymap",
            None if s.overlays.failure.is_some() => "failure",
            None if s.is_visual() => "visual",
            None => "normal",
        }
        .into()
    }

    /// As drawn: what the text field says, not what the state wants.
    fn focus(&self) -> &'static str {
        let s = &self.rt.state;
        let field = self.rt.presented_focus_key();
        match () {
            () if self.closed => "nowhere",
            () if s.menu.open.is_some() => "menu",
            () if s.prompt.as_ref().is_some_and(|p| p.style() == Style::Confirm) => "prompt",
            () if field.is_some() => "prompt",
            () => "list",
        }
    }

    fn picker(&self) -> Value {
        let s = &self.rt.state;
        if let Some(open) = &s.menu.open {
            let list = open.list(if open.submenu { Part::Apps } else { Part::Main });
            let selected = list.selected.and_then(|i| list.rows.get(i)).map(|row| row.label.clone());
            return json!({"selected": selected, "items": list.rows.iter().filter(|row| row.does.is_some()).count()});
        }
        let Some(prompt) = s.prompt.as_ref().filter(|p| p.style() != Style::Bar) else { return Value::Null };
        let selected = prompt.picker.selected().filter(|_| prompt.style() != Style::Confirm).map(|item| item.text.clone());
        json!({"selected": selected, "items": prompt.picker.items().len()})
    }

    fn preview(&self) -> Value {
        let s = &self.rt.state;
        let nothing = json!({
            "shown": s.show_preview && !self.closed, "kind": null, "name": null, "page": null, "pages": null, "line": null, "text": null,
        });
        if !s.show_preview || self.closed {
            return nothing;
        }
        let mut out = nothing;
        let mut top = None;
        out["kind"] = match &s.preview.shown {
            Shown::Nothing => "none".into(),
            Shown::Folder => {
                let row = (s.inside.viewport.offset.get() / s.look.row_height() + 0.01) as usize;
                top = s.inside.entry(row).map(|e| (row, display_name(&e.name)));
                "folder".into()
            }
            Shown::Text(text) => {
                let line = text.first_line(&s.look);
                top = text.lines.get(line).map(|words| (line, words.clone()));
                "text".into()
            }
            Shown::Image(_) => "image".into(),
            Shown::Info { .. } => "info".into(),
            Shown::Waiting { words, .. } => format!("waiting: {words}").into(),
        };
        if !matches!(s.preview.shown, Shown::Nothing) {
            out["name"] = display_name(&s.preview.entry.name).into();
        }
        if let Some((line, text)) = top {
            out["line"] = (line + 1).into();
            out["text"] = text.into();
        }
        if let Some(pdf) = s.preview.pdf() {
            out["page"] = pdf.page.into();
            out["pages"] = pdf.pages.into();
        }
        out
    }
}

/// The reverse of `input::token`.
fn event(token: &str) -> Option<KeyEvent> {
    let mut chars = token.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return Some(KeyEvent { key: Key::Text(c.into()), mods: Mods { shift: c.is_uppercase(), ..Mods::NONE } });
    }
    let mut name = token.strip_prefix('<')?.strip_suffix('>')?;
    let mut mods = Mods::NONE;
    while name.len() > 2 && name.as_bytes()[1] == b'-' {
        match name.as_bytes()[0] {
            b'C' => (mods.ctrl, mods.cmd) = (true, true),
            b'A' => mods.alt = true,
            _ => mods.shift = true,
        }
        name = &name[2..];
    }
    let mut chars = name.chars();
    let key = match (name, chars.next(), chars.next()) {
        (_, Some(c), None) if mods.ctrl => Key::Command(c),
        (_, Some(c), None) => Key::Text(c.into()),
        ("CR", ..) => Key::Enter,
        ("Esc", ..) => Key::Escape,
        ("Space", ..) if mods.ctrl => Key::Command(' '),
        ("Space", ..) => Key::Text(" ".into()),
        ("Tab", ..) => Key::Tab,
        ("BS", ..) => Key::Backspace,
        ("Del", ..) => Key::Delete,
        ("Up", ..) => Key::Up,
        ("Down", ..) => Key::Down,
        ("Left", ..) => Key::Left,
        ("Right", ..) => Key::Right,
        ("Home", ..) => Key::Home,
        ("End", ..) => Key::End,
        ("PageUp", ..) => Key::PageUp,
        ("PageDown", ..) => Key::PageDown,
        ("Insert", ..) => Key::Insert,
        ("F2", ..) => Key::Function(2),
        _ => return None,
    };
    Some(KeyEvent { key, mods })
}
