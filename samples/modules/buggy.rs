//! An app with a wild pointer. On the simulator nothing stops it, so it doesn't try there.
#![no_std]
#![no_main]

fn main() {
    hermes_user::uprintln!("[buggy] about to follow a wild pointer");
    if !cfg!(target_os = "linux") {
        let wild = (usize::MAX - 0xfff) as *const u32;
        // SAFETY: not at all. That's the bug.
        let _ = unsafe { wild.read_volatile() };
    }
}

hermes_user::app!(name = "buggy", stack = 8192, priority = 12, main);
