//! The other machine for `tests/ivshmem:plain`: on the same memory, by `ivshmem-plain`, it writes its pattern,
//! waits for the test's, and checks it word by word.
#![no_std]
#![no_main]

use hermes::println;

include!("shared.rs");

fn entry() {
    let ivshmem = hermes::ivshmem::get("ivshmem0").expect("no ivshmem");
    let (address, size) = ivshmem.mem();
    println!(
        "shared memory at {address:#x}, {size} bytes, {} vectors",
        ivshmem.vectors()
    );
    for i in 0..WORDS {
        ivshmem.write32(PEER_PATTERN + 4 * i, peer_word(i));
    }
    ivshmem.write32(PEER_WROTE, DONE);
    println!("wrote its pattern");
    if !wait_for(ivshmem, TEST_WROTE, DONE, 60_000) {
        panic!("the test never wrote its pattern");
    }
    for i in 0..WORDS {
        let word = ivshmem.read32(TEST_PATTERN + 4 * i);
        assert_eq!(word, Some(test_word(i)), "the test's word {i}");
    }
    ivshmem.write32(PEER_SAW, DONE);
    println!("saw the test's pattern");
    loop {
        hermes::time::sleep(1000);
    }
}

hermes::main!(entry);
