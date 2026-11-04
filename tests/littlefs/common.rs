// What the images and `disk_peer.py` agree on, `include!`d by each image.

/// The bytes a test file holds, the same as `pattern` in `disk_peer.py`.
fn pattern(seed: u32, length: usize) -> alloc::vec::Vec<u8> {
    (0..length as u32)
        .map(|i| (i.wrapping_mul(7) ^ seed.wrapping_mul(131) ^ (i >> 8)) as u8)
        .collect()
}
