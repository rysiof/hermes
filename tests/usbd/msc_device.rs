//! A USB disk for another machine, on usbredir's controller: a RAM disk the device formats with FAT and puts a
//! file on before the host sees it, and then looks at for the file the host writes, through its own
//! filesystem.
#![no_std]
#![no_main]

use hermes::usbd::{self, Identity, Speed, msc};
use hermes::{fs, println};

fn entry() {
    let mut disk = msc::disk();
    fs::format(&mut disk).unwrap();
    fs::mount("ram", msc::disk()).unwrap();
    fs::write("/ram/DEVICE.TXT", b"written by the device\n").unwrap();
    drop(fs::unmount("ram").unwrap());
    usbd::enable(Identity::zephyr(0x0003, "Hermes RAM disk"), Speed::High).unwrap();
    println!("usbd: enabled");
    while !usbd::wait_configured(1_000) {}
    println!("usbd: configured");
    loop {
        hermes::thread::sleep(200);
        if fs::mount("ram", msc::disk()).is_err() {
            continue;
        }
        let found = fs::read("/ram/HOST.TXT");
        drop(fs::unmount("ram"));
        // The host's write may be under way: its directory entry comes before its data.
        if let Ok(text) = found
            && text.ends_with(b"\n")
        {
            println!(
                "usbd: the host wrote: {}",
                core::str::from_utf8(&text).unwrap_or("?").trim_end()
            );
            break;
        }
    }
    loop {
        hermes::thread::sleep(1_000);
    }
}

hermes::main!(entry);
