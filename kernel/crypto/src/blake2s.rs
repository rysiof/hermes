//! BLAKE2s (RFC 7693), keyed or not, of any output length to 32 bytes: WireGuard's hash and MAC. Written here, as no
//! crate the image has does it; held to RFC 7693 Appendix B and to the reference's keyed vectors.

const IV: [u32; 8] = [
    0x6A09_E667,
    0xBB67_AE85,
    0x3C6E_F372,
    0xA54F_F53A,
    0x510E_527F,
    0x9B05_688C,
    0x1F83_D9AB,
    0x5BE0_CD19,
];

const SIGMA: [[usize; 16]; 10] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
    [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
    [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
    [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
    [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
    [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
    [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
    [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
    [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
];

pub const BLOCK: usize = 64;

/// A hash in progress.
#[derive(Clone)]
pub struct Blake2s {
    h: [u32; 8],
    t: u64,
    buffer: [u8; BLOCK],
    length: usize,
    output: usize,
}

impl Blake2s {
    /// Unkeyed, with an output of `output` bytes, 1 to 32.
    pub fn new(output: usize) -> Self {
        Self::keyed(&[], output)
    }

    /// Keyed by up to 32 bytes, with an output of `output` bytes, 1 to 32.
    pub fn keyed(key: &[u8], output: usize) -> Self {
        assert!((1..=32).contains(&output) && key.len() <= 32);
        let mut h = IV;
        h[0] ^= 0x0101_0000 ^ ((key.len() as u32) << 8) ^ output as u32;
        let mut hash = Self {
            h,
            t: 0,
            buffer: [0; BLOCK],
            length: 0,
            output,
        };
        if !key.is_empty() {
            hash.buffer[..key.len()].copy_from_slice(key);
            hash.length = BLOCK;
        }
        hash
    }

    pub fn update(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            // The last block is compressed by `finish`, with the final flag: a full buffer waits for more first.
            if self.length == BLOCK {
                self.t += BLOCK as u64;
                let block = self.buffer;
                self.compress(&block, false);
                self.length = 0;
            }
            let taken = data.len().min(BLOCK - self.length);
            self.buffer[self.length..self.length + taken].copy_from_slice(&data[..taken]);
            self.length += taken;
            data = &data[taken..];
        }
    }

    /// The hash into `out`, which is as long as the output length.
    pub fn finish_into(mut self, out: &mut [u8]) {
        assert_eq!(out.len(), self.output);
        self.t += self.length as u64;
        self.buffer[self.length..].fill(0);
        let block = self.buffer;
        self.compress(&block, true);
        let mut all = [0u8; 32];
        for (chunk, word) in all.chunks_mut(4).zip(self.h) {
            chunk.copy_from_slice(&word.to_le_bytes());
        }
        out.copy_from_slice(&all[..self.output]);
    }

    fn compress(&mut self, block: &[u8; BLOCK], last: bool) {
        let mut m = [0u32; 16];
        for (word, chunk) in m.iter_mut().zip(block.chunks(4)) {
            *word = u32::from_le_bytes(chunk.try_into().unwrap());
        }
        let mut v = [0u32; 16];
        v[..8].copy_from_slice(&self.h);
        v[8..].copy_from_slice(&IV);
        v[12] ^= self.t as u32;
        v[13] ^= (self.t >> 32) as u32;
        if last {
            v[14] = !v[14];
        }
        for s in &SIGMA {
            g(&mut v, 0, 4, 8, 12, m[s[0]], m[s[1]]);
            g(&mut v, 1, 5, 9, 13, m[s[2]], m[s[3]]);
            g(&mut v, 2, 6, 10, 14, m[s[4]], m[s[5]]);
            g(&mut v, 3, 7, 11, 15, m[s[6]], m[s[7]]);
            g(&mut v, 0, 5, 10, 15, m[s[8]], m[s[9]]);
            g(&mut v, 1, 6, 11, 12, m[s[10]], m[s[11]]);
            g(&mut v, 2, 7, 8, 13, m[s[12]], m[s[13]]);
            g(&mut v, 3, 4, 9, 14, m[s[14]], m[s[15]]);
        }
        for i in 0..8 {
            self.h[i] ^= v[i] ^ v[i + 8];
        }
    }
}

fn g(v: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize, x: u32, y: u32) {
    v[a] = v[a].wrapping_add(v[b]).wrapping_add(x);
    v[d] = (v[d] ^ v[a]).rotate_right(16);
    v[c] = v[c].wrapping_add(v[d]);
    v[b] = (v[b] ^ v[c]).rotate_right(12);
    v[a] = v[a].wrapping_add(v[b]).wrapping_add(y);
    v[d] = (v[d] ^ v[a]).rotate_right(8);
    v[c] = v[c].wrapping_add(v[d]);
    v[b] = (v[b] ^ v[c]).rotate_right(7);
}

/// BLAKE2s-256 of the parts, one after another.
pub fn hash(parts: &[&[u8]]) -> [u8; 32] {
    let mut hash = Blake2s::new(32);
    parts.iter().for_each(|part| hash.update(part));
    let mut out = [0; 32];
    hash.finish_into(&mut out);
    out
}

/// BLAKE2s-128 keyed by `key`, WireGuard's MAC.
pub fn mac(key: &[u8], data: &[u8]) -> [u8; 16] {
    let mut hash = Blake2s::keyed(key, 16);
    hash.update(data);
    let mut out = [0; 16];
    hash.finish_into(&mut out);
    out
}

/// HMAC (RFC 2104) with BLAKE2s-256, WireGuard's HMAC.
pub fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut padded = [0u8; BLOCK];
    if key.len() > BLOCK {
        padded[..32].copy_from_slice(&hash(&[key]));
    } else {
        padded[..key.len()].copy_from_slice(key);
    }
    let mut inner = Blake2s::new(32);
    inner.update(&padded.map(|byte| byte ^ 0x36));
    parts.iter().for_each(|part| inner.update(part));
    let mut inner_hash = [0; 32];
    inner.finish_into(&mut inner_hash);
    let mut outer = Blake2s::new(32);
    outer.update(&padded.map(|byte| byte ^ 0x5c));
    outer.update(&inner_hash);
    let mut out = [0; 32];
    outer.finish_into(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 7693 Appendix B: "abc".
    #[test]
    fn rfc_7693_appendix_b() {
        assert_eq!(
            hash(&[b"abc"]),
            [
                0x50, 0x8C, 0x5E, 0x8C, 0x32, 0x7C, 0x14, 0xE2, 0xE1, 0xA7, 0x2B, 0xA3, 0x4E, 0xEB, 0x45, 0x2F, 0x37,
                0x45, 0x8B, 0x20, 0x9E, 0xD6, 0x3A, 0x29, 0x4D, 0x99, 0x9B, 0x4C, 0x86, 0x67, 0x59, 0x82
            ]
        );
    }

    /// The reference implementation's keyed vectors (blake2s-kat.txt): key 00..1f, inputs 00..n-1. The first, of the
    /// empty input, and the 64-byte one, which is a whole block and nothing more, and 65 bytes, one past.
    #[test]
    fn keyed_vectors_of_the_reference() {
        let key: [u8; 32] = core::array::from_fn(|i| i as u8);
        let input: [u8; 255] = core::array::from_fn(|i| i as u8);
        let digest = |length: usize| {
            let mut hash = Blake2s::keyed(&key, 32);
            // In pieces, to cross the block boundary by update.
            for piece in input[..length].chunks(7) {
                hash.update(piece);
            }
            let mut out = [0; 32];
            hash.finish_into(&mut out);
            out
        };
        let hex = |text: &str| -> [u8; 32] {
            core::array::from_fn(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).unwrap())
        };
        assert_eq!(
            digest(0),
            hex("48a8997da407876b3d79c0d92325ad3b89cbb754d86ab71aee047ad345fd2c49")
        );
        assert_eq!(
            digest(1),
            hex("40d15fee7c328830166ac3f918650f807e7e01e177258cdc0a39b11f598066f1")
        );
        assert_eq!(
            digest(64),
            hex("8975b0577fd35566d750b362b0897a26c399136df07bababbde6203ff2954ed4")
        );
        assert_eq!(
            digest(255),
            hex("3fb735061abc519dfe979e54c1ee5bfad0a9d858b3315bad34bde999efd724dd")
        );
    }
}
