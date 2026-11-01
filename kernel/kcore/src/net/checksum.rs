//! The Internet checksum: RFC 1071's one's complement sum of 16-bit words.
//!
//! Nothing here is told how long the data is going to be, so a sum carries across calls only if every
//! part but the last has an even length, which is how all headers are laid out.

use core::net::IpAddr;

/// Adds big-endian words to a running sum, with no carries folded yet. An odd last byte is padded.
pub fn add(mut sum: u64, data: &[u8]) -> u64 {
    let mut words = data.chunks_exact(2);
    for word in &mut words {
        sum += u64::from(u16::from_be_bytes([word[0], word[1]]));
    }
    if let [last] = words.remainder() {
        sum += u64::from(*last) << 8;
    }
    sum
}

/// Folds a running sum to its checksum, which is what goes in a header.
pub fn finish(mut sum: u64) -> u16 {
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// The checksum of one piece of data. Over data that includes a right one, this is 0.
pub fn of(data: &[u8]) -> u16 {
    finish(add(0, data))
}

/// The sum of TCP's, UDP's and ICMPv6's pseudo-header, for either version of IP. Addresses of different
/// versions never occur together, and the second is taken as given by the first's length if they do.
pub fn pseudo_header(src: IpAddr, dst: IpAddr, protocol: u8, length: usize) -> u64 {
    let mut sum = 0;
    match src {
        IpAddr::V4(address) => sum = add(sum, &address.octets()),
        IpAddr::V6(address) => sum = add(sum, &address.octets()),
    }
    match dst {
        IpAddr::V4(address) => sum = add(sum, &address.octets()),
        IpAddr::V6(address) => sum = add(sum, &address.octets()),
    }
    sum + u64::from(protocol) + length as u64
}

/// The checksum of a transport's whole header and data, with its own checksum field as it stands.
pub fn transport(src: IpAddr, dst: IpAddr, protocol: u8, segment: &[u8]) -> u16 {
    finish(add(pseudo_header(src, dst, protocol, segment.len()), segment))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use core::net::Ipv4Addr;

    #[test]
    fn rfc_1071s_example() {
        assert_eq!(of(&[0x00, 0x01, 0xf2, 0x03, 0xf4, 0xf5, 0xf6, 0xf7]), !0xddf2);
    }

    #[test]
    fn a_header_from_the_wild_checks_out() {
        // An IPv4 header as captured, with its checksum in it.
        let header = [
            0x45, 0x00, 0x00, 0x73, 0x00, 0x00, 0x40, 0x00, 0x40, 0x11, 0xb8, 0x61, 0xc0, 0xa8, 0x00, 0x01, 0xc0, 0xa8,
            0x00, 0xc7,
        ];
        assert_eq!(of(&header), 0);
        let mut cleared = header;
        cleared[10..12].fill(0);
        assert_eq!(of(&cleared), 0xb861);
    }

    #[test]
    fn an_odd_length_is_padded_with_a_zero() {
        assert_eq!(of(&[1, 2, 3]), of(&[1, 2, 3, 0]));
    }

    #[test]
    fn the_empty_sum_is_all_ones() {
        assert_eq!(of(&[]), 0xffff);
    }

    #[test]
    fn a_sum_of_long_data_folds_all_its_carries() {
        assert_eq!(of(&[0xff; 65536]), 0);
        assert_eq!(finish(0xffff_ffff_ffff), 0);
    }

    #[test]
    fn any_single_changed_word_shows() {
        let mut rng = Rng::new(1);
        for _ in 0..2000 {
            let mut data: std::vec::Vec<u8> = (0..2 + 2 * rng.below(50) as usize).map(|_| rng.next() as u8).collect();
            let sum = of(&data);
            data.extend_from_slice(&sum.to_be_bytes());
            assert_eq!(of(&data), 0);
            let at = rng.below(data.len() as u64 - 2) as usize & !1;
            let before = [data[at], data[at + 1]];
            let change = 1 + rng.below(0xfffe) as u16;
            let word = u16::from_be_bytes(before).wrapping_add(change);
            data[at..at + 2].copy_from_slice(&word.to_be_bytes());
            // 0x0000 and 0xffff are the same in one's complement: the one thing it can't see.
            if word != 0 && word != 0xffff && u16::from_be_bytes(before) != 0 && u16::from_be_bytes(before) != 0xffff {
                assert_ne!(of(&data), 0);
            }
        }
    }

    #[test]
    fn the_pseudo_header_counts_every_field() {
        let a = IpAddr::V4(Ipv4Addr::new(10, 0, 2, 15));
        let b = IpAddr::V4(Ipv4Addr::new(10, 0, 2, 2));
        let c = IpAddr::V4(Ipv4Addr::new(10, 0, 2, 3));
        let base = transport(a, b, 6, &[1, 2, 3, 4]);
        assert_ne!(base, transport(a, c, 6, &[1, 2, 3, 4]));
        assert_ne!(base, transport(c, b, 6, &[1, 2, 3, 4]));
        assert_ne!(base, transport(a, b, 17, &[1, 2, 3, 4]));
        assert_ne!(base, transport(a, b, 6, &[1, 2, 3, 4, 0, 0]));
    }
}
