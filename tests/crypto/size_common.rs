// What size_client and size_both share: everything a connection can do is reached, with inputs through
// `black_box`, so that nothing's folded away for being known.

extern crate alloc;

use alloc::boxed::Box;
use hermes_crypto::tls::{Buffers, ClientConfig, Connection};

fn reach<const SERVER: bool>(connection: &mut Connection<'_, Box<[u8]>, SERVER>) {
    let input = core::hint::black_box(&[0u8; 64][..]);
    let _ = connection.receive(input);
    let _ = connection.write(input);
    let _ = connection.read(&mut [0; 16]);
    let _ = connection.update_keys(true);
    connection.close();
    core::hint::black_box(connection.outgoing());
}

fn buffers() -> Buffers<Box<[u8]>> {
    use alloc::vec;
    Buffers {
        rx: vec![0; 1024].into_boxed_slice(),
        tx: vec![0; 1024].into_boxed_slice(),
        hs: vec![0; 1024].into_boxed_slice(),
    }
}

fn client<const SERVER: bool>() {
    let config = ClientConfig::new(core::hint::black_box("peer.test"), hermes_test_certs::ANCHORS);
    if let Ok(mut client) = Connection::<_, SERVER>::client(config, core::hint::black_box([1; 64]), buffers()) {
        reach(&mut client);
    }
}
