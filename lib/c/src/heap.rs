//! `malloc` and the rest, on the kernel's heap. Each block has a header just before what C is given, of
//! where the kernel's allocation starts and how much C asked for, which `free` and `realloc` need and the
//! kernel's `free` doesn't keep. What C gets is aligned to 16, as `max_align_t` asks of any target here.

use crate::errno::{self, code};
use core::ffi::{c_int, c_void};
use core::ptr::NonNull;

const ALIGN: usize = 16;
const HEADER: usize = 16;

#[cfg(CONFIG_HEAP)]
fn kernel_alloc(size: usize) -> Option<NonNull<u8>> {
    hermes::mem::alloc(size, ALIGN).ok()
}

#[cfg(not(CONFIG_HEAP))]
fn kernel_alloc(_size: usize) -> Option<NonNull<u8>> {
    None
}

/// `size` bytes for C, at a multiple of `align`, which is a power of two of at least [`ALIGN`].
fn allocate(size: usize, align: usize) -> *mut c_void {
    let Some(total) = size.max(1).checked_add(HEADER + align - ALIGN) else {
        errno::set(code::ENOMEM);
        return core::ptr::null_mut();
    };
    let Some(base) = kernel_alloc(total) else {
        errno::set(code::ENOMEM);
        return core::ptr::null_mut();
    };
    let base = base.as_ptr();
    let user = (base as usize + HEADER).next_multiple_of(align);
    let user = base.wrapping_add(user - base as usize);
    // SAFETY: `user` is at least HEADER past `base` and within the allocation, and the header's two
    // words, just before it, are too; `user` is aligned to 16 or more, so they're aligned to a word.
    unsafe {
        user.cast::<*mut u8>().sub(2).write(base);
        user.cast::<usize>().sub(1).write(size);
    }
    user.cast()
}

/// # Safety
/// `user` came from [`allocate`] and hasn't been freed.
unsafe fn header(user: *mut c_void) -> (*mut u8, usize) {
    let user = user.cast::<usize>();
    // SAFETY: as the caller says, so the header just before it is the one `allocate` wrote.
    unsafe { (user.cast::<*mut u8>().sub(2).read(), user.sub(1).read()) }
}

#[unsafe(no_mangle)]
extern "C" fn malloc(size: usize) -> *mut c_void {
    allocate(size, ALIGN)
}

#[unsafe(no_mangle)]
extern "C" fn calloc(count: usize, size: usize) -> *mut c_void {
    let Some(total) = count.checked_mul(size) else {
        errno::set(code::ENOMEM);
        return core::ptr::null_mut();
    };
    let memory = allocate(total, ALIGN);
    if !memory.is_null() {
        // SAFETY: `allocate` gave `total` bytes there.
        unsafe { memory.cast::<u8>().write_bytes(0, total) };
    }
    memory
}

/// # Safety
/// `ptr` is null or from this heap and not yet freed, as C's `free` asks.
#[unsafe(no_mangle)]
unsafe extern "C" fn free(ptr: *mut c_void) {
    if ptr.is_null() {
        return;
    }
    // SAFETY: as the caller says.
    let (base, _) = unsafe { header(ptr) };
    #[cfg(CONFIG_HEAP)]
    // SAFETY: `base` is what the kernel's heap gave `allocate`, which is only freed here.
    unsafe {
        hermes::mem::free(NonNull::new_unchecked(base))
    };
    #[cfg(not(CONFIG_HEAP))]
    let _ = base;
}

/// # Safety
/// As for [`free`].
#[unsafe(no_mangle)]
unsafe extern "C" fn realloc(ptr: *mut c_void, size: usize) -> *mut c_void {
    if ptr.is_null() {
        return malloc(size);
    }
    // SAFETY: as the caller says.
    let (_, old) = unsafe { header(ptr) };
    if size <= old && size >= old / 2 {
        return ptr;
    }
    let new = malloc(size);
    if !new.is_null() {
        // SAFETY: both blocks are live and distinct, and each has at least this many bytes.
        unsafe {
            core::ptr::copy_nonoverlapping(ptr.cast::<u8>(), new.cast::<u8>(), old.min(size));
            free(ptr);
        }
    }
    new
}

#[unsafe(no_mangle)]
extern "C" fn aligned_alloc(alignment: usize, size: usize) -> *mut c_void {
    if !alignment.is_power_of_two() {
        errno::set(code::EINVAL);
        return core::ptr::null_mut();
    }
    allocate(size, alignment.max(ALIGN))
}

/// # Safety
/// `out` is somewhere C can write a pointer.
#[unsafe(no_mangle)]
unsafe extern "C" fn posix_memalign(out: *mut *mut c_void, alignment: usize, size: usize) -> c_int {
    if !alignment.is_power_of_two() || !alignment.is_multiple_of(size_of::<*mut c_void>()) {
        return code::EINVAL;
    }
    let memory = allocate(size, alignment.max(ALIGN));
    if memory.is_null() {
        return code::ENOMEM;
    }
    // SAFETY: as the caller says.
    unsafe { out.write(memory) };
    0
}
