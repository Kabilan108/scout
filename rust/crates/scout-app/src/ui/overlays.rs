//! The cards over the window, and what is behind them. Qt source: positionOverlays in mainwindow.cpp.

use rune::{Cx, El, PointerButton, PointerEvent, PointerPress, Tx, el};

use super::card::{self, Room};
use super::{failure, keysheet, tasks, whichkey};
use crate::overlays::Overlay;
use crate::window::Scout;

/// Bottom to top.
pub fn cards(s: &Scout, cx: &Cx<Scout>) -> Vec<El> {
    let room = Room::new(&s.look, cx.window_size());
    let mut cards = Vec::new();
    if let Some(shown) = &s.overlays.failure {
        cards.push(failure::card(&s.look, shown, room));
    }
    if s.overlays.open.is_some() {
        cards.push(scrim(s, room));
    }
    if s.keys.is_pending() {
        cards.push(
            el().key("pending-keys")
                .absolute(0.0, 0.0)
                .size(0.0, 0.0)
                .on_any_press(|s: &mut Scout, _: PointerButton, _: PointerEvent, tx: &mut Tx| s.cancel_pending_keys(tx)),
        );
    }
    if s.overlays.which_key {
        cards.push(whichkey::card(&s.look, &s.keys, room));
    }
    cards.extend(s.overlays.open.map(|overlay| match overlay {
        Overlay::Tasks => tasks::card(&s.look, &s.overlays.tasks, s.overlays.selected_task(), room),
        Overlay::KeyMap => keysheet::card(&s.look, &s.overlays.sheet, room),
    }));
    cards
}

fn scrim(s: &Scout, room: Room) -> El {
    card::scrim(&s.look)
        .key("scrim")
        .absolute(0.0, 0.0)
        .w(room.width)
        .h(room.bottom)
        .on_background_press(|s: &mut Scout, tx: &mut Tx| s.close_overlay(tx))
        .press_on_down()
        .on_secondary_press(|s: &mut Scout, _: PointerPress, tx: &mut Tx| s.close_overlay(tx))
}
