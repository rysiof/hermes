//! The bootloader: MCUboot's job, in Hermes. At each boot it finishes a swap that the power cut short, or
//! starts one the slots' trailers ask for if the secondary's image is signed by the key, then loads the
//! primary's image into RAM, checks it there and starts it. If nothing may run, it says so and stops.
//!
//! What it prints is for people and for tests, which lose power at its lines: see `tests/boot`.
//!
//!     bazel run //boot/mcuboot:mcuboot_qemu_arm64    # with the board's flash, it boots what's in it
#![no_std]
#![no_main]

use hermes::dfu::SwapType;
use hermes::dfu::bootloader::{self, Event};
use hermes::println;
use hermes_dfu::swap::Event as Swap;

fn kind(kind: SwapType) -> &'static str {
    match kind {
        SwapType::None => "none",
        SwapType::Test => "test",
        SwapType::Perm => "perm",
        SwapType::Revert => "revert",
    }
}

struct Hex<'a>(&'a [u8]);

impl core::fmt::Display for Hex<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

fn say(event: Event) {
    match event {
        Event::Swap(Swap::Requested(swap)) => println!("mcuboot: swap type: {}", kind(swap)),
        Event::Swap(Swap::Rejected(error)) => println!("mcuboot: secondary image refused: {error:?}; erased"),
        Event::Swap(Swap::RevertImpossible(error)) => println!("mcuboot: nothing to revert to: {error:?}"),
        Event::Swap(Swap::Started {
            kind: swap,
            sectors,
            seq,
        }) => {
            println!("mcuboot: swap {seq} ({}) of {sectors} sectors starting", kind(swap))
        }
        Event::Swap(Swap::Resumed {
            kind: swap,
            sectors,
            seq,
            step,
            steps,
        }) => {
            println!(
                "mcuboot: swap {seq} ({}) of {sectors} sectors resumed at step {step} of {steps}",
                kind(swap)
            )
        }
        Event::Swap(Swap::Step { step, steps }) => println!("mcuboot: step {step} of {steps}"),
        Event::Swap(Swap::Finished(swap)) => println!("mcuboot: swap ({}) done", kind(swap)),
        Event::Booting { header, hash } => println!(
            "mcuboot: booting {} at {:#x}, {} bytes, hash {}",
            header.version,
            header.load_addr,
            header.img_size,
            Hex(&hash)
        ),
    }
}

fn entry() {
    println!(
        "*** Hermes MCUboot-compatible bootloader, key {} ***",
        Hex(&bootloader::PUBLIC_KEY[..4])
    );
    let failure = bootloader::boot(&mut say);
    println!("mcuboot: nothing to boot: {failure:?}");
    // As MCUboot's panic: nothing more is done until something resets the machine.
    loop {
        hermes::time::sleep(1000);
    }
}

hermes::main!(entry);
