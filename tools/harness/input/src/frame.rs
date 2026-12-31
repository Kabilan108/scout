//! Comparing two pictures of the screen.

/// A picture. The first three bytes of a pixel are its color; a fourth is ignored.
#[derive(Clone, Default)]
pub struct Frame {
    pub width: usize,
    pub pixel_bytes: usize,
    pub stride: usize,
    /// Whether a pixel starts with red, and not with blue.
    pub red_first: bool,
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

    /// How many pixels of `area` are `wanted`, a function of where a pixel starts and its red, green and blue.
    fn count(&self, area: Area, mut wanted: impl FnMut(usize, [u8; 3]) -> bool) -> usize {
        let height = self.pixels.len().checked_div(self.stride).unwrap_or(0);
        let mut count = 0;
        for y in area.y..(area.y + area.height).min(height) {
            for x in area.x..(area.x + area.width).min(self.width) {
                let at = y * self.stride + x * self.pixel_bytes;
                let (a, g, b) = (self.pixels[at], self.pixels[at + 1], self.pixels[at + 2]);
                let color = if self.red_first { [a, g, b] } else { [b, g, a] };
                count += usize::from(wanted(at, color));
            }
        }
        count
    }

    /// How many pixels of `area` differ from `other` by more than `tolerance` in some channel.
    /// Frames of different sizes differ everywhere.
    pub fn differing(&self, other: &Frame, area: Area, tolerance: u8) -> usize {
        if (self.width, self.pixel_bytes, self.stride, self.pixels.len())
            != (other.width, other.pixel_bytes, other.stride, other.pixels.len())
        {
            return area.width * area.height;
        }
        self.count(area, |at, _| (at..at + 3).any(|i| self.pixels[i].abs_diff(other.pixels[i]) > tolerance))
    }

    /// How many pixels of `area` have `color`, give or take `tolerance` in each channel.
    pub fn colored(&self, color: [u8; 3], area: Area, tolerance: u8) -> usize {
        self.count(area, |_, c| c.iter().zip(color).all(|(a, b)| a.abs_diff(b) <= tolerance))
    }

    /// The middle line of the longest run of lines that have only `color`, give or take `tolerance` in each channel.
    pub fn band(&self, color: [u8; 3], tolerance: u8) -> Option<usize> {
        let height = self.pixels.len().checked_div(self.stride).unwrap_or(0);
        let (mut best, mut run) = (0..0, 0..0);
        for y in 0..height {
            let line = Area { x: 0, y, width: self.width, height: 1 };
            if self.colored(color, line, tolerance) < self.width {
                run = y + 1..y + 1;
            } else {
                run.end = y + 1;
                if run.len() > best.len() {
                    best = run.clone();
                }
            }
        }
        (best.len() >= 8).then_some((best.start + best.end) / 2)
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
        Frame { width: 100, pixel_bytes: 4, stride: 400, red_first: false, pixels: vec![10; 400 * 80] }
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
        let before = Frame { width: 100, pixel_bytes: 3, stride: 304, red_first: false, pixels: vec![10; 304 * 80] };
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
    fn pixels_are_counted_within_an_area() {
        let all = Area { x: 0, y: 0, width: 100, height: 80 };
        let mut after = frame();
        paint(&mut after, Area { x: 10, y: 10, width: 5, height: 4 }, 30);
        assert_eq!(after.differing(&frame(), all, 19), 20);
        assert_eq!(after.differing(&frame(), all, 20), 0);
        assert_eq!(after.differing(&frame(), Area { x: 0, y: 0, width: 12, height: 80 }, 0), 8);
        assert_eq!(after.differing(&Frame::default(), all, 255), 8000);
        after.pixels[0..3].copy_from_slice(&[3, 2, 1]);
        assert_eq!(after.colored([1, 2, 3], all, 0), 1);
        after.red_first = true;
        assert_eq!((after.colored([1, 2, 3], all, 0), after.colored([3, 2, 1], all, 0)), (0, 1));
    }

    #[test]
    fn a_band_is_a_run_of_whole_lines() {
        let mut after = frame();
        assert_eq!(after.band([99; 3], 0), None);
        paint(&mut after, Area { x: 0, y: 10, width: 100, height: 7 }, 99);
        paint(&mut after, Area { x: 0, y: 30, width: 99, height: 20 }, 99);
        assert_eq!(after.band([99; 3], 0), None);
        paint(&mut after, Area { x: 0, y: 50, width: 100, height: 20 }, 99);
        assert_eq!(after.band([98; 3], 1), Some(60));
    }

    #[test]
    fn the_unused_byte_is_ignored() {
        let mut after = frame();
        after.pixels[3] = 77;
        assert_eq!(after.difference(&frame()), None);
    }
}
