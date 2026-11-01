//! QEMU's `virtio-gpu`, in the 2D commands that it has, and what's on its screen as QEMU itself sees it, by
//! `screendump`. What's read back has been through the device and QEMU's display to get there.
#![no_std]
#![no_main]

use core::cell::UnsafeCell;
use hermes::display::{self, Display, DisplayError, PixelFormat, Rect};
use hermes_drivers::display::DisplayRef;
use hermes_drivers::display::virtio_gpu::virtio_gpu0::SCREEN;

const WIDTH: u32 = 64;
const HEIGHT: u32 = 32;

fn screen() -> DisplayRef {
    display::get("screen0").expect("it should have found it")
}

fn pixel(red: u8, green: u8, blue: u8) -> [u8; 4] {
    [blue, green, red, 0]
}

/// For the bench to write three bytes in: red, green, blue.
struct Answer(UnsafeCell<[u8; 4]>);
// SAFETY: only the test thread and the bench touch it, one after the other.
unsafe impl Sync for Answer {}
static ANSWER: Answer = Answer(UnsafeCell::new([0; 4]));

fn on_the_screen(x: u32, y: u32) -> [u8; 3] {
    let address = ANSWER.0.get();
    hermes::test::bench("screen", format_args!("{:#x} {} {}", address as usize, x, y));
    // SAFETY: the bench has finished, and as a read of memory it may have changed, it's volatile.
    let bytes = unsafe { address.read_volatile() };
    [bytes[0], bytes[1], bytes[2]]
}

fn fill(rect: Rect, color: [u8; 4]) {
    let mut row = [0; (WIDTH * HEIGHT * 4) as usize];
    for chunk in row.chunks_exact_mut(4) {
        chunk.copy_from_slice(&color);
    }
    screen().write(rect, rect.width, &row).unwrap();
}

const WHOLE: Rect = Rect {
    x: 0,
    y: 0,
    width: WIDTH,
    height: HEIGHT,
};

hermes::ktest! {
    fn it_says_its_size_and_format() {
        let capabilities = screen().capabilities();
        assert_eq!((capabilities.width, capabilities.height), (WIDTH, HEIGHT));
        assert_eq!(capabilities.format, PixelFormat::Xrgb8888);
    }

    fn the_device_has_a_scanout_of_the_size_it_was_told() {
        assert_eq!(SCREEN.scanout(), Ok(Some((800, 600))));
    }

    fn a_filled_screen_is_that_colour_everywhere_as_qemu_sees_it() {
        fill(WHOLE, pixel(10, 200, 30));
        assert_eq!(on_the_screen(0, 0), [10, 200, 30]);
        assert_eq!(on_the_screen(WIDTH - 1, 0), [10, 200, 30]);
        assert_eq!(on_the_screen(0, HEIGHT - 1), [10, 200, 30]);
        assert_eq!(on_the_screen(WIDTH - 1, HEIGHT - 1), [10, 200, 30]);
    }

    fn a_rectangle_goes_where_it_says_and_leaves_the_rest_alone() {
        fill(WHOLE, pixel(1, 2, 3));
        fill(Rect { x: 10, y: 5, width: 4, height: 2 }, pixel(200, 0, 100));
        assert_eq!(on_the_screen(10, 5), [200, 0, 100]);
        assert_eq!(on_the_screen(13, 6), [200, 0, 100]);
        assert_eq!(on_the_screen(9, 5), [1, 2, 3]);
        assert_eq!(on_the_screen(14, 5), [1, 2, 3]);
        assert_eq!(on_the_screen(10, 4), [1, 2, 3]);
        assert_eq!(on_the_screen(10, 7), [1, 2, 3]);
    }

    fn rows_of_a_buffer_with_a_longer_pitch_are_taken_from_where_they_are() {
        fill(WHOLE, pixel(0, 0, 0));
        // Two pixels a row, from a buffer of four a row: the rest should go nowhere.
        let mut buffer = [0u8; 4 * 4 * 2];
        for (index, chunk) in buffer.chunks_exact_mut(4).enumerate() {
            chunk.copy_from_slice(&pixel(index as u8 * 10, 0, 0));
        }
        screen().write(Rect { x: 0, y: 0, width: 2, height: 2 }, 4, &buffer).unwrap();
        assert_eq!(on_the_screen(0, 0), [0, 0, 0]);
        assert_eq!(on_the_screen(1, 0), [10, 0, 0]);
        assert_eq!(on_the_screen(0, 1), [40, 0, 0]);
        assert_eq!(on_the_screen(1, 1), [50, 0, 0]);
    }

    fn writing_off_the_screen_or_from_too_little_is_refused() {
        assert_eq!(screen().write(Rect { x: WIDTH, y: 0, width: 1, height: 1 }, 1, &[0; 4]), Err(DisplayError::OutOfBounds));
        assert_eq!(screen().write(Rect { x: 0, y: 0, width: 1, height: 1 }, 1, &[0; 3]), Err(DisplayError::OutOfBounds));
    }

    fn blanking_takes_it_off_and_back_as_it_was() {
        fill(WHOLE, pixel(9, 8, 7));
        screen().set_blanking(true).unwrap();
        assert_ne!(on_the_screen(0, 0), [9, 8, 7]);
        screen().set_blanking(false).unwrap();
        assert_eq!(on_the_screen(0, 0), [9, 8, 7]);
    }
}

hermes::ktest_main!("display_gpu");
