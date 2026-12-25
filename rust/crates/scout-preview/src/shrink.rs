//! Scales pictures down as their rows arrive.

use std::sync::LazyLock;

use crate::images::contained;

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
    rgba: Vec<u8>,
}

static LINEAR: LazyLock<[f32; 256]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let c = i as f32 / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    })
});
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
        let rgba = Vec::with_capacity(to.0 as usize * to.1 as usize * 4);
        Some(Self { from: (width, height), to, taken: 0, columns, line: row.clone(), current: row, rgba })
    }

    /// Takes the next row, as RGBA. Rows past the last are ignored.
    pub fn push(&mut self, row: &[u8]) {
        if self.taken == self.from.1 {
            return;
        }
        if self.from == self.to {
            self.taken += 1;
            self.rgba.extend_from_slice(row);
            return;
        }
        let linear = &*LINEAR;
        self.line.fill([0.0; 4]);
        for (&[r, g, b, a], &(column, share)) in row.as_chunks::<4>().0.iter().zip(&self.columns) {
            let alpha = f32::from(a);
            let color = [linear[usize::from(r)] * alpha, linear[usize::from(g)] * alpha, linear[usize::from(b)] * alpha, alpha];
            let column = column as usize;
            add(&mut self.line[column], color, share);
            if share < 1.0 {
                add(&mut self.line[column + 1], color, 1.0 - share);
            }
        }
        let (_, share, ends) = place(self.taken, self.from.1, self.to.1);
        self.taken += 1;
        for (sum, &color) in self.current.iter_mut().zip(&self.line) {
            add(sum, color, share);
        }
        if ends {
            self.write_row();
            for (sum, &color) in self.current.iter_mut().zip(&self.line) {
                *sum = color.map(|c| c * (1.0 - share));
            }
        }
    }

    fn write_row(&mut self) {
        let encoded = &*ENCODED;
        let whole = f64::from(self.from.0) / f64::from(self.to.0) * f64::from(self.from.1) / f64::from(self.to.1);
        for &[r, g, b, alpha] in &self.current[..self.to.0 as usize] {
            let shown = (f64::from(alpha) / whole).round() as u8;
            let color = |c: f32| if shown > 0 { encoded[((c / alpha).min(1.0) * 65_535.0) as usize] } else { 0 };
            self.rgba.extend([color(r), color(g), color(b), shown]);
        }
    }

    /// The width, height and RGBA pixels. `None` when rows are missing.
    pub fn finish(self) -> Option<(u32, u32, Vec<u8>)> {
        let (width, height) = self.to;
        (self.taken == self.from.1 && self.rgba.len() == width as usize * height as usize * 4)
            .then_some((width, height, self.rgba))
    }
}

fn add(sum: &mut [f32; 4], color: [f32; 4], share: f32) {
    for (total, c) in sum.iter_mut().zip(color) {
        *total += c * share;
    }
}
