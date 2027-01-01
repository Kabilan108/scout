//! Running and finished file operations. Qt source: TasksView in overlays.cpp.

use rune::{Align, El, col, el, row, text};
use scout_core::entry::human_size;
use scout_core::fileops::TaskState;

use super::card::{self, Room};
use crate::look::{Look, color};
use crate::overlays::TaskRow;

const WIDEST: f32 = 640.0;
const HINT: &str = "j/k move · x cancel · c clear finished · Esc close";
/// Between the card's edge and a row's highlight.
const INSET: f32 = 6.0;
const STATE_WIDTH: f32 = 104.0;

pub fn card(look: &Look, tasks: &[TaskRow], selected: usize, room: Room) -> El {
    let p = look.palette();
    let line = card::row_height(look);
    let task_height = 2.0 * line + 4.0;
    let (header, footer) = (card::header_height(look), card::footer_height(look));
    let width = room.card_width().min(WIDEST);
    let wanted = header + tasks.len().max(1) as f32 * (task_height + 2.0) + 10.0 + footer;
    let height = wanted.min(room.card_height(24.0));

    let running = tasks.iter().filter(|t| t.state == TaskState::Running).count();
    let meta = if running > 0 { format!("{running} running") } else { String::new() };
    let mut list = col().w_full().h((height - header - footer).max(0.0)).px(INSET).gap(2.0).clip_y();
    if tasks.is_empty() {
        let note = |words, c| row().h(line).center_y().child(card::words(look, words, c).w_full().truncate());
        list = list
            .px(card::PADDING)
            .gap(0.0)
            .child(note("No tasks", p.text))
            .child(note("Copies, moves and deletes show their progress here", p.subtext));
    }
    let bottom = |i: usize| header + i as f32 * (task_height + 2.0) + task_height - 1.0;
    let fitting = tasks.iter().enumerate().take_while(|(i, _)| bottom(*i) <= height - footer);
    list = list.children(fitting.map(|(i, task)| {
        let row = task_row(look, task, i == selected, (width - 2.0 * card::PADDING).max(0.0));
        row.key(format!("task-{}", task.id.0)).h(task_height)
    }));
    card::frame(look)
        .key("tasks")
        .absolute(room.centered(width), room.top + 28.0)
        .size(width, height)
        .child(card::header(look, "Tasks", &meta, ""))
        .child(list)
        .child(card::footer(look, HINT))
}

fn task_row(look: &Look, task: &TaskRow, selected: bool, inner: f32) -> El {
    let p = look.palette();
    let line = card::row_height(look);
    let fraction = task.fraction.clamp(0.0, 1.0);
    let (state, state_color) = match task.state {
        TaskState::Running => (format!("{}%", (fraction * 100.0).round()), p.subtext),
        TaskState::Done => ("done".into(), p.green),
        TaskState::Failed => (crate::status::count(task.errors.len(), "error"), p.red),
        TaskState::Cancelled => ("cancelled".into(), p.yellow),
    };
    let mut detail = match task.state {
        TaskState::Failed => task.errors.first().cloned().unwrap_or_default(),
        _ => task.current.clone(),
    };
    if task.state == TaskState::Running && task.total_bytes > 0 {
        detail = format!("{} of {}  {detail}", human_size(task.done_bytes), human_size(task.total_bytes));
    }
    let title = text(task.title.as_str())
        .font(if selected { look.bold() } else { look.font() })
        .color(color(p.text))
        .w((inner - STATE_WIDTH - 6.0).max(0.0))
        .truncate_middle();
    let state = card::words(look, state, state_color).w(STATE_WIDTH).align(Align::End);
    let done = inner * fraction as f32;
    let bar = el()
        .w(inner)
        .h(3.0)
        .radius(1.5)
        .fill(color(if selected { p.overlay } else { p.surface }))
        .child(el().w(done).h(3.0).radius(1.5).fill(color(if task.state == TaskState::Failed { p.red } else { p.accent })));
    let task = col()
        .w_full()
        .px(card::PADDING - INSET)
        .radius(6.0)
        .child(row().h(line).center_y().justify_between().child(title).child(state))
        .child(bar.mt(1.0))
        .child(row().h(line).center_y().child(card::words(look, detail, p.subtext).w(inner).truncate_middle()));
    if selected { task.fill(color(p.surface)) } else { task }
}
