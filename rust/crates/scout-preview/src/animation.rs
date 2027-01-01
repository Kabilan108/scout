//! Every frame of an animated GIF or WebP, within a fixed amount of memory.
//!
//! Frames are kept at the pane's size. When they would pass [`MOST_KEPT`] together they are shrunk, to half
//! the side at most, and when that isn't enough only every second, third, … frame is kept, shown for as long
//! as the ones it stands for. A file that takes longer than [`MOST_TIME`] to decode plays as far as it got.

use std::time::{Duration, Instant};

use rune_codecs::gif::{DisposalMethod, GifDecoder, Repeat};
use rune_webp::{AlphaMode, AnimDecoder, LoopCount};
use scout_core::Cancel;

use crate::Frame;
use crate::images::{Loaded, MOST_DECODED, MOST_SIDE, contained, shrink, stated_size, within_limits};
use crate::webp;
use crate::worker::SMALL;

pub const MOST_KEPT: u64 = 192 * 1024 * 1024;
const MOST_TIME: Duration = Duration::from_secs(5);
/// Each canvas is decoded whole, whatever the pane's size, and three are held: 288 MB for the largest.
pub const MOST_PIXELS: u64 = 24_000_000;
const CANVASES: u64 = 3;
/// Browsers slow down frames that ask for no delay. So does Qt, for GIFs.
const DELAY_FOR_NONE: u32 = 100;

pub struct Info {
    pub width: u32,
    pub height: u32,
    pub frame_count: u32,
    pub repeat: Option<u32>,
    /// What the frames may take together.
    pub most_kept: u64,
}

/// What playing a GIF of this size may take.
pub fn gif_bytes((width, height): (u32, u32)) -> u64 {
    let pixels = u64::from(width) * u64::from(height);
    pixels.min(MOST_PIXELS) * 4 * CANVASES + MOST_KEPT
}

/// What playing a WebP may take.
pub fn webp_bytes(file: &[u8], size: (u32, u32)) -> u64 {
    let (decoding, kept) = webp_shares(file, size);
    decoding + kept
}

/// What decoding the frames of a WebP may take, and what is left for the ones that are kept.
fn webp_shares(file: &[u8], (width, height): (u32, u32)) -> (u64, u64) {
    let pixels = (u64::from(width) * u64::from(height)).min(MOST_PIXELS);
    // Besides what its limit is for, Rune holds a lossy frame's brightness and colors while it reads the alpha channel,
    // copies of the metadata, and some small things.
    let uncounted = pixels * 3 / 2 + webp::metadata_bytes(file) + SMALL / 4;
    let decoding = pixels * 4 * CANVASES + webp_frame_bytes(pixels) + uncounted;
    (decoding, MOST_DECODED.saturating_sub(decoding).min(MOST_KEPT))
}

/// One frame besides the canvases: the picture that an alpha channel comes in, and codes.
fn webp_frame_bytes(pixels: u64) -> u64 {
    pixels * 4 + SMALL / 2
}

/// `None` when this isn't an animation, or not one that can be played: the caller shows it as a still.
/// `Some(None)` when no frame could be decoded, or once cancelled.
pub fn load(bytes: &[u8], side: u32, cancel: &Cancel, early: &mut dyn FnMut(Loaded)) -> Option<Option<Loaded>> {
    if bytes.starts_with(b"GIF8") {
        let limits = rune_codecs::DecodeLimits::new(MOST_SIDE, MOST_SIDE, MOST_PIXELS, MOST_PIXELS as usize * 4);
        let decoder = GifDecoder::new(bytes, limits).ok()?;
        let repeat = match decoder.repeat() {
            Repeat::Infinite => None,
            Repeat::Finite(times) => Some(u32::from(times)),
        };
        let (width, height) = (u32::from(decoder.width()), u32::from(decoder.height()));
        let info = Info { width, height, frame_count: gif_frame_count(bytes), repeat, most_kept: MOST_KEPT };
        let mut gif = Gif { decoder, width: width as usize, height: height as usize, canvas: Vec::new(), frame: Vec::new() };
        return play(&info, side, cancel, early, |show| gif.next(show));
    }
    if is_animated_webp(bytes) {
        let size = stated_size(bytes)?;
        let most = webp_frame_bytes(u64::from(size.0) * u64::from(size.1));
        let limits = rune_webp::DecodeLimits::new(MOST_SIDE, MOST_SIDE, MOST_PIXELS, usize::try_from(most).ok()?);
        let mut decoder = AnimDecoder::new(bytes, limits).ok()?;
        decoder.set_background_color([0; 4]);
        let webp = decoder.info();
        let repeat = match webp.loop_count {
            LoopCount::Forever => None,
            LoopCount::Times(times) => Some(u32::from(times.get()) - 1),
        };
        let most_kept = webp_shares(bytes, size).1;
        let info = Info { width: webp.width, height: webp.height, frame_count: webp.num_frames, repeat, most_kept };
        let mut canvas = Vec::new();
        return play(&info, side, cancel, early, |show| {
            canvas.resize(info.width as usize * info.height as usize * 4, 0);
            let Ok(Some(delay)) = decoder.read_frame_into(&mut canvas, AlphaMode::Straight) else { return false };
            show(&canvas, if delay == 0 { DELAY_FOR_NONE } else { delay });
            true
        });
    }
    None
}

/// From the header alone. Reading a still picture's file as an animation's would go through all of it for nothing.
pub fn is_animated_webp(bytes: &[u8]) -> bool {
    const ANIMATED: u8 = 1 << 1;
    bytes.get(8..16) == Some(b"WEBPVP8X") && bytes.get(20).is_some_and(|flags| flags & ANIMATED != 0)
}

/// `next` shows one whole canvas and its delay in milliseconds, or returns false after the last.
pub fn play(
    info: &Info,
    side: u32,
    cancel: &Cancel,
    early: &mut dyn FnMut(Loaded),
    mut next: impl FnMut(&mut dyn FnMut(&[u8], u32)) -> bool,
) -> Option<Option<Loaded>> {
    if info.frame_count < 2
        || !within_limits(info.width, info.height)
        || u64::from(info.width) * u64::from(info.height) > MOST_PIXELS
    {
        return None;
    }
    let plan = Plan::new(info, side);
    let started = Instant::now();
    let loaded = |frames: Vec<Frame>| Loaded {
        frames,
        original: Some((info.width, info.height)),
        frame_count: info.frame_count,
        repeat: info.repeat,
    };
    let mut frames: Vec<Frame> = Vec::new();
    let mut kept: u64 = 0;
    let mut index = 0;
    let mut full = false;
    // A damaged frame ends the animation; the ones before it still play.
    while !full && !cancel.is_cancelled() && started.elapsed() < MOST_TIME {
        let more = next(&mut |rgba, delay_ms| match frames.last_mut() {
            Some(shown) if index % plan.every != 0 => shown.delay_ms = shown.delay_ms.saturating_add(delay_ms),
            _ => match shrink(info.width, info.height, rgba, plan.side) {
                // The file may hold more frames than were counted.
                Some(frame) if kept + frame.rgba.len() as u64 <= info.most_kept => {
                    kept += frame.rgba.len() as u64;
                    frames.push(Frame { delay_ms, ..frame });
                }
                _ => full = true,
            },
        });
        if !more {
            break;
        }
        if index == 0 {
            early(loaded(frames.clone()));
        }
        index += 1;
    }
    Some((!cancel.is_cancelled() && !frames.is_empty()).then(|| loaded(frames)))
}

#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    /// Frames fit a square of this side.
    pub side: u32,
    /// One frame in this many is kept.
    pub every: u32,
}

impl Plan {
    pub fn new(info: &Info, side: u32) -> Self {
        let bytes = |side: u32| {
            let (width, height) = contained(info.width, info.height, side);
            u64::from(width) * u64::from(height) * 4
        };
        let side = side.min(info.width.max(info.height));
        let whole = bytes(side) * u64::from(info.frame_count);
        if whole <= info.most_kept {
            return Self { side, every: 1 };
        }
        let shrunk = (info.most_kept as f64 / whole as f64).sqrt().max(0.5);
        let side = ((f64::from(side) * shrunk) as u32).max(1);
        let kept = (info.most_kept / bytes(side)).max(1);
        Self { side, every: u32::try_from(u64::from(info.frame_count).div_ceil(kept)).unwrap_or(u32::MAX) }
    }
}

struct Gif<'a> {
    decoder: GifDecoder<'a>,
    width: usize,
    height: usize,
    canvas: Vec<u8>,
    frame: Vec<u8>,
}

impl Gif<'_> {
    fn next(&mut self, show: &mut dyn FnMut(&[u8], u32)) -> bool {
        let Ok(Some(info)) = self.decoder.next_frame_into(&mut self.frame) else { return false };
        self.canvas.resize(self.width * self.height * 4, 0);
        let (left, top) = (usize::from(info.left), usize::from(info.top));
        let across = usize::from(info.width).min(self.width.saturating_sub(left));
        let before = (info.dispose == DisposalMethod::Previous).then(|| self.canvas.clone());
        let row_of = |y: usize| ((top + y) * self.width + left) * 4;
        let rows = usize::from(info.height).min(self.height.saturating_sub(top));
        for (y, row) in self.frame.chunks_exact(usize::from(info.width) * 4).take(rows).enumerate() {
            let onto = &mut self.canvas[row_of(y)..][..across * 4];
            for (to, from) in onto.as_chunks_mut::<4>().0.iter_mut().zip(row.as_chunks::<4>().0) {
                if from[3] != 0 {
                    *to = *from;
                }
            }
        }
        show(&self.canvas, if info.delay < 2 { DELAY_FOR_NONE } else { info.delay_ms() });
        match before {
            Some(before) => self.canvas = before,
            None if info.dispose == DisposalMethod::Background => {
                (0..rows).for_each(|y| self.canvas[row_of(y)..][..across * 4].fill(0));
            }
            None => {}
        }
        true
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
