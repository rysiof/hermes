//! An image with all of a TLS client in it and no server, to see what that adds to `size_none`.
#![no_std]
#![no_main]

include!("size_common.rs");

fn entry() {
    client::<false>();
    hermes::exit(hermes::ExitCode::Success);
}

hermes::main!(entry);
