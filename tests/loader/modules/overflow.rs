//! Overflows its stack.
#![no_std]
#![no_main]

#[inline(never)]
#[allow(unconditional_recursion)]
fn recurse(depth: usize) -> usize {
    let mut frame = [depth; 64];
    core::hint::black_box(&mut frame);
    recurse(depth + 1) + frame[depth % 64]
}

fn main() {
    let _ = recurse(0);
}

hermes_user::app!(name = "overflow", stack = 4096, priority = 12, main);
