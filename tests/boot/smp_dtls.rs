//! MCUmgr over DTLS (`MCUMGR_TRANSPORT_UDP_DTLS`), on QEMU's user network with an address by DHCP, under the
//! bootloader: the PSK added under the transport's tag, as Zephyr has the application do, then the server on
//! a thread of its own, and "exit" on the console to end the run. See smp_dtls.py and DESIGN.md §7.69.
#![no_std]
#![no_main]

use hermes::dfu::{PRIMARY, mcuboot};
use hermes::net::tls_credentials::{self, CredentialType};
use hermes::time::Timeout;
use hermes::{ExitCode, println};

/// What smp_dtls.py gives `openssl s_client`.
static PSK: [u8; 16] = *b"MCUmgr's PSK key";

hermes::thread!(SERVER, stack = 32768, priority = 12, serve);

fn serve() {
    hermes::mcumgr::udp::serve();
}

fn entry() {
    let header = mcuboot::read_bank_header(PRIMARY).expect("run from the primary slot");
    let confirmed = mcuboot::is_img_confirmed().unwrap_or(false);
    println!(
        "dtls: running {}, {}",
        header.version,
        if confirmed { "confirmed" } else { "on trial" }
    );
    let tag = hermes_config::MCUMGR_TRANSPORT_UDP_DTLS_TLS_TAG;
    tls_credentials::add(tag, CredentialType::Psk, &PSK).unwrap();
    tls_credentials::add(tag, CredentialType::PskId, b"mcumgr-host").unwrap();
    // A certificate and its key too, which mustn't let a client with no PSK in: see smp_dtls.py.
    tls_credentials::add(tag, CredentialType::PublicCertificate, hermes_test_certs::SERVER_P256).unwrap();
    tls_credentials::add(tag, CredentialType::PrivateKey, hermes_test_certs::SERVER_P256_KEY).unwrap();
    let interface = hermes::net::attach("eth0").unwrap();
    interface.start_dhcp().unwrap();
    let config = interface.wait_for_ipv4(Timeout::from_millis(30_000)).unwrap();
    SERVER.start();
    println!("dtls: SMP on {}:{}", config.address, hermes::mcumgr::udp::PORT);
    let mut line = [0u8; 8];
    let mut length = 0;
    loop {
        let Ok(byte) = hermes::console::input::read(Timeout::Forever) else {
            continue;
        };
        if byte == b'\n' || byte == b'\r' {
            if &line[..length] == b"exit" {
                println!("dtls: done");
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
