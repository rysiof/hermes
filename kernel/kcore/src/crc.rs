//! Cyclic redundancy checks, after Zephyr's `lib/crc`, with its names and its way of chaining: a seed
//! goes in, and what comes back can be the seed for the next piece, where it's said to be. Each has
//! the catalogue name of what it computes given the usual seed. They're for accidents, not attackers.
//!
//! The polynomial ones are bitwise, to spend no ROM on tables. The 32-bit ones are a hot path for
//! whoever uses them, and have 16 words of table each, a nibble at a time.

const fn reflected_table(polynomial: u32) -> [u32; 16] {
    let mut table = [0; 16];
    let mut i = 0;
    while i < 16 {
        let mut value = i as u32;
        let mut bit = 0;
        while bit < 4 {
            value = if value & 1 != 0 {
                value >> 1 ^ polynomial
            } else {
                value >> 1
            };
            bit += 1;
        }
        table[i] = value;
        i += 1;
    }
    table
}

const IEEE_TABLE: [u32; 16] = reflected_table(0xedb8_8320);
const CASTAGNOLI_TABLE: [u32; 16] = reflected_table(0x82f6_3b78);

fn run_table(table: &[u32; 16], mut crc: u32, data: &[u8]) -> u32 {
    for byte in data {
        crc = (crc >> 4) ^ table[((crc ^ u32::from(*byte)) & 0xf) as usize];
        crc = (crc >> 4) ^ table[((crc ^ u32::from(*byte >> 4)) & 0xf) as usize];
    }
    crc
}

/// Carries on a CRC-32 from what an earlier piece returned, or 0 to begin.
pub fn crc32_ieee_update(crc: u32, data: &[u8]) -> u32 {
    !run_table(&IEEE_TABLE, !crc, data)
}

/// CRC-32/ISO-HDLC: Ethernet's, zip's and most others'.
pub fn crc32_ieee(data: &[u8]) -> u32 {
    crc32_ieee_update(0, data)
}

/// Carries on a CRC-32C from what an earlier piece returned, or 0 to begin.
pub fn crc32c_update(crc: u32, data: &[u8]) -> u32 {
    !run_table(&CASTAGNOLI_TABLE, !crc, data)
}

/// CRC-32C, or CRC-32/ISCSI, by the Castagnoli polynomial.
pub fn crc32c(data: &[u8]) -> u32 {
    crc32c_update(0, data)
}

/// Any 16-bit CRC with its bits taken most significant first, which needs no final step, so the
/// result is the seed for carrying on.
pub fn crc16(polynomial: u16, seed: u16, data: &[u8]) -> u16 {
    let mut crc = seed;
    for byte in data {
        crc ^= u16::from(*byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                crc << 1 ^ polynomial
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// Any 16-bit CRC with its bits taken least significant first, and `polynomial` given that way too.
pub fn crc16_reflect(polynomial: u16, seed: u16, data: &[u8]) -> u16 {
    let mut crc = seed;
    for byte in data {
        crc ^= u16::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { crc >> 1 ^ polynomial } else { crc >> 1 };
        }
    }
    crc
}

/// Zephyr's `crc16_ccitt`: polynomial 0x1021, reflected. Seed 0 is CRC-16/KERMIT, and seed 0xffff with
/// the result inverted is CRC-16/IBM-SDLC, or X.25.
pub fn crc16_ccitt(seed: u16, data: &[u8]) -> u16 {
    crc16_reflect(0x8408, seed, data)
}

/// Zephyr's `crc16_itu_t`: polynomial 0x1021, not reflected. Seed 0 is CRC-16/XMODEM, and seed 0xffff
/// is what's often called CCITT-FALSE, or CRC-16/IBM-3740.
pub fn crc16_itu_t(seed: u16, data: &[u8]) -> u16 {
    crc16(0x1021, seed, data)
}

/// CRC-16/MODBUS, which Zephyr calls `crc16_ansi`: polynomial 0x8005, reflected, seed 0xffff.
pub fn crc16_ansi(data: &[u8]) -> u16 {
    crc16_reflect(0xa001, 0xffff, data)
}

/// CRC-16/ARC: the same polynomial, seed 0. It's also been called the ANSI one.
pub fn crc16_arc(data: &[u8]) -> u16 {
    crc16_reflect(0xa001, 0, data)
}

/// Any 8-bit CRC, its bits taken most significant first, or if `reflect`, least, with `polynomial`
/// given the same way. The result can be the seed for carrying on.
pub fn crc8(polynomial: u8, seed: u8, reflect: bool, data: &[u8]) -> u8 {
    let mut crc = seed;
    for byte in data {
        crc ^= *byte;
        for _ in 0..8 {
            crc = if reflect {
                if crc & 1 != 0 { crc >> 1 ^ polynomial } else { crc >> 1 }
            } else if crc & 0x80 != 0 {
                crc << 1 ^ polynomial
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// CRC-8/SMBUS with seed 0: polynomial 7, which Zephyr names for CCITT.
pub fn crc8_ccitt(seed: u8, data: &[u8]) -> u8 {
    crc8(0x07, seed, false, data)
}

/// CRC-8/ROHC with seed 0xff.
pub fn crc8_rohc(seed: u8, data: &[u8]) -> u8 {
    crc8(0xe0, seed, true, data)
}

/// CRC-8/MAXIM-DOW with seed 0: Dallas's, for 1-Wire.
pub fn crc8_maxim(seed: u8, data: &[u8]) -> u8 {
    crc8(0x8c, seed, true, data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::vec::Vec;

    /// What every catalogue of CRCs gives for each: its value over these nine digits.
    const CHECK: &[u8] = b"123456789";

    #[test]
    fn check_values_from_the_catalogue() {
        assert_eq!(crc8_ccitt(0, CHECK), 0xf4);
        assert_eq!(crc8_rohc(0xff, CHECK), 0xd0);
        assert_eq!(crc8_maxim(0, CHECK), 0xa1);
        assert_eq!(crc16_ccitt(0, CHECK), 0x2189);
        assert_eq!(!crc16_ccitt(0xffff, CHECK), 0x906e);
        assert_eq!(crc16_itu_t(0, CHECK), 0x31c3);
        assert_eq!(crc16_itu_t(0xffff, CHECK), 0x29b1);
        assert_eq!(crc16_ansi(CHECK), 0x4b37);
        assert_eq!(crc16_arc(CHECK), 0xbb3d);
        assert_eq!(crc32_ieee(CHECK), 0xcbf4_3926);
        assert_eq!(crc32c(CHECK), 0xe306_9283);
    }

    #[test]
    fn other_published_values() {
        assert_eq!(crc32_ieee(b"The quick brown fox jumps over the lazy dog"), 0x414f_a339);
        assert_eq!(crc32_ieee(b""), 0);
        // From RFC 3720, appendix B.4.
        assert_eq!(crc32c(&[0; 32]), 0x8a91_36aa);
        assert_eq!(crc32c(&[0xff; 32]), 0x62a8_ab43);
        let ascending: Vec<u8> = (0..32).collect();
        assert_eq!(crc32c(&ascending), 0x46dd_794e);
        let descending: Vec<u8> = (0..32).rev().collect();
        assert_eq!(crc32c(&descending), 0x113f_db5c);
    }

    fn bitwise_reflected_32(polynomial: u32, data: &[u8]) -> u32 {
        let mut crc = u32::MAX;
        for byte in data {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 { crc >> 1 ^ polynomial } else { crc >> 1 };
            }
        }
        !crc
    }

    fn random_bytes(rng: &mut Rng) -> Vec<u8> {
        (0..rng.below(64)).map(|_| rng.next() as u8).collect()
    }

    #[test]
    fn tables_give_what_doing_it_bit_by_bit_gives() {
        let mut rng = Rng::new(1);
        for _ in 0..2000 {
            let data = random_bytes(&mut rng);
            assert_eq!(crc32_ieee(&data), bitwise_reflected_32(0xedb8_8320, &data));
            assert_eq!(crc32c(&data), bitwise_reflected_32(0x82f6_3b78, &data));
        }
    }

    #[test]
    fn pieces_add_up_to_the_whole() {
        let mut rng = Rng::new(2);
        for _ in 0..2000 {
            let data = random_bytes(&mut rng);
            let cut = rng.below(data.len() as u64 + 1) as usize;
            let (a, b) = data.split_at(cut);
            assert_eq!(crc32_ieee_update(crc32_ieee(a), b), crc32_ieee(&data));
            assert_eq!(crc32c_update(crc32c(a), b), crc32c(&data));
            assert_eq!(crc16_itu_t(crc16_itu_t(0xffff, a), b), crc16_itu_t(0xffff, &data));
            assert_eq!(crc16_ccitt(crc16_ccitt(0, a), b), crc16_ccitt(0, &data));
            assert_eq!(crc8_ccitt(crc8_ccitt(0, a), b), crc8_ccitt(0, &data));
            assert_eq!(crc8_rohc(crc8_rohc(0xff, a), b), crc8_rohc(0xff, &data));
        }
    }

    #[test]
    fn every_single_bit_flip_is_noticed() {
        let mut rng = Rng::new(3);
        for _ in 0..200 {
            let mut data = random_bytes(&mut rng);
            data.insert(0, 0);
            let crc = (
                crc32_ieee(&data),
                crc32c(&data),
                crc16_ansi(&data),
                crc8_ccitt(0, &data),
            );
            for at in 0..data.len() {
                for bit in 0..8 {
                    data[at] ^= 1 << bit;
                    assert_ne!(crc32_ieee(&data), crc.0);
                    assert_ne!(crc32c(&data), crc.1);
                    assert_ne!(crc16_ansi(&data), crc.2);
                    assert_ne!(crc8_ccitt(0, &data), crc.3);
                    data[at] ^= 1 << bit;
                }
            }
        }
    }
}
