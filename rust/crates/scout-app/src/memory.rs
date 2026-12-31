//! Keeps glibc from holding on to memory that scout has freed.
//!
//! Left alone it opens up to eight arenas per processor and, after the first large file, takes buffers of up to
//! 32 MiB from them. What a worker allocates and the UI thread frees then stays with scout for good. These are
//! settings of this process, not variables of its environment, so programs it starts don't inherit them.

#[cfg(target_env = "gnu")]
#[allow(unsafe_code)]
mod glibc {
    /// One for the UI thread and one for the workers, of which few run at a time.
    const ARENAS: i32 = 2;
    /// Larger buffers go back to the system the moment they are freed.
    const LARGE: i32 = 1024 * 1024;

    pub fn configure() {
        // SAFETY: mallopt takes two numbers and refuses those it doesn't know. It isn't safe next to other
        // threads' allocations, and the only caller runs before scout starts a thread.
        unsafe {
            libc::mallopt(libc::M_ARENA_MAX, ARENAS);
            libc::mallopt(libc::M_MMAP_THRESHOLD, LARGE);
        }
    }

    pub fn give_back() {
        // SAFETY: malloc_trim takes no pointer, locks each arena it goes through, and only returns pages that
        // hold no allocation.
        unsafe { libc::malloc_trim(0) };
    }
}

/// Call it first in `main`, while there is one thread.
pub fn configure() {
    #[cfg(target_env = "gnu")]
    glibc::configure();
}

/// Returns freed memory to the system, for after something large is gone. Takes milliseconds: not for the UI thread.
pub fn give_back() {
    #[cfg(target_env = "gnu")]
    glibc::give_back();
}

/// Drops what is left of something large, and returns its memory, on another thread.
pub(crate) fn release(large: impl Send + 'static) {
    // Without a thread it is dropped here.
    let _ = rune::task::spawn("free-memory", move || {
        drop(large);
        give_back();
    });
}
