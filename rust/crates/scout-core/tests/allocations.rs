//! File filters ask for the type of every name in a folder, so asking must stay cheap.

use std::cell::Cell;

thread_local! {
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

#[allow(unsafe_code)]
mod counting {
    use std::alloc::{GlobalAlloc, Layout, System};

    struct Counting;

    // SAFETY: every call goes to the system's allocator unchanged. The counter needs no allocation.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            super::ALLOCATIONS.set(super::ALLOCATIONS.get() + 1);
            unsafe { System.alloc(layout) }
        }
        unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
            unsafe { System.dealloc(pointer, layout) };
        }
    }

    #[global_allocator]
    static COUNTING: Counting = Counting;
}

#[test]
fn asking_for_a_names_type_allocates_little() {
    let data = std::env::var_os("SCOUT_MIME_DIR").expect("SCOUT_MIME_DIR names shared-mime-info's share folder");
    let db = scout_core::mime::MimeDatabase::load(&[data.into()]);
    for name in ["photo.jpg", "IMG_0001.JPG", "Makefile", "README.old", "a.tar.gz", "noext", "a.unknownext", "lib.so.1"] {
        let first = db.for_name(name);
        ALLOCATIONS.set(0);
        let again = db.for_name(name);
        let count = ALLOCATIONS.get();
        assert_eq!(first, again);
        // The answer's two strings, and the list of matches.
        assert!(count <= 3, "{name}: {count}");
    }
}
