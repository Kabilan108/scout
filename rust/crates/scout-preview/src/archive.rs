//! Lists archives through libarchive.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::marker::PhantomData;
use std::path::Path;
use std::ptr;

use scout_core::Cancel;
use scout_core::entry::human_size;

const MOST_ENTRIES: usize = 2000;

/// The listing's text. `None` once cancelled.
pub fn list(path: &Path, cancel: &Cancel) -> Option<String> {
    let file = match crate::open_regular(path) {
        Ok(file) => file,
        Err(_) => return Some(format!("could not read archive: Failed to open '{}'", path.display())),
    };
    let _utf8 = Utf8Names::enter();
    let mut archive = match Archive::open(file, cancel) {
        Ok(archive) => archive,
        Err(_) if cancel.is_cancelled() => return None,
        Err(message) => return Some(format!("could not read archive: {message}")),
    };
    let mut lines = Vec::new();
    let mut total: i64 = 0;
    let mut truncated = false;
    while let Some(entry) = archive.next_entry() {
        if lines.len() >= MOST_ENTRIES {
            truncated = true;
            break;
        }
        total = total.saturating_add(entry.size);
        let size = if entry.is_dir { String::new() } else { shown_size(entry.size) };
        lines.push(format!("{size:>8}  {}", entry.name));
        archive.skip_contents(cancel);
        if cancel.is_cancelled() {
            return None;
        }
    }
    if cancel.is_cancelled() {
        return None;
    }
    let first = if truncated { "first " } else { "" };
    Some(format!("{first}{} entries · {} unpacked\n\n{}", lines.len(), shown_size(total), lines.join("\n")))
}

fn shown_size(size: i64) -> String {
    u64::try_from(size).map_or_else(|_| format!("{size} B"), human_size)
}

struct Entry {
    name: String,
    is_dir: bool,
    size: i64,
}

/// What libarchive's callbacks work on.
struct Source {
    file: File,
    length: u64,
    buffer: Vec<u8>,
    cancel: Cancel,
}

struct Archive {
    raw: *mut ffi::archive,
    /// From `Box::into_raw`: libarchive holds the same pointer.
    source: *mut Source,
}

#[allow(unsafe_code)]
impl Archive {
    fn open(file: File, cancel: &Cancel) -> Result<Self, String> {
        let length = file.metadata().map_or(0, |meta| meta.len());
        let source = Box::into_raw(Box::new(Source { file, length, buffer: vec![0; 1 << 16], cancel: cancel.clone() }));
        // SAFETY: `raw` is checked before use and freed once, in Drop, which also frees `source` after it.
        // The callbacks match libarchive's prototypes and get `source`, which outlives `raw`.
        unsafe {
            let raw = ffi::archive_read_new();
            let archive = Self { raw, source };
            if raw.is_null() {
                return Err("out of memory".into());
            }
            ffi::archive_read_support_filter_all(raw);
            ffi::archive_read_support_format_all(raw);
            ffi::archive_read_set_read_callback(raw, read);
            ffi::archive_read_set_skip_callback(raw, skip);
            ffi::archive_read_set_seek_callback(raw, seek);
            ffi::archive_read_set_callback_data(raw, source.cast());
            if ffi::archive_read_open1(raw) == ffi::ARCHIVE_OK { Ok(archive) } else { Err(archive.error()) }
        }
    }

    fn error(&self) -> String {
        // SAFETY: `raw` is a live archive. The message is null or a C string owned by it, copied here.
        unsafe { text(ffi::archive_error_string(self.raw)) }.unwrap_or_default()
    }

    fn next_entry(&mut self) -> Option<Entry> {
        let mut entry = ptr::null_mut();
        // SAFETY: `raw` is live. On ARCHIVE_OK `entry` is valid until the next header is read, and its
        // names are null or C strings with that same lifetime, copied here.
        unsafe {
            if ffi::archive_read_next_header(self.raw, &mut entry) != ffi::ARCHIVE_OK {
                return None;
            }
            let name = text(ffi::archive_entry_pathname_utf8(entry)).or_else(|| text(ffi::archive_entry_pathname(entry)));
            Some(Entry {
                name: name.unwrap_or_default(),
                is_dir: ffi::archive_entry_filetype(entry) == libc::S_IFDIR,
                size: ffi::archive_entry_size(entry),
            })
        }
    }

    fn skip_contents(&mut self, cancel: &Cancel) {
        // SAFETY: `raw` is live, and the block it lends is not looked at.
        unsafe {
            // The last filter is the file itself. Seekable contents are skipped at once; compressed
            // ones have to be unpacked, however much that is, so watch for a cancel on the way.
            if ffi::archive_filter_count(self.raw) > 1 {
                let (mut block, mut size, mut offset) = (ptr::null(), 0, 0);
                while !cancel.is_cancelled()
                    && ffi::archive_read_data_block(self.raw, &mut block, &mut size, &mut offset) == ffi::ARCHIVE_OK
                {
                }
            } else {
                ffi::archive_read_data_skip(self.raw);
            }
        }
    }
}

#[allow(unsafe_code)]
impl Drop for Archive {
    fn drop(&mut self) {
        // SAFETY: both pointers are owned by this value and used nowhere after it. The archive goes
        // first because its callbacks reach `source`. Freeing a null archive does nothing.
        unsafe {
            ffi::archive_read_free(self.raw);
            drop(Box::from_raw(self.source));
        }
    }
}

/// # Safety
/// `string` is null or a valid C string.
#[allow(unsafe_code)]
unsafe fn text(string: *const c_char) -> Option<String> {
    // SAFETY: the caller's promise.
    (!string.is_null()).then(|| unsafe { CStr::from_ptr(string) }.to_string_lossy().into_owned())
}

/// # Safety
/// libarchive calls it with the `Source` given to `archive_read_set_callback_data`, on the thread that is inside
/// one of its functions, so nothing else holds a reference.
#[allow(unsafe_code)]
unsafe extern "C" fn read(_: *mut ffi::archive, data: *mut c_void, block: *mut *const c_void) -> ffi::la_ssize_t {
    // SAFETY: see above. `block` points at libarchive's own variable.
    let source = unsafe { &mut *data.cast::<Source>() };
    if source.cancel.is_cancelled() {
        return ffi::ARCHIVE_FATAL as ffi::la_ssize_t;
    }
    loop {
        match source.file.read(&mut source.buffer) {
            Ok(n) => {
                // SAFETY: as above. The buffer stays put until the next read.
                unsafe { *block = source.buffer.as_ptr().cast() };
                return n as ffi::la_ssize_t;
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return ffi::ARCHIVE_FATAL as ffi::la_ssize_t,
        }
    }
}

/// # Safety
/// As `read`.
#[allow(unsafe_code)]
unsafe extern "C" fn skip(_: *mut ffi::archive, data: *mut c_void, request: i64) -> i64 {
    // SAFETY: as in `read`.
    let source = unsafe { &mut *data.cast::<Source>() };
    // Stopping at the end lets the next read find a truncated file. Skipping nothing makes libarchive read instead.
    let Ok(at) = source.file.stream_position() else { return 0 };
    let step = request.clamp(0, i64::try_from(source.length.saturating_sub(at)).unwrap_or(i64::MAX));
    source.file.seek(SeekFrom::Current(step)).map_or(0, |_| step)
}

/// # Safety
/// As `read`.
#[allow(unsafe_code)]
unsafe extern "C" fn seek(_: *mut ffi::archive, data: *mut c_void, offset: i64, whence: c_int) -> i64 {
    // SAFETY: as in `read`.
    let source = unsafe { &mut *data.cast::<Source>() };
    let target = match whence {
        libc::SEEK_SET => u64::try_from(offset).map(SeekFrom::Start).ok(),
        libc::SEEK_CUR => Some(SeekFrom::Current(offset)),
        libc::SEEK_END => Some(SeekFrom::End(offset)),
        _ => None,
    };
    let position = target.and_then(|target| source.file.seek(target).ok());
    position.and_then(|at| i64::try_from(at).ok()).unwrap_or(i64::from(ffi::ARCHIVE_FATAL))
}

/// libarchive converts names through the C locale. This makes it UTF-8 on this thread alone, whatever the
/// process uses: in the "C" locale names beyond ASCII fail, and the listing stops at the first.
struct Utf8Names {
    locale: libc::locale_t,
    before: libc::locale_t,
    /// A thread's locale must be put back on that thread.
    _not_send: PhantomData<*const ()>,
}

#[allow(unsafe_code)]
impl Utf8Names {
    fn enter() -> Option<Self> {
        // SAFETY: the name is a C string, and `uselocale` only gets a locale that was made.
        unsafe {
            let locale = libc::newlocale(libc::LC_CTYPE_MASK, c"C.UTF-8".as_ptr(), ptr::null_mut());
            (!locale.is_null()).then(|| Self { locale, before: libc::uselocale(locale), _not_send: PhantomData })
        }
    }
}

#[allow(unsafe_code)]
impl Drop for Utf8Names {
    fn drop(&mut self) {
        // SAFETY: `before` was this thread's locale, and `locale` is no longer in use once it's back.
        unsafe {
            libc::uselocale(self.before);
            libc::freelocale(self.locale);
        }
    }
}

#[allow(non_camel_case_types, unsafe_code)]
mod ffi {
    use super::{c_char, c_int, c_void};

    #[repr(C)]
    pub struct archive {
        _opaque: [u8; 0],
    }
    #[repr(C)]
    pub struct archive_entry {
        _opaque: [u8; 0],
    }
    pub type la_ssize_t = isize;
    pub const ARCHIVE_OK: c_int = 0;
    pub const ARCHIVE_FATAL: c_int = -30;

    type ReadCallback = unsafe extern "C" fn(*mut archive, *mut c_void, *mut *const c_void) -> la_ssize_t;
    type SkipCallback = unsafe extern "C" fn(*mut archive, *mut c_void, i64) -> i64;
    type SeekCallback = unsafe extern "C" fn(*mut archive, *mut c_void, i64, c_int) -> i64;

    unsafe extern "C" {
        pub fn archive_read_new() -> *mut archive;
        pub fn archive_read_free(a: *mut archive) -> c_int;
        pub fn archive_read_support_filter_all(a: *mut archive) -> c_int;
        pub fn archive_read_support_format_all(a: *mut archive) -> c_int;
        pub fn archive_read_set_read_callback(a: *mut archive, callback: ReadCallback) -> c_int;
        pub fn archive_read_set_skip_callback(a: *mut archive, callback: SkipCallback) -> c_int;
        pub fn archive_read_set_seek_callback(a: *mut archive, callback: SeekCallback) -> c_int;
        pub fn archive_read_set_callback_data(a: *mut archive, data: *mut c_void) -> c_int;
        pub fn archive_read_open1(a: *mut archive) -> c_int;
        pub fn archive_read_next_header(a: *mut archive, entry: *mut *mut archive_entry) -> c_int;
        pub fn archive_read_data_skip(a: *mut archive) -> c_int;
        pub fn archive_read_data_block(a: *mut archive, block: *mut *const c_void, size: *mut usize, offset: *mut i64) -> c_int;
        pub fn archive_filter_count(a: *mut archive) -> c_int;
        pub fn archive_error_string(a: *mut archive) -> *const c_char;
        pub fn archive_entry_pathname(entry: *mut archive_entry) -> *const c_char;
        pub fn archive_entry_pathname_utf8(entry: *mut archive_entry) -> *const c_char;
        pub fn archive_entry_filetype(entry: *mut archive_entry) -> libc::mode_t;
        pub fn archive_entry_size(entry: *mut archive_entry) -> i64;
    }
}
