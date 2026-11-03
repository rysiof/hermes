//! An image with no TLS, to measure the others against.
#![no_std]
#![no_main]

fn entry() {
    hermes::exit(hermes::ExitCode::Success);
}

hermes::main!(entry);
