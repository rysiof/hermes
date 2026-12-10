//! Mesh's security toolbox, Mesh Protocol 3.9: s1, k1 to k4 on AES-CMAC, AES-CCM with a 13-byte nonce and a 4- or
//! 8-byte MIC, the network, application and device nonces, network privacy's obfuscation, and the secure network
//! beacon's authentication value. AES and AES-CMAC are the caller's, as SMP's are (`kernel/crypto`'s), so nothing
//! here is more than arithmetic over them. Keys and blocks are most significant byte first, as the specification
//! writes them, and so are mesh's numbers on air: big-endian, unlike the rest of Bluetooth LE.

use crate::bluetooth::ccm::Aes;

/// AES-128 and AES-CMAC, the two primitives everything here is made of.
#[derive(Clone, Copy)]
pub struct Crypto {
    pub aes: Aes,
    pub cmac: fn(&[u8; 16], &[u8]) -> [u8; 16],
}

impl core::fmt::Debug for Crypto {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Crypto")
    }
}

/// The nonce types of 3.9.5: what keeps a network key's, an application key's and a device key's nonces apart.
pub const NONCE_NETWORK: u8 = 0x00;
pub const NONCE_APPLICATION: u8 = 0x01;
pub const NONCE_DEVICE: u8 = 0x02;

impl Crypto {
    /// s1, 3.9.2.6: AES-CMAC with a key of zeros.
    pub fn s1(&self, m: &[u8]) -> [u8; 16] {
        (self.cmac)(&[0; 16], m)
    }

    /// k1, 3.9.2.7: AES-CMAC by P under a key that's AES-CMAC by N under SALT.
    pub fn k1(&self, n: &[u8], salt: &[u8; 16], p: &[u8]) -> [u8; 16] {
        let t = (self.cmac)(salt, n);
        (self.cmac)(&t, p)
    }

    /// k2, 3.9.2.8: a network key's NID, encryption key and privacy key, for P: 0x00 for the managed flooding
    /// credentials, the only ones here. `p` is at most 16 bytes.
    pub fn k2(&self, n: &[u8; 16], p: &[u8]) -> (u8, [u8; 16], [u8; 16]) {
        let salt = self.s1(b"smk2");
        let t = (self.cmac)(&salt, n);
        let mut m = [0u8; 16 + 16 + 1];
        let mut prev = [0u8; 16];
        let mut out = [[0u8; 16]; 3];
        for (i, o) in out.iter_mut().enumerate() {
            let mut len = 0;
            if i > 0 {
                m[..16].copy_from_slice(&prev);
                len = 16;
            }
            m[len..len + p.len()].copy_from_slice(p);
            len += p.len();
            m[len] = i as u8 + 1;
            prev = (self.cmac)(&t, &m[..len + 1]);
            *o = prev;
        }
        // Of T1, only its last byte's seven bits are in the 263 bits kept.
        (out[0][15] & 0x7f, out[1], out[2])
    }

    /// k3, 3.9.2.9: a network key's network ID, the 64 least significant bits.
    pub fn k3(&self, n: &[u8; 16]) -> [u8; 8] {
        let t = (self.cmac)(&self.s1(b"smk3"), n);
        let full = (self.cmac)(&t, b"id64\x01");
        let mut id = [0u8; 8];
        id.copy_from_slice(&full[8..]);
        id
    }

    /// k4, 3.9.2.10: an application key's AID, the 6 least significant bits.
    pub fn k4(&self, n: &[u8; 16]) -> u8 {
        let t = (self.cmac)(&self.s1(b"smk4"), n);
        (self.cmac)(&t, b"id6\x01")[15] & 0x3f
    }

    /// RFC 3610's CBC-MAC and the counter mode's first block, over `data` as it is: what sealing and opening share.
    fn ccm_mac(&self, key: &[u8; 16], nonce: &[u8; 13], aad: &[u8], data: &[u8], mic_len: usize) -> [u8; 16] {
        let e = |b: &[u8; 16]| (self.aes)(key, b);
        // B0: Adata, M' = (M - 2) / 2, L' = 1 for a 2-byte length.
        let mut b0 = [0u8; 16];
        b0[0] = u8::from(!aad.is_empty()) << 6 | ((mic_len as u8 - 2) / 2) << 3 | 1;
        b0[1..14].copy_from_slice(nonce);
        b0[14..].copy_from_slice(&(data.len() as u16).to_be_bytes());
        let mut x = e(&b0);
        if !aad.is_empty() {
            // The additional data with its 2-byte length in front, in blocks, the last padded with zeros.
            let len = (aad.len() as u16).to_be_bytes();
            let mut block = [0u8; 16];
            block[..2].copy_from_slice(&len);
            let mut fill = 2;
            for &b in aad {
                block[fill] = b;
                fill += 1;
                if fill == 16 {
                    x.iter_mut().zip(&block).for_each(|(a, b)| *a ^= b);
                    x = e(&x);
                    block = [0; 16];
                    fill = 0;
                }
            }
            if fill > 0 {
                x.iter_mut().zip(&block).for_each(|(a, b)| *a ^= b);
                x = e(&x);
            }
        }
        for chunk in data.chunks(16) {
            x.iter_mut().zip(chunk).for_each(|(a, b)| *a ^= b);
            x = e(&x);
        }
        x
    }

    /// The counter mode's keystream over `data`, from counter 1.
    fn ccm_ctr(&self, key: &[u8; 16], nonce: &[u8; 13], data: &mut [u8]) {
        for (i, chunk) in data.chunks_mut(16).enumerate() {
            let s = (self.aes)(key, &Self::ctr_block(nonce, i as u16 + 1));
            chunk.iter_mut().zip(&s).for_each(|(d, k)| *d ^= k);
        }
    }

    fn ctr_block(nonce: &[u8; 13], i: u16) -> [u8; 16] {
        let mut a = [0u8; 16];
        a[0] = 1;
        a[1..14].copy_from_slice(nonce);
        a[14..].copy_from_slice(&i.to_be_bytes());
        a
    }

    /// AES-CCM, 3.9.2.3: encrypts `data` in place and writes its MIC, as long as `mic` is, 4 or 8 bytes.
    pub fn ccm_seal(&self, key: &[u8; 16], nonce: &[u8; 13], aad: &[u8], data: &mut [u8], mic: &mut [u8]) {
        let t = self.ccm_mac(key, nonce, aad, data, mic.len());
        self.ccm_ctr(key, nonce, data);
        let s0 = (self.aes)(key, &Self::ctr_block(nonce, 0));
        for (i, m) in mic.iter_mut().enumerate() {
            *m = t[i] ^ s0[i];
        }
    }

    /// Decrypts `data` in place, if `mic`, 4 or 8 bytes, is its MIC; if it isn't, says so, and puts `data` back as
    /// it was, so that another key can be tried on it.
    pub fn ccm_open(&self, key: &[u8; 16], nonce: &[u8; 13], aad: &[u8], data: &mut [u8], mic: &[u8]) -> bool {
        if mic.len() != 4 && mic.len() != 8 {
            return false;
        }
        self.ccm_ctr(key, nonce, data);
        let t = self.ccm_mac(key, nonce, aad, data, mic.len());
        let s0 = (self.aes)(key, &Self::ctr_block(nonce, 0));
        let diff = mic.iter().enumerate().fold(0u8, |d, (i, m)| d | (m ^ t[i] ^ s0[i]));
        if diff != 0 {
            self.ccm_ctr(key, nonce, data);
        }
        diff == 0
    }

    /// Network privacy, 3.9.7.3: PECB's first six bytes, from the privacy key, the IV index and the privacy random,
    /// the first seven bytes of what follows the obfuscated header. XORing the header with them both obfuscates and
    /// takes it off.
    pub fn pecb(&self, privacy_key: &[u8; 16], iv_index: u32, random: &[u8]) -> [u8; 6] {
        let mut b = [0u8; 16];
        b[5..9].copy_from_slice(&iv_index.to_be_bytes());
        let n = random.len().min(7);
        b[9..9 + n].copy_from_slice(&random[..n]);
        let e = (self.aes)(privacy_key, &b);
        let mut out = [0u8; 6];
        out.copy_from_slice(&e[..6]);
        out
    }
}

/// What a network key is used through, 3.9.6.3: the key, its NID, encryption and privacy keys by k2, its network ID
/// by k3, and its beacon key, `k1(NetKey, s1("nkbk"), "id128" || 0x01)`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct NetKeys {
    pub key: [u8; 16],
    pub nid: u8,
    pub encryption: [u8; 16],
    pub privacy: [u8; 16],
    pub network_id: [u8; 8],
    pub beacon: [u8; 16],
}

impl core::fmt::Debug for NetKeys {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // Not the keys.
        write!(f, "NetKeys {{ nid: {:#04x} }}", self.nid)
    }
}

impl NetKeys {
    pub const NONE: Self = Self {
        key: [0; 16],
        nid: 0,
        encryption: [0; 16],
        privacy: [0; 16],
        network_id: [0; 8],
        beacon: [0; 16],
    };

    pub fn derive(c: &Crypto, key: &[u8; 16]) -> Self {
        let (nid, encryption, privacy) = c.k2(key, &[0]);
        Self {
            key: *key,
            nid,
            encryption,
            privacy,
            network_id: c.k3(key),
            beacon: c.k1(key, &c.s1(b"nkbk"), b"id128\x01"),
        }
    }
}

/// The network nonce, 3.9.5.1: CTL and TTL, SEQ, SRC, two bytes of padding, the IV index.
pub fn network_nonce(ctl_ttl: u8, seq: u32, src: u16, iv_index: u32) -> [u8; 13] {
    let mut n = [0u8; 13];
    n[0] = NONCE_NETWORK;
    n[1] = ctl_ttl;
    n[2..5].copy_from_slice(&seq.to_be_bytes()[1..]);
    n[5..7].copy_from_slice(&src.to_be_bytes());
    n[9..].copy_from_slice(&iv_index.to_be_bytes());
    n
}

/// The application or device nonce, 3.9.5.2 and 3.9.5.3: ASZMIC, the SEQ of the access message (its SeqAuth's
/// low 24 bits), SRC, DST and the IV index.
pub fn access_nonce(kind: u8, aszmic: bool, seq: u32, src: u16, dst: u16, iv_index: u32) -> [u8; 13] {
    let mut n = [0u8; 13];
    n[0] = kind;
    n[1] = u8::from(aszmic) << 7;
    n[2..5].copy_from_slice(&seq.to_be_bytes()[1..]);
    n[5..7].copy_from_slice(&src.to_be_bytes());
    n[7..9].copy_from_slice(&dst.to_be_bytes());
    n[9..].copy_from_slice(&iv_index.to_be_bytes());
    n
}

/// A secure network beacon's authentication value, 3.10.3: the first 8 bytes of AES-CMAC under the beacon key of
/// its flags, network ID and IV index.
pub fn beacon_auth(c: &Crypto, keys: &NetKeys, flags: u8, iv_index: u32) -> [u8; 8] {
    let mut m = [0u8; 13];
    m[0] = flags;
    m[1..9].copy_from_slice(&keys.network_id);
    m[9..].copy_from_slice(&iv_index.to_be_bytes());
    let full = (c.cmac)(&keys.beacon, &m);
    let mut out = [0u8; 8];
    out.copy_from_slice(&full[..8]);
    out
}

/// AES-CMAC, RFC 4493, over the AES block `aes`: for a node whose AES is a chip's, as the nRF52840's ECB is, which
/// `kernel/crypto`'s CMAC, on its own software AES, isn't.
pub fn cmac_with(aes: Aes, key: &[u8; 16], message: &[u8]) -> [u8; 16] {
    let double = |b: [u8; 16]| {
        let v = u128::from_be_bytes(b);
        (v << 1 ^ if v >> 127 == 1 { 0x87 } else { 0 }).to_be_bytes()
    };
    let k1 = double(aes(key, &[0; 16]));
    let k2 = double(k1);
    let blocks = message.len().div_ceil(16).max(1);
    let whole = !message.is_empty() && message.len().is_multiple_of(16);
    let mut x = [0u8; 16];
    for i in 0..blocks {
        let chunk = &message[i * 16..message.len().min(i * 16 + 16)];
        let mut block = [0u8; 16];
        block[..chunk.len()].copy_from_slice(chunk);
        if i + 1 == blocks {
            let k = if whole { k1 } else { k2 };
            if !whole {
                block[chunk.len()] = 0x80;
            }
            block.iter_mut().zip(k).for_each(|(b, k)| *b ^= k);
        }
        x.iter_mut().zip(block).for_each(|(a, b)| *a ^= b);
        x = aes(key, &x);
    }
    x
}

/// TS 27.010's frame check sequence, which PB-ADV's transactions carry, 5.3.1.2: CRC-8 by x^8 + x^2 + x + 1,
/// reflected, from 0xff, and its ones' complement.
pub fn fcs(data: &[u8]) -> u8 {
    let mut crc = 0xffu8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xe0 } else { crc >> 1 };
        }
    }
    0xff - crc
}
