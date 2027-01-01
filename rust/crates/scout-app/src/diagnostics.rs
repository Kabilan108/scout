//! What `set diagnostics true` records of Rune and of this program's start. The records are in `scout_core::diagnostics`.

use std::time::{Duration, Instant};

use rune::{App, Cx, DeviceType, Diagnostic, DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem, RendererKind};
use scout_core::config;
use scout_core::diagnostics::{self, Mode, Renderer, STALL, Wait, WindowKind};
use scout_core::entry::{EntryKind, FileEntry};

use crate::window::{Places, Scout};

/// Starts recording if scout.conf asks for it. Call it before the first window is made.
pub fn begin(places: &Places, mode: Mode) {
    let text = places.config.as_deref().and_then(|path| config::read(path).ok()).unwrap_or_default();
    let folder = diagnostics::default_folder();
    if config::wants_diagnostics(&text) {
        diagnostics::start(&folder, mode);
        if diagnostics::is_on() {
            listen();
        }
    } else if folder.symlink_metadata().is_ok() {
        // What was recorded before gets no older than it may. Another scout does it if this thread can't start.
        let _ = rune::task::spawn("prune-diagnostics", move || diagnostics::prune(&folder));
    }
}

/// What the UI thread can be busy with. Rune's message names it, along with things that have no place in the records.
const PHASES: [&str; 8] = ["turn", "view", "poll", "handler", "update", "layout", "paint", "present"];

fn phase(message: &str) -> &'static str {
    let named = message.split("in phase ").nth(1).unwrap_or_default();
    let word = named.split(|c: char| !c.is_ascii_lowercase()).next();
    PHASES.into_iter().find(|phase| Some(*phase) == word).unwrap_or("unknown")
}

fn listen() {
    // Rune reports both from the same thread, one after the other.
    let stalled = std::sync::Mutex::new(None::<(Instant, &'static str)>);
    rune::on_diagnostic(move |report: &Diagnostic| {
        let Ok(mut stalled) = stalled.lock() else { return };
        match report.code() {
            DiagnosticCode::UiStalled => {
                let phase = phase(report.message());
                *stalled = Some((Instant::now(), phase));
                diagnostics::stall_began(phase);
            }
            DiagnosticCode::UiResumed => {
                if let Some((reported, phase)) = stalled.take() {
                    diagnostics::stall_ended(phase, STALL + reported.elapsed());
                }
            }
            DiagnosticCode::CommitOverBudget => {}
            code => {
                let draws = matches!(
                    report.subsystem(),
                    DiagnosticSubsystem::Gpu | DiagnosticSubsystem::Surface | DiagnosticSubsystem::Shader
                );
                if draws || report.severity() != DiagnosticSeverity::Degraded {
                    diagnostics::drawing_problem(code.as_str(), report.severity().as_str());
                }
            }
        }
    });
}

/// What draws the window now. Rune builds the view again whenever that changes.
pub(crate) fn renderer(cx: &Cx<Scout>) -> Renderer {
    match (cx.renderer_kind(), cx.gpu_adapter_info().map(|adapter| adapter.device_type)) {
        (RendererKind::Cpu, _) => Renderer::Processor,
        (RendererKind::Gpu, Some(DeviceType::Cpu)) => Renderer::SoftwareGpu,
        (RendererKind::Gpu, _) => Renderer::Gpu,
        _ => Renderer::Unknown,
    }
}

/// Notes what draws the window, if anything is recorded at all.
pub(crate) fn observe(app: App<Scout>, kind: WindowKind) -> App<Scout> {
    match diagnostics::window(kind) {
        Some(mut window) => app.on_frame_drawn(move |runtime| window.drew(runtime.state.drawn_by.get())),
        None => app,
    }
}

/// Has Rune watch the thread that all windows of the process share. Its watcher sleeps while that thread has nothing to do.
pub(crate) fn watch<S: 'static>(app: App<S>) -> App<S> {
    app.stall_watchdog(if diagnostics::is_on() { STALL } else { Duration::ZERO })
}

/// The group a file's preview is counted in.
pub(crate) fn preview_of(entry: &FileEntry) -> Wait {
    match EntryKind::of(entry) {
        EntryKind::Directory => Wait::Folder,
        EntryKind::Image => Wait::Image,
        EntryKind::Video => Wait::Video,
        EntryKind::Archive => Wait::Archive,
        EntryKind::Document => Wait::Document,
        EntryKind::Code => Wait::Code,
        EntryKind::File | EntryKind::Executable | EntryKind::Audio | EntryKind::Symlink | EntryKind::Broken => Wait::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_words_of_rune_are_taken_from_its_messages() {
        let stalled = "UI thread ThreadId(1) stalled in phase layout (window \"main\") for 120 ms (threshold 100 ms)";
        assert_eq!(phase(stalled), "layout");
        assert_eq!(phase("UI thread ThreadId(1) resumed after 340 ms stall in phase present"), "present");
        assert_eq!(phase("stalled in phase /home/you/secret"), "unknown");
        assert_eq!(phase("something else"), "unknown");
    }
}
