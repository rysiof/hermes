//! A USB device for another machine: DFU on usbredir's controller, whose bus is the board's second UART,
//! started in the run-time mode, which the host's DFU_DETACH and bus reset end. In the DFU mode its one
//! image is the secondary slot: a download is
//! written there by `flash_img` and its hash checked, after which the bootloader is asked for it, as an
//! application does on Zephyr's DFU_DOWNLOAD_COMPLETED. It goes on answering, for an upload of what came.
#![no_std]
#![no_main]

use hermes::println;
use hermes::usbd::{self, Identity, Speed};

fn entry() {
    usbd::enable(Identity::zephyr(0x0003, "Hermes DFU"), Speed::High).unwrap();
    println!("dfu: enabled, in the DFU mode {}", usbd::dfu::is_dfu_mode());
    while !usbd::wait_configured(1_000) {}
    println!("usbd: configured at address {:?}", usbd::address());
    while !usbd::dfu::is_dfu_mode() {
        hermes::time::sleep(10);
    }
    println!("dfu: detached, and in the DFU mode after the reset");
    let image = loop {
        if let Some(image) = usbd::dfu::wait_downloaded(1_000) {
            break image;
        }
    };
    let version = image.header.version;
    println!(
        "dfu: image {}.{}.{} of {} bytes checked, hash {:02x}{:02x}{:02x}{:02x}...",
        version.major,
        version.minor,
        version.revision,
        image.size,
        image.hash[0],
        image.hash[1],
        image.hash[2],
        image.hash[3]
    );
    match hermes::dfu::mcuboot::request_upgrade(false) {
        Ok(()) => println!("dfu: the bootloader is asked for it at the next boot"),
        Err(error) => println!("dfu: FAIL asking the bootloader: {:?}", error),
    }
    let swap = hermes::dfu::mcuboot::swap_type();
    println!("dfu: the next boot will {:?}", swap);
    loop {
        hermes::time::sleep(1_000);
        let counts = usbd::dfu::counts();
        println!(
            "dfu: {} blocks written, {} bytes, {} read, {} downloads, {} errors, {:?}",
            counts.blocks_written,
            counts.bytes_written,
            counts.blocks_read,
            counts.downloads,
            counts.errors,
            usbd::dfu::state()
        );
    }
}

hermes::main!(entry);
