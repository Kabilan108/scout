//! Scales pictures down as their rows arrive.

use std::sync::{Arc, LazyLock};

use crate::Frame;
use crate::images::{blank, contained, fill_opaque};

/// Averages rows into a picture that fits a square, in linear light and weighted by alpha. Holds the result and
/// two of its rows, never the source.
pub struct Shrinker {
    from: (u32, u32),
    to: (u32, u32),
    taken: u32,
    /// For each source column, the column it falls in and how much of it does; the rest is the next column's.
    columns: Vec<(u32, f32)>,
    line: Vec<[f32; 4]>,
    current: Vec<[f32; 4]>,
    /// Handed over as it is, so that the picture never exists twice.
    rgba: Arc<[u8]>,
    written: usize,
    /// No row had an alpha channel.
    opaque: bool,
}

static LINEAR: LazyLock<[f32; 256]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let c = i as f32 / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    })
});
/// [`LINEAR`] weighted by a full alpha.
static LINEAR_OPAQUE: LazyLock<[f32; 256]> = LazyLock::new(|| LINEAR.map(|c| c * 255.0));
static ENCODED: LazyLock<Vec<u8>> = LazyLock::new(|| {
    let encode = |c: f32| if c <= 0.003_130_8 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    (0..=65_535).map(|i| (encode(i as f32 / 65_535.0) * 255.0).round() as u8).collect()
});

/// Where the `at`th of `from` steps falls among `to`: the step, the share in it, and whether it ends there.
fn place(at: u32, from: u32, to: u32) -> (u32, f32, bool) {
    let start = u64::from(at) * u64::from(to);
    let step = start / u64::from(from);
    let border = (step + 1) * u64::from(from);
    let ends = start + u64::from(to) >= border;
    let share = if ends { (border - start) as f32 / to as f32 } else { 1.0 };
    (step as u32, share, ends)
}

impl Shrinker {
    /// `None` for a picture without pixels.
    pub fn new(width: u32, height: u32, side: u32) -> Option<Self> {
        if width == 0 || height == 0 || side == 0 {
            return None;
        }
        let to = contained(width, height, side);
        let columns = (0..width).map(|x| place(x, width, to.0)).map(|(column, share, _)| (column, share)).collect();
        // One more column takes what rounding leaves of the last.
        let row = vec![[0.0; 4]; to.0 as usize + 1];
        let (line, current) = (row.clone(), row);
        let rgba = blank(to.0, to.1);
        Some(Self { from: (width, height), to, taken: 0, columns, line, current, rgba, written: 0, opaque: true })
    }

    /// Takes the next row, as RGBA. Rows past the last are ignored.
    pub fn push(&mut self, row: &[u8]) {
        self.opaque = false;
        if self.from == self.to {
            self.write_row(|to| to.copy_from_slice(row));
            return;
        }
        let linear = &*LINEAR;
        self.average(row.as_chunks::<4>().0, |&[r, g, b, a]| {
            let alpha = f32::from(a);
            [linear[usize::from(r)] * alpha, linear[usize::from(g)] * alpha, linear[usize::from(b)] * alpha, alpha]
        });
    }

    /// As [`Self::push`], for a row of RGB.
    pub fn push_opaque(&mut self, row: &[u8]) {
        if self.from == self.to {
            self.write_row(|to| fill_opaque(to, row));
            return;
        }
        let linear = &*LINEAR_OPAQUE;
        self.average(row.as_chunks::<3>().0, |&[r, g, b]| {
            [linear[usize::from(r)], linear[usize::from(g)], linear[usize::from(b)], 255.0]
        });
    }

    #[inline(always)]
    fn average<P>(&mut self, row: &[P], weighted: impl Fn(&P) -> [f32; 4]) {
        if self.taken == self.from.1 {
            return;
        }
        // Summed up here and not in `line`, where each pixel would wait for the one before it to be written.
        let (mut at, mut sum) = (0, [0.0; 4]);
        for (pixel, &(column, share)) in row.iter().zip(&self.columns) {
            let color = weighted(pixel);
            let column = column as usize;
            if column != at {
                self.line[at] = sum;
                (at, sum) = (column, [0.0; 4]);
            }
            add(&mut sum, color, share);
            if share < 1.0 {
                self.line[at] = sum;
                (at, sum) = (at + 1, color.map(|c| c * (1.0 - share)));
            }
        }
        self.line[at] = sum;
        let (_, share, ends) = place(self.taken, self.from.1, self.to.1);
        for (sum, &color) in self.current.iter_mut().zip(&self.line) {
            add(sum, color, share);
        }
        if !ends {
            self.taken += 1;
            return;
        }
        let current = std::mem::take(&mut self.current);
        let (whole, opaque) = (self.whole(), self.opaque);
        self.write_row(|to| encode(to, &current, whole, opaque));
        self.current = current;
        for (sum, &color) in self.current.iter_mut().zip(&self.line) {
            *sum = color.map(|c| c * (1.0 - share));
        }
    }

    /// The source pixels in one of the result's.
    fn whole(&self) -> f64 {
        f64::from(self.from.0) / f64::from(self.to.0) * f64::from(self.from.1) / f64::from(self.to.1)
    }

    /// Counts a row taken, and has the result's next one written.
    fn write_row(&mut self, write: impl FnOnce(&mut [u8])) {
        if self.taken == self.from.1 {
            return;
        }
        self.taken += 1;
        let start = self.written * self.to.0 as usize * 4;
        // Nothing else has the pixels before they are finished.
        if let Some(row) = Arc::get_mut(&mut self.rgba).and_then(|rgba| rgba.get_mut(start..start + self.to.0 as usize * 4)) {
            write(row);
            self.written += 1;
        }
    }

    /// The picture. `None` when rows are missing.
    pub fn finish(self) -> Option<Frame> {
        let (width, height) = self.to;
        (self.taken == self.from.1 && self.written == height as usize).then_some(Frame {
            rgba: self.rgba,
            width,
            height,
            delay_ms: 0,
        })
    }
}

/// Averaged sums as pixels.
fn encode(row: &mut [u8], sums: &[[f32; 4]], whole: f64, opaque: bool) {
    let encoded = &*ENCODED;
    for (to, sum) in row.as_chunks_mut::<4>().0.iter_mut().zip(sums) {
        let alpha = sum[3];
        let shown = if opaque { 255 } else { (f64::from(alpha) / whole + 0.5) as u8 };
        let [r, g, b, _] = sum.map(|c| (c / alpha).min(1.0) * 65_535.0);
        let color = |c: f32| if shown > 0 { encoded[usize::from(c as u16)] } else { 0 };
        *to = [color(r), color(g), color(b), shown];
    }
}

fn add(sum: &mut [f32; 4], color: [f32; 4], share: f32) {
    for (total, c) in sum.iter_mut().zip(color) {
        *total += c * share;
    }
}
