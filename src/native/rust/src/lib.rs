// SPDX-License-Identifier: Apache-2.0
#![no_std]

extern crate alloc;

mod addon;
mod http;
mod napi;
mod socket;

#[cfg(not(test))]
mod memory {
    use core::alloc::{GlobalAlloc, Layout};

    struct Heap;

    // malloc/realloc serve all fundamental alignments. Use posix_memalign for
    // over-aligned layouts, which can still be freed by free().
    unsafe impl GlobalAlloc for Heap {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            if layout.align() <= align_of::<libc::max_align_t>() {
                return unsafe { libc::malloc(layout.size()).cast() };
            }
            let mut p = core::ptr::null_mut();
            unsafe { libc::posix_memalign(&mut p, layout.align(), layout.size()) };
            p.cast()
        }

        unsafe fn dealloc(&self, ptr: *mut u8, _: Layout) {
            unsafe { libc::free(ptr.cast()) };
        }

        unsafe fn realloc(&self, ptr: *mut u8, old: Layout, size: usize) -> *mut u8 {
            if old.align() <= align_of::<libc::max_align_t>() {
                return unsafe { libc::realloc(ptr.cast(), size).cast() };
            }
            // GlobalAlloc::realloc guarantees a valid layout with the old alignment.
            unsafe {
                let p = self.alloc(Layout::from_size_align_unchecked(size, old.align()));
                if !p.is_null() {
                    ptr.copy_to_nonoverlapping(p, old.size().min(size));
                    self.dealloc(ptr, old);
                }
                p
            }
        }
    }

    #[global_allocator]
    static HEAP: Heap = Heap;

    #[panic_handler]
    fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
        unsafe { libc::abort() }
    }
}
