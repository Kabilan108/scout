//! Every frame of an animated GIF or WebP, within a fixed amount of memory.
//!
//! Frames are kept at the pane's size. When they would pass [`MOST_BYTES`] together they are shrunk, to half
//! the side at most, and when that isn't enough only every second, third, … frame is kept, shown for as long
//! as the ones it stands for. A file that takes longer than [`MOST_TIME`] to decode plays as far as it got.

use std::time::{Duration, Instant};

use rune_codecs::gif::{DisposalMethod, GifDecoder, Repeat};
use rune_webp::{AlphaMode, AnimDecoder, LoopCount};
use scout_core::Cancel;

use crate::Frame;
use crate::images::{Loaded, Target, contained, shrink};

const MOST_BYTES: u64 = 192 * 1024 * 1024;
const MOST_TIME: Duration = Duration::from_secs(5);
/// Each canvas is decoded whole, whatever the pane's size.
const MOST_PIXELS: u64 = 32_000_000;
const MOST_CANVAS_BYTES: usize = MOST_PIXELS as usize * 4;
const LONGEST_SIDE: u32 = 65_535;

struct Info {
    width: u32,
    height: u32,
    frame_count: u32,
    repeat: Option<u32>,
}

/// A whole canvas, and how long it shows.
type Canvas = (Vec<u8>, u32);

/// `None` when this isn't an animation, or not one that can be played: the caller shows it as a still.
/// `Some(None)` once cancelled.
pub fn load(bytes: &[u8], target: Target, cancel: &Cancel, early: &mut dyn FnMut(Loaded)) -> Option<Option<Result<Loaded, ()>>> {
    if bytes.starts_with(b"GIF8") {
        let limits = rune_codecs::DecodeLimits::new(LONGEST_SIDE, LONGEST_SIDE, MOST_PIXELS, MOST_CANVAS_BYTES);
        let decoder = GifDecoder::new(bytes, limits).ok()?;
        let repeat = match decoder.repeat() {
            Repeat::Infinite => None,
            Repeat::Finite(times) => Some(u32::from(times)),
        };
        let (width, height) = (u32::from(decoder.width()), u32::from(decoder.height()));
        let info = Info { width, height, frame_count: gif_frame_count(bytes), repeat };
        let mut gif = Gif { decoder, width: width as usize, canvas: Vec::new(), frame: Vec::new() };
        return play(&info, || gif.next(height as usize), target, cancel, early);
    }
    if bytes.get(8..12) == Some(b"WEBP") {
        let limits = rune_webp::DecodeLimits::new(LONGEST_SIDE, LONGEST_SIDE, MOST_PIXELS, MOST_CANVAS_BYTES);
        let mut decoder = AnimDecoder::new(bytes, limits).ok()?;
        decoder.set_background_color([0; 4]);
        let webp = decoder.info();
        let repeat = match webp.loop_count {
            LoopCount::Forever => None,
            LoopCount::Times(times) => Some(u32::from(times.get()) - 1),
        };
        let info = Info { width: webp.width, height: webp.height, frame_count: webp.num_frames, repeat };
        let next = || {
            let frame = decoder.next_composited(AlphaMode::Straight)?.ok()?;
            Some((frame.pixels, frame.duration_ms))
        };
        return play(&info, next, target, cancel, early);
    }
    None
}

fn play(
    info: &Info,
    mut next: impl FnMut() -> Option<Canvas>,
    target: Target,
    cancel: &Cancel,
    early: &mut dyn FnMut(Loaded),
) -> Option<Option<Result<Loaded, ()>>> {
    if info.frame_count < 2 || u64::from(info.width) * u64::from(info.height) > MOST_PIXELS {
        return None;
    }
    let plan = Plan::new(info, target.longest());
    let started = Instant::now();
    let loaded = |frames: Vec<Frame>| Loaded {
        frames,
        original: Some((info.width, info.height)),
        frame_count: info.frame_count,
        repeat: info.repeat,
    };
    let mut frames: Vec<Frame> = Vec::new();
    let mut index = 0;
    while !cancel.is_cancelled() && started.elapsed() < MOST_TIME {
        // A damaged frame ends the animation; the ones before it still play.
        let Some((rgba, delay_ms)) = next() else { break };
        match frames.last_mut() {
            Some(shown) if index % plan.every != 0 => shown.delay_ms = shown.delay_ms.saturating_add(delay_ms),
            _ => {
                let Some(frame) = shrink(info.width, info.height, rgba, plan.side) else { break };
                frames.push(Frame { delay_ms, ..frame });
            }
        }
        if index == 0 {
            early(loaded(frames.clone()));
        }
        index += 1;
    }
    if cancel.is_cancelled() {
        return Some(None);
    }
    Some(Some(if frames.is_empty() { Err(()) } else { Ok(loaded(frames)) }))
}

#[derive(Debug, PartialEq, Eq)]
struct Plan {
    /// Frames fit a square of this side.
    side: u32,
    /// One frame in this many is kept.
    every: u32,
}

impl Plan {
    fn new(info: &Info, side: u32) -> Self {
        let bytes = |side: u32| {
            let (width, height) = contained(info.width, info.height, side);
            u64::from(width) * u64::from(height) * 4
        };
        let side = side.min(info.width.max(info.height));
        let whole = bytes(side) * u64::from(info.frame_count);
        if whole <= MOST_BYTES {
            return Self { side, every: 1 };
        }
        let shrunk = (MOST_BYTES as f64 / whole as f64).sqrt().max(0.5);
        let side = ((f64::from(side) * shrunk) as u32).max(1);
        let kept = (MOST_BYTES / bytes(side)).max(1);
        Self { side, every: u32::try_from(u64::from(info.frame_count).div_ceil(kept)).unwrap_or(u32::MAX) }
    }
}

struct Gif<'a> {
    decoder: GifDecoder<'a>,
    width: usize,
    canvas: Vec<u8>,
    frame: Vec<u8>,
}

impl Gif<'_> {
    fn next(&mut self, height: usize) -> Option<Canvas> {
        let info = self.decoder.next_frame_into(&mut self.frame).ok()??;
        self.canvas.resize(self.width * height * 4, 0);
        let (left, top) = (usize::from(info.left), usize::from(info.top));
        let across = usize::from(info.width).min(self.width.saturating_sub(left));
        let before = (info.dispose == DisposalMethod::Previous).then(|| self.canvas.clone());
        let row_of = |y: usize| ((top + y) * self.width + left) * 4;
        let rows = usize::from(info.height).min(height.saturating_sub(top));
        for (y, row) in self.frame.chunks_exact(usize::from(info.width) * 4).take(rows).enumerate() {
            let onto = &mut self.canvas[row_of(y)..][..across * 4];
            for (to, from) in onto.as_chunks_mut::<4>().0.iter_mut().zip(row.as_chunks::<4>().0) {
                if from[3] != 0 {
                    *to = *from;
                }
            }
        }
        let shown = self.canvas.clone();
        match before {
            Some(before) => self.canvas = before,
            None if info.dispose == DisposalMethod::Background => {
                (0..rows).for_each(|y| self.canvas[row_of(y)..][..across * 4].fill(0));
            }
            None => {}
        }
        // Browsers and Qt alike slow down frames that ask for no delay or almost none.
        Some((shown, if info.delay < 2 { 100 } else { info.delay_ms() }))
    }
}

/// Counts image blocks without unpacking them.
fn gif_frame_count(bytes: &[u8]) -> u32 {
    let table = |flags: u8| if flags & 0x80 != 0 { 3 << ((flags & 7) + 1) } else { 0 };
    let mut at = 13 + bytes.get(10).map_or(0, |&flags| table(flags));
    let mut count = 0;
    loop {
        match bytes.get(at) {
            Some(0x21) => at += 2,
            Some(0x2C) => {
                let Some(&flags) = bytes.get(at + 9) else { return count };
                count += 1;
                at += 11 + table(flags);
            }
            _ => return count,
        }
        while let Some(&length) = bytes.get(at) {
            at += 1 + usize::from(length);
            if length == 0 {
                break;
            }
        }
    }
}
