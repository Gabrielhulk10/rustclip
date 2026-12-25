//! Gives memory that nobody uses any more back to Windows.

use windows::Win32::System::Memory::{HeapOptimizeResources, HeapSetInformation};

/// `HEAP_OPTIMIZE_RESOURCES_INFORMATION`, which the `windows` crate does not have.
#[repr(C)]
struct OptimizeResources {
    version: u32,
    flags: u32,
}

/// Frees the empty parts that the heaps keep aside for the next request. The graphics driver, Media Foundation and
/// our own code leave some behind when a session ends.
///
/// This lowers the memory the process owns. It does not push pages out of the working set, which would only move the
/// cost to the next time they are needed.
pub fn give_back() {
    let info = OptimizeResources { version: 1, flags: 0 };
    // SAFETY: the structure is read before the call returns. Without a heap it applies to all of them, and only
    // touches blocks that are already free.
    let _ =
        unsafe { HeapSetInformation(None, HeapOptimizeResources, Some((&raw const info).cast()), size_of_val(&info)) };
}
