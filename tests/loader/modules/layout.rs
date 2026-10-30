//! Exercises what depends on being loaded properly: every kind of data that needs relocating,
//! zeroed memory, and dynamic memory inside the module. Exits with how many checks failed.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

hermes_user::heap!(65536);

static INITIALIZED: AtomicUsize = AtomicUsize::new(0x1234_5678);
static ZEROED: [AtomicUsize; 512] = [const { AtomicUsize::new(0) }; 512];
static STRINGS: [&str; 3] = ["one", "two", "three"];
static POINTER_TO_DATA: &AtomicUsize = &INITIALIZED;
static FUNCTIONS: [fn(usize) -> usize; 2] = [double, triple];

fn double(x: usize) -> usize {
    x * 2
}

fn triple(x: usize) -> usize {
    x * 3
}

trait Shape {
    fn sides(&self) -> usize;
}
struct Triangle;
struct Square;
impl Shape for Triangle {
    fn sides(&self) -> usize {
        3
    }
}
impl Shape for Square {
    fn sides(&self) -> usize {
        4
    }
}

#[inline(never)]
fn choose(square: bool) -> &'static dyn Shape {
    if square { &Square } else { &Triangle }
}

fn main() {
    let mut failures = 0;
    let mut check = |ok: bool| {
        if !ok {
            failures += 1;
        }
    };
    check(INITIALIZED.load(Relaxed) == 0x1234_5678);
    INITIALIZED.store(0x55, Relaxed);
    check(POINTER_TO_DATA.load(Relaxed) == 0x55);
    check(ZEROED.iter().all(|z| z.load(Relaxed) == 0));
    ZEROED[100].store(9, Relaxed);
    check(ZEROED[100].load(Relaxed) == 9);
    check(STRINGS[2] == "three" && STRINGS[0].len() == 3);
    let n = core::hint::black_box(1);
    check(FUNCTIONS[n](5) == 15 && FUNCTIONS[n - 1](5) == 10);
    check(choose(core::hint::black_box(true)).sides() == 4);
    check(choose(core::hint::black_box(false)).sides() == 3);

    let mut text = String::new();
    let _ = write!(text, "{}-{:x}", 12, 255);
    check(text == "12-ff");
    let boxed = Box::new([3u8; 4096]);
    check(boxed.iter().map(|b| *b as usize).sum::<usize>() == 3 * 4096);
    let mut numbers = Vec::new();
    for i in 0..2000u32 {
        numbers.push(i);
    }
    check(numbers.iter().sum::<u32>() == 1_999_000);
    let mut map = BTreeMap::new();
    for i in 0..200u32 {
        map.insert(i, i * i);
    }
    check(map[&150] == 22500);
    drop(numbers);
    drop(map);
    let again = Box::new([1u8; 32768]);
    check(again[32767] == 1);
    hermes_user::exit(failures);
}

hermes_user::app!(name = "layout", stack = 16384, priority = 12, main);
