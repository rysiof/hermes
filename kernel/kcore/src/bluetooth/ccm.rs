//! The link layer's encryption, Vol 6 Part E: AES-CCM with a 13-byte nonce of a packet counter, the direction and
//! the IV, a 4-byte MIC, and the header's first byte, its NESN, SN and MD masked out, as the additional data. In
//! software, over an AES-128 block that the caller gives: `kernel/crypto`'s, or a chip's own, as the nRF52840's
//! ECB is. Zephyr's controller has the nRF52840's CCM do it instead, which Renode has no model of, so its runs here
//! have one of `tools/qemu_runner/renode/NRF52840_CCM.cs`'s. See docs/DESIGN.md §7.67.
//!
//! Keys and blocks are most significant byte first, as AES takes them; what goes on air, least significant first.

/// AES-128's block cipher: a key and a block, most significant byte first, to the block encrypted.
pub type Aes = fn(&[u8; 16], &[u8; 16]) -> [u8; 16];

pub const MIC_LEN: usize = 4;

/// The highest packet counter, 39 bits: Vol 6 Part E 2.1.
pub const COUNTER_MAX: u64 = (1 << 39) - 1;

/// A session's key and IV: what both ends work out from the LTK, SKD and IV the encryption start procedure agrees.
#[derive(Clone, Copy)]
pub struct Session {
    aes: Aes,
    key: [u8; 16],
    iv: [u8; 8],
}

impl core::fmt::Debug for Session {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // Not the key.
        f.write_str("Session")
    }
}

impl Session {
    /// The session key, SK = e(LTK, SKD), with SKD the slave's SKDs then the master's SKDm, most significant first,
    /// and the IV, the master's IVm then the slave's IVs, least significant first: Vol 6 Part B 5.1.3.1. `skd_m`,
    /// `skd_s`, `iv_m` and `iv_s` are as they go on air, least significant byte first, and `ltk` most significant.
    pub fn new(aes: Aes, ltk: &[u8; 16], skd_m: &[u8; 8], skd_s: &[u8; 8], iv_m: &[u8; 4], iv_s: &[u8; 4]) -> Self {
        let mut skd = [0u8; 16];
        for (i, b) in skd_m.iter().chain(skd_s).enumerate() {
            skd[15 - i] = *b;
        }
        let mut iv = [0u8; 8];
        iv[..4].copy_from_slice(iv_m);
        iv[4..].copy_from_slice(iv_s);
        Self {
            aes,
            key: aes(ltk, &skd),
            iv,
        }
    }

    /// Vol 6 Part E 2.1's nonce: the counter, 39 bits least significant first, the direction bit above them, set for
    /// what the master sends, and the IV.
    fn nonce(&self, counter: u64, from_master: bool) -> [u8; 13] {
        let mut n = [0u8; 13];
        n[..5].copy_from_slice(&(counter & COUNTER_MAX).to_le_bytes()[..5]);
        n[4] |= u8::from(from_master) << 7;
        n[5..].copy_from_slice(&self.iv);
        n
    }

    fn block(&self, flags: u8, nonce: &[u8; 13], last: u16) -> [u8; 16] {
        let mut b = [0u8; 16];
        b[0] = flags;
        b[1..14].copy_from_slice(nonce);
        b[14..].copy_from_slice(&last.to_be_bytes());
        b
    }

    /// The CBC-MAC of `plain` under `header`, and the counter mode's keystream over `data`, which is what's
    /// encrypted or decrypted in place: what both ways need, the MIC as it goes on air returned.
    fn ccm(&self, counter: u64, from_master: bool, header: u8, plain_first: bool, data: &mut [u8]) -> [u8; MIC_LEN] {
        let nonce = self.nonce(counter, from_master);
        let e = |b: &[u8; 16]| (self.aes)(&self.key, b);
        let mac = |plain: &[u8]| {
            // B0: Adata, M' = 1 for a 4-byte MIC, L' = 1 for a 2-byte length.
            let mut x = e(&self.block(0x40 | 1 << 3 | 1, &nonce, plain.len() as u16));
            // The additional data, its length first: one byte.
            x[0] ^= 0;
            x[1] ^= 1;
            x[2] ^= header & 0xe3;
            x = e(&x);
            for chunk in plain.chunks(16) {
                x.iter_mut().zip(chunk).for_each(|(a, b)| *a ^= b);
                x = e(&x);
            }
            x
        };
        let t = if plain_first { Some(mac(data)) } else { None };
        for (i, chunk) in data.chunks_mut(16).enumerate() {
            let s = e(&self.block(1, &nonce, i as u16 + 1));
            chunk.iter_mut().zip(&s).for_each(|(d, k)| *d ^= k);
        }
        let t = t.unwrap_or_else(|| mac(data));
        let s0 = e(&self.block(1, &nonce, 0));
        let mut mic = [0u8; MIC_LEN];
        for (m, (a, b)) in mic.iter_mut().zip(t.iter().zip(&s0)) {
            *m = a ^ b;
        }
        mic
    }

    /// Encrypts a PDU's payload in place, for the header whose first byte is `header`, and returns its MIC.
    pub fn seal(&self, counter: u64, from_master: bool, header: u8, payload: &mut [u8]) -> [u8; MIC_LEN] {
        self.ccm(counter, from_master, header, true, payload)
    }

    /// Decrypts a PDU's payload in place, if `mic` is its MIC; if it isn't, says so, and what's left is garbage.
    pub fn open(&self, counter: u64, from_master: bool, header: u8, payload: &mut [u8], mic: &[u8]) -> bool {
        let want = self.ccm(counter, from_master, header, false, payload);
        // In constant time, though nothing here could be timed by the peer but the whole event.
        let diff = want
            .iter()
            .zip(mic)
            .fold(u8::from(mic.len() != MIC_LEN), |d, (a, b)| d | (a ^ b));
        diff == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use hermes_crypto::aes::encrypt_block as aes;

    /// Vol 6 Part C 1's sample data: its LTK, SKDs, IVs and session key, and its first packet, the master's
    /// LL_START_ENC_RSP, packet counter 0.
    fn sample() -> Session {
        let ltk = [
            0x4c, 0x68, 0x38, 0x41, 0x39, 0xf5, 0x74, 0xd8, 0x36, 0xbc, 0xf3, 0x4e, 0x9d, 0xfb, 0x01, 0xbf,
        ];
        let skd_m = 0xacbd_cedf_e0f1_0213u64.to_le_bytes();
        let skd_s = 0x0213_2435_4657_6879u64.to_le_bytes();
        let iv_m = 0xbadc_ab24u32.to_le_bytes();
        let iv_s = 0xdeaf_babeu32.to_le_bytes();
        Session::new(aes, &ltk, &skd_m, &skd_s, &iv_m, &iv_s)
    }

    #[test]
    fn the_session_key_and_iv_are_the_specifications() {
        let s = sample();
        assert_eq!(
            s.key,
            [
                0x99, 0xad, 0x1b, 0x52, 0x26, 0xa3, 0x7e, 0x3e, 0x05, 0x8e, 0x3b, 0x8e, 0x27, 0xc2, 0xc6, 0x66
            ]
        );
        assert_eq!(s.iv, [0x24, 0xab, 0xdc, 0xba, 0xbe, 0xba, 0xaf, 0xde]);
    }

    #[test]
    fn the_first_packet_is_the_specifications() {
        let s = sample();
        let mut payload = [0x06];
        let mic = s.seal(0, true, 0x0f, &mut payload);
        assert_eq!(payload, [0x9f]);
        assert_eq!(mic, [0xcd, 0xa7, 0xf4, 0x48]);
        assert!(s.open(0, true, 0x0f, &mut payload, &mic));
        assert_eq!(payload, [0x06]);
        // NESN, SN and MD aren't authenticated; LLID is.
        let mut p = [0x9f];
        assert!(s.open(0, true, 0x0f | 0x1c, &mut p, &mic));
        let mut p = [0x9f];
        assert!(!s.open(0, true, 0x0e, &mut p, &mic));
    }

    #[test]
    fn the_wrong_counter_direction_mic_or_byte_is_refused() {
        let s = sample();
        let plain: [u8; 27] = core::array::from_fn(|i| i as u8 * 7);
        let mut data = plain;
        let mic = s.seal(5, false, 0x02, &mut data);
        assert_ne!(data, plain);
        for (counter, master) in [(4, false), (6, false), (5, true)] {
            assert!(!s.open(counter, master, 0x02, &mut data.clone(), &mic));
        }
        let mut bad = mic;
        bad[3] ^= 1;
        assert!(!s.open(5, false, 0x02, &mut data.clone(), &bad));
        let mut flipped = data;
        flipped[20] ^= 0x40;
        assert!(!s.open(5, false, 0x02, &mut flipped, &mic));
        assert!(!s.open(5, false, 0x02, &mut data.clone(), &mic[..3]));
        assert!(s.open(5, false, 0x02, &mut data, &mic));
        assert_eq!(data, plain);
    }

    #[test]
    fn it_is_rfc_3610s_ccm() {
        // The same as kernel/crypto's CCM, which OpenSSL's agrees with, with a 1-byte header as the additional data.
        let s = sample();
        let nonce = s.nonce(0x12_3456_789a, true);
        let ccm = hermes_crypto::ccm::Aes128Ccm::new(&s.key);
        for len in [1usize, 15, 16, 17, 27] {
            let plain: std::vec::Vec<u8> = (0..len).map(|i| (i * 31) as u8).collect();
            let mut ours = plain.clone();
            let mic = s.seal(0x12_3456_789a, true, 0xff, &mut ours);
            let mut theirs = plain.clone();
            let mut tag = [0u8; 4];
            ccm.seal(&nonce, &[0xe3], &mut theirs, &mut tag);
            assert_eq!((ours, mic), (theirs, tag), "{len} bytes");
        }
    }
}
