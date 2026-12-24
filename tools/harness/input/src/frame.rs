//! Comparing two pictures of the screen.

/// A picture. The first three bytes of a pixel are its color; a fourth is ignored.
#[derive(Clone, Default)]
pub struct Frame {
    pub width: usize,
    pub pixel_bytes: usize,
    pub stride: usize,
    pub pixels: Vec<u8>,
}

/// Where two frames differ.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

impl Area {
    /// A text cursor blinks for as long as a prompt is open, and says nothing about a key.
    pub fn is_text_cursor(self) -> bool {
        self.width <= 3 && self.height <= 48
    }
}

impl Frame {
    /// The smallest rectangle around every pixel that differs. Frames of different sizes differ everywhere.
    pub fn difference(&self, other: &Frame) -> Option<Area> {
        let shape = |f: &Frame| (f.width, f.pixel_bytes, f.stride, f.pixels.len());
        if shape(self) != shape(other) {
            let height = self.pixels.len().checked_div(self.stride).unwrap_or(0);
            return Some(Area { x: 0, y: 0, width: self.width.max(4), height });
        }
        if self.stride == 0 || self.pixels == other.pixels {
            return None;
        }
        let (mut left, mut right, mut top, mut bottom) = (usize::MAX, 0, usize::MAX, 0);
        for (y, (a, b)) in self.pixels.chunks(self.stride).zip(other.pixels.chunks(self.stride)).enumerate() {
            if a == b {
                continue;
            }
            let color = |x: &usize| x * self.pixel_bytes..x * self.pixel_bytes + 3;
            let differs = |x: &usize| a[color(x)] != b[color(x)];
            if let (Some(first), Some(last)) = ((0..self.width).find(differs), (0..self.width).rev().find(differs)) {
                (left, right) = (left.min(first), right.max(last));
                (top, bottom) = (top.min(y), y);
            }
        }
        (top != usize::MAX).then(|| Area { x: left, y: top, width: right - left + 1, height: bottom - top + 1 })
    }

    /// Whether something other than a text cursor differs.
    pub fn changed_from(&self, other: &Frame) -> Option<Area> {
        self.difference(other).filter(|area| !area.is_text_cursor())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> Frame {
        Frame { width: 100, pixel_bytes: 4, stride: 400, pixels: vec![10; 400 * 80] }
    }

    fn paint(frame: &mut Frame, area: Area, value: u8) {
        for y in area.y..area.y + area.height {
            let start = y * frame.stride + area.x * frame.pixel_bytes;
            frame.pixels[start..start + area.width * frame.pixel_bytes].fill(value);
        }
    }

    #[test]
    fn differences_have_a_place() {
        let area = Area { x: 7, y: 9, width: 20, height: 30 };
        let mut after = frame();
        assert_eq!(after.difference(&frame()), None);
        paint(&mut after, area, 99);
        assert_eq!(after.difference(&frame()), Some(area));
        assert_eq!(after.changed_from(&frame()), Some(area));
        assert!(Frame::default().changed_from(&frame()).is_some());
    }

    #[test]
    fn pixels_may_have_three_bytes() {
        let before = Frame { width: 100, pixel_bytes: 3, stride: 304, pixels: vec![10; 304 * 80] };
        let area = Area { x: 93, y: 9, width: 7, height: 3 };
        let mut after = before.clone();
        paint(&mut after, area, 99);
        assert_eq!(after.difference(&before), Some(area));
    }

    #[test]
    fn a_blinking_text_cursor_is_not_a_change() {
        let mut after = frame();
        paint(&mut after, Area { x: 50, y: 10, width: 2, height: 20 }, 99);
        assert!(after.difference(&frame()).is_some());
        assert_eq!(after.changed_from(&frame()), None);
        // A cursor that moved covers both places.
        paint(&mut after, Area { x: 58, y: 10, width: 2, height: 20 }, 99);
        assert!(after.changed_from(&frame()).is_some());
    }

    #[test]
    fn the_unused_byte_is_ignored() {
        let mut after = frame();
        after.pixels[3] = 77;
        assert_eq!(after.difference(&frame()), None);
    }
}
