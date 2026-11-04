//! MCUmgr over UDP, on QEMU's user network with an address by DHCP, under the bootloader: the server on a
//! thread of its own, and "exit" on the console to end the run. See smp_udp.py.
#![no_std]
#![no_main]

use hermes::dfu::{PRIMARY, mcuboot};
use hermes::time::Timeout;
use hermes::{ExitCode, println};

hermes::thread!(SERVER, stack = 16384, priority = 12, serve);

fn serve() {
    hermes::mcumgr::udp::serve();
}

fn entry() {
    let header = mcuboot::read_bank_header(PRIMARY).expect("run from the primary slot");
    let confirmed = mcuboot::is_img_confirmed().unwrap_or(false);
    println!(
        "udp: running {}, {}",
        header.version,
        if confirmed { "confirmed" } else { "on trial" }
    );
    let interface = hermes::net::attach("eth0").unwrap();
    interface.start_dhcp().unwrap();
    let config = interface.wait_for_ipv4(Timeout::from_millis(30_000)).unwrap();
    SERVER.start();
    println!("udp: SMP on {}:{}", config.address, hermes::mcumgr::udp::PORT);
    let mut line = [0u8; 8];
    let mut length = 0;
    loop {
        let Ok(byte) = hermes::console::input::read(Timeout::Forever) else {
            continue;
        };
        if byte == b'\n' || byte == b'\r' {
            if &line[..length] == b"exit" {
                println!("udp: done");
                hermes::exit(ExitCode::Success);
            }
            length = 0;
        } else if length < line.len() {
            line[length] = byte;
            length += 1;
        }
    }
}

hermes::main!(entry);
