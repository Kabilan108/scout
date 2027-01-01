//! libwebp's incremental decoder, for lossy pictures alone. All that is unsafe about it is in this file.

use std::ffi::c_int;
use std::ptr::{self, NonNull};

/// A picture that is decoded as far as its file has been handed over.
pub struct Decoder<'a> {
    raw: NonNull<ffi::WebPIDecoder>,
    /// From `Box::into_raw`: `raw` refers to it as long as it lives.
    config: *mut ffi::WebPDecoderConfig,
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
    /// `picture` is a file's `VP8 ` chunk with its header. By that name libwebp takes it for lossy whatever is in it, so
    /// that nothing here reaches its lossless decoder, and what it allocates besides `pixels` grows with the width alone.
    /// `width` and `height` are what the caller has checked. `None` for another chunk, or if libwebp reads another size.
    /// Pixels come as RGB.
    pub fn new(picture: &'a [u8], width: u32, height: u32) -> Option<Self> {
        if !picture.starts_with(b"VP8 ") {
            return None;
        }
        let file = picture;
        let (mut stated_width, mut stated_height): (c_int, c_int) = (0, 0);
        // SAFETY: `file` is valid for its length, and both results are written to live variables.
        let known = unsafe { ffi::WebPGetInfo(file.as_ptr(), file.len(), &mut stated_width, &mut stated_height) };
        if known == 0 || (u32::try_from(stated_width), u32::try_from(stated_height)) != (Ok(width), Ok(height)) {
            return None;
        }
        let (width, height) = (width as usize, height as usize);
        let stride = width.checked_mul(3)?;
        let length = stride.checked_mul(height).filter(|&length| length > 0)?;
        let c_stride = c_int::try_from(stride).ok()?;
        let mut config = Box::new(ffi::WebPDecoderConfig::default());
        // SAFETY: `config` is a live struct of the layout this version stands for, and is only written to.
        if unsafe { ffi::WebPInitDecoderConfigInternal(&mut *config, ffi::WEBP_DECODER_ABI_VERSION) } == 0 {
            return None;
        }
        let pixels = Box::into_raw(vec![0; length].into_boxed_slice());
        config.output.colorspace = ffi::MODE_RGB;
        config.output.is_external_memory = 1;
        config.output.u.rgba = ffi::WebPRGBABuffer { rgba: pixels.cast(), stride: c_stride, size: length };
        // Half the time for the same work. libwebp waits for its other thread before each call returns.
        config.options.use_threads = 1;
        let config = Box::into_raw(config);
        // SAFETY: without data only `config` is looked at. It and `pixels`, `height` rows of `stride` in `length` bytes,
        // stay where they are until after `WebPIDelete`.
        let raw = unsafe { ffi::WebPIDecode(ptr::null(), 0, config) };
        let Some(raw) = NonNull::new(raw) else {
            // SAFETY: both from `Box::into_raw` above, and nothing else has them.
            unsafe {
                drop(Box::from_raw(config));
                drop(Box::from_raw(pixels));
            }
            return None;
        };
        Some(Self { raw, config, file, given: 0, pixels, width, height, stride, finished_rows: 0 })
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
        // SAFETY: all are live and freed only here, what libwebp refers to once it has let go of it.
        unsafe {
            ffi::WebPIDelete(self.raw.as_ptr());
            drop(Box::from_raw(self.config));
            drop(Box::from_raw(self.pixels));
        }
    }
}

/// From webp/decode.h. Linked by build.rs.
#[allow(unsafe_code)]
mod ffi {
    use std::ffi::c_int;
    use std::mem::offset_of;
    use std::ptr;

    #[repr(C)]
    pub struct WebPIDecoder {
        _private: [u8; 0],
    }

    /// Libraries with the same first byte have the same layouts, and `WebPInitDecoderConfigInternal` refuses others.
    pub const WEBP_DECODER_ABI_VERSION: c_int = 0x0209;

    #[repr(C)]
    #[derive(Default)]
    pub struct WebPDecoderConfig {
        input: [c_int; 10],
        pub output: WebPDecBuffer,
        pub options: WebPDecoderOptions,
    }

    #[repr(C)]
    pub struct WebPDecBuffer {
        pub colorspace: c_int,
        width: c_int,
        height: c_int,
        pub is_external_memory: c_int,
        pub u: WebPDecBufferUnion,
        pad: [u32; 4],
        private_memory: *mut u8,
    }

    #[repr(C)]
    pub union WebPDecBufferUnion {
        pub rgba: WebPRGBABuffer,
        yuva: WebPYUVABuffer,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct WebPRGBABuffer {
        pub rgba: *mut u8,
        pub stride: c_int,
        pub size: usize,
    }

    /// Four planes: where they are, their strides and their sizes.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct WebPYUVABuffer {
        planes: [*mut u8; 4],
        strides: [c_int; 4],
        sizes: [usize; 4],
    }

    #[repr(C)]
    #[derive(Default)]
    pub struct WebPDecoderOptions {
        before: [c_int; 10],
        pub use_threads: c_int,
        after: [c_int; 3],
        pad: [u32; 5],
    }

    // As a C compiler has them, with pointers of 8 bytes and of 4.
    const _: () = {
        let wide = size_of::<usize>() == 8;
        assert!(size_of::<WebPDecBuffer>() == if wide { 120 } else { 84 });
        assert!(offset_of!(WebPDecBuffer, u) == 16);
        assert!(offset_of!(WebPDecBuffer, private_memory) == if wide { 112 } else { 80 });
        assert!(offset_of!(WebPDecoderOptions, use_threads) == 40);
        assert!(offset_of!(WebPDecoderConfig, output) == 40);
        assert!(offset_of!(WebPDecoderConfig, options) == if wide { 160 } else { 124 });
        assert!(size_of::<WebPDecoderConfig>() == if wide { 240 } else { 200 });
    };

    impl Default for WebPDecBuffer {
        fn default() -> Self {
            Self {
                colorspace: 0,
                width: 0,
                height: 0,
                is_external_memory: 0,
                u: WebPDecBufferUnion { yuva: WebPYUVABuffer { planes: [ptr::null_mut(); 4], strides: [0; 4], sizes: [0; 4] } },
                pad: [0; 4],
                private_memory: ptr::null_mut(),
            }
        }
    }

    pub const MODE_RGB: c_int = 0;
    pub const VP8_STATUS_OK: c_int = 0;
    pub const VP8_STATUS_SUSPENDED: c_int = 5;

    unsafe extern "C" {
        pub fn WebPGetInfo(data: *const u8, data_size: usize, width: *mut c_int, height: *mut c_int) -> c_int;
        pub fn WebPInitDecoderConfigInternal(config: *mut WebPDecoderConfig, version: c_int) -> c_int;
        pub fn WebPIDecode(data: *const u8, data_size: usize, config: *mut WebPDecoderConfig) -> *mut WebPIDecoder;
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
