//! libwebp's incremental decoder. All that is unsafe about it is in this file.

use std::ffi::c_int;
use std::ptr::{self, NonNull};

/// A picture that is decoded as far as its file has been handed over.
pub struct Decoder<'a> {
    raw: NonNull<ffi::WebPIDecoder>,
    file: &'a [u8],
    given: usize,
    /// `stride * height` bytes from `Box::into_raw`: libwebp writes to them through the same pointer.
    pixels: *mut [u8],
    width: usize,
    height: usize,
    stride: usize,
    finished_rows: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    Suspended,
    Done,
}

#[allow(unsafe_code)]
impl<'a> Decoder<'a> {
    /// `width` and `height` are what the caller has checked. `None` when libwebp reads others from the file.
    /// Pixels come as RGB, or as RGBA with straight alpha.
    pub fn new(file: &'a [u8], width: u32, height: u32, alpha: bool) -> Option<Self> {
        let (mut stated_width, mut stated_height): (c_int, c_int) = (0, 0);
        // SAFETY: `file` is valid for its length, and both results are written to live variables.
        let known = unsafe { ffi::WebPGetInfo(file.as_ptr(), file.len(), &mut stated_width, &mut stated_height) };
        if known == 0 || (u32::try_from(stated_width), u32::try_from(stated_height)) != (Ok(width), Ok(height)) {
            return None;
        }
        let (width, height) = (width as usize, height as usize);
        let stride = width.checked_mul(if alpha { 4 } else { 3 })?;
        let length = stride.checked_mul(height).filter(|&length| length > 0)?;
        let c_stride = c_int::try_from(stride).ok()?;
        let pixels = Box::into_raw(vec![0; length].into_boxed_slice());
        // SAFETY: `pixels` has `length` bytes, `height` rows of `stride`, and lives until after `WebPIDelete`.
        let raw =
            unsafe { ffi::WebPINewRGB(if alpha { ffi::MODE_RGBA } else { ffi::MODE_RGB }, pixels.cast(), length, c_stride) };
        let Some(raw) = NonNull::new(raw) else {
            // SAFETY: from `Box::into_raw` above, and nothing else has it.
            drop(unsafe { Box::from_raw(pixels) });
            return None;
        };
        Some(Self { raw, file, given: 0, pixels, width, height, stride, finished_rows: 0 })
    }

    /// Hands over the next `more` bytes. `None` for a file that is damaged.
    pub fn advance(&mut self, more: usize) -> Option<Progress> {
        self.given = self.given.saturating_add(more).min(self.file.len());
        // SAFETY: `raw` is live. The first `given` bytes of `file` are valid, stay in place as long as `self`, and only
        // ever grow, as this call wants. It writes to `pixels` alone, which no reference points to while `self` is
        // borrowed mutably.
        let status = unsafe { ffi::WebPIUpdate(self.raw.as_ptr(), self.file.as_ptr(), self.given) };
        let progress = match status {
            ffi::VP8_STATUS_OK => Progress::Done,
            ffi::VP8_STATUS_SUSPENDED => Progress::Suspended,
            _ => return None,
        };
        let (mut last, mut width, mut height, mut stride): (c_int, c_int, c_int, c_int) = (0, 0, 0, 0);
        // SAFETY: `raw` is live, and the results are written to live variables.
        let start = unsafe { ffi::WebPIDecGetRGB(self.raw.as_ptr(), &mut last, &mut width, &mut height, &mut stride) };
        // The size isn't known, nor may there be a picture, before the first row is finished.
        if !start.is_null() && last > 0 {
            let as_agreed = ptr::eq(start, self.pixels.cast())
                && [(width, self.width), (height, self.height), (stride, self.stride)]
                    .iter()
                    .all(|&(found, agreed)| usize::try_from(found) == Ok(agreed));
            let rows = usize::try_from(last).ok()?;
            if !as_agreed || rows > self.height || rows < self.finished_rows {
                return None;
            }
            self.finished_rows = rows;
        }
        Some(progress)
    }

    pub fn finished_rows(&self) -> usize {
        self.finished_rows
    }

    /// The whole file has been handed over.
    pub fn is_fed(&self) -> bool {
        self.given == self.file.len()
    }

    /// A finished row's pixels. libwebp doesn't touch them again.
    pub fn row(&self, y: usize) -> Option<&[u8]> {
        if y >= self.finished_rows {
            return None;
        }
        // SAFETY: `y < height`, so the row lies within `pixels`, which was initialized to zeros. libwebp only writes
        // during `advance`, which can't run while this borrow of `self` lasts.
        Some(unsafe { std::slice::from_raw_parts(self.pixels.cast::<u8>().add(y * self.stride), self.stride) })
    }
}

#[allow(unsafe_code)]
impl Drop for Decoder<'_> {
    fn drop(&mut self) {
        // SAFETY: both are live and freed only here, `pixels` once libwebp has let go of it.
        unsafe {
            ffi::WebPIDelete(self.raw.as_ptr());
            drop(Box::from_raw(self.pixels));
        }
    }
}

/// From webp/decode.h, unchanged since libwebp 0.5. Linked by build.rs.
#[allow(unsafe_code)]
mod ffi {
    use std::ffi::c_int;

    #[repr(C)]
    pub struct WebPIDecoder {
        _private: [u8; 0],
    }

    pub const MODE_RGB: c_int = 0;
    pub const MODE_RGBA: c_int = 1;
    pub const VP8_STATUS_OK: c_int = 0;
    pub const VP8_STATUS_SUSPENDED: c_int = 5;

    unsafe extern "C" {
        pub fn WebPGetInfo(data: *const u8, data_size: usize, width: *mut c_int, height: *mut c_int) -> c_int;
        pub fn WebPINewRGB(csp: c_int, output: *mut u8, output_size: usize, output_stride: c_int) -> *mut WebPIDecoder;
        pub fn WebPIUpdate(idec: *mut WebPIDecoder, data: *const u8, data_size: usize) -> c_int;
        pub fn WebPIDecGetRGB(
            idec: *const WebPIDecoder,
            last_y: *mut c_int,
            width: *mut c_int,
            height: *mut c_int,
            stride: *mut c_int,
        ) -> *mut u8;
        pub fn WebPIDelete(idec: *mut WebPIDecoder);
    }
}
