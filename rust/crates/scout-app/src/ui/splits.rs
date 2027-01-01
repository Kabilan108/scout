//! The two lines between the columns, which can be dragged. Qt source: m_splitter in mainwindow.cpp.

use rune::{Cursor, Drag, El, Phase, Tx, el};

use crate::window::Scout;

/// No column gets narrower by dragging.
const NARROWEST: f32 = 50.0;
const LINE: f32 = 1.0;
/// How far beside a line it can be grabbed.
const BESIDE: f32 = 2.0;

/// How the columns share the window's width, whatever that is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Splits([f32; 3]);

impl Default for Splits {
    fn default() -> Self {
        Self([0.14, 0.36, 0.5])
    }
}

impl Splits {
    /// Where the lines are. Without a preview the other two share its width, and the second line is the window's edge.
    pub fn lines(&self, window: f32, preview: bool) -> [f32; 2] {
        let [parent, current, inside] = self.0;
        if preview {
            let all = parent + current + inside;
            [(window * parent / all).round(), (window * (parent + current) / all).round()]
        } else {
            [(window * parent / (parent + current)).round(), window]
        }
    }

    /// Moves a line, which pushes the other one along.
    fn drag(&mut self, line: usize, to: f32, window: f32, preview: bool) {
        let [mut first, mut second] = self.lines(window, preview);
        let apart = NARROWEST + LINE;
        let last = if preview { window - apart } else { window };
        if last < NARROWEST + apart {
            return;
        }
        if line == 0 {
            first = to.clamp(NARROWEST, last - apart);
            second = second.max(first + apart);
        } else {
            second = to.clamp(NARROWEST + apart, last);
            first = first.min(second - apart);
        }
        self.0 = if preview {
            [first / window, (second - first) / window, (window - second) / window]
        } else {
            let both = self.0[0] + self.0[1];
            [both * first / window, both * (window - first) / window, self.0[2]]
        };
    }
}

/// What takes the pointer over each line. Goes on top of the columns.
pub fn handles(s: &Scout, window: f32, preview: bool) -> impl Iterator<Item = El> + use<> {
    let lines = s.splits.lines(window, preview);
    let shown = if preview { 2 } else { 1 };
    lines.into_iter().take(shown).enumerate().map(move |(line, at)| {
        el().key(["first-line", "second-line"][line])
            .absolute(at - BESIDE, 0.0)
            .w(2.0 * BESIDE + LINE)
            .h_full()
            .cursor(Cursor::ResizeColumn)
            .on_drag(move |s: &mut Scout, drag: &mut Drag, tx: &mut Tx| {
                tx.instant();
                if drag.phase == Phase::Down {
                    drag.data = s.splits.lines(window, preview)[line];
                } else {
                    s.splits.drag(line, drag.data + drag.dx, window, preview);
                }
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Qt measures the same, give or take a pixel after a drag and a resize.
    #[test]
    fn lines_are_where_qt_puts_them() {
        let mut splits = Splits::default();
        for (window, lines) in [(1280.0, [179.0, 640.0]), (1920.0, [269.0, 960.0]), (700.0, [98.0, 350.0])] {
            assert_eq!(splits.lines(window, true), lines);
        }
        assert_eq!(splits.lines(1280.0, false)[0], 358.0);
        let mut drag = |line, to| {
            splits.drag(line, to, 1280.0, true);
            splits.lines(1280.0, true)
        };
        assert_eq!(drag(0, 298.0), [298.0, 640.0]);
        assert_eq!(drag(0, 2.0), [50.0, 640.0]);
        assert_eq!(drag(1, 1275.0), [50.0, 1229.0]);
        assert_eq!(drag(1, 5.0), [50.0, 101.0]);
        assert_eq!(drag(0, 300.0), [300.0, 351.0]);
        assert_eq!(drag(1, 5.0), [50.0, 101.0]);
        assert_eq!(splits.lines(1920.0, true), [75.0, 152.0]);
        splits.drag(0, 640.0, 1280.0, false);
        assert_eq!(splits.lines(1280.0, false)[0], 640.0);
    }
}
