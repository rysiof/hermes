//! Which data channel a connection event is on: Vol 6 Part B 4.5.8. Algorithm #1 hops a fixed distance each event
//! and remaps an unused channel by its index modulo how many are used; #2 is a pseudo-random function of the
//! event counter and the access address, and remaps by scaling.

/// Which of the 37 data channels are in use, a bit each, as CONNECT_IND and LL_CHANNEL_MAP_IND carry it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ChannelMap(pub [u8; 5]);

impl ChannelMap {
    pub const ALL: Self = Self([0xff, 0xff, 0xff, 0xff, 0x1f]);

    pub fn used(&self, channel: u8) -> bool {
        channel < 37 && self.0[channel as usize / 8] & (1 << (channel % 8)) != 0
    }

    pub fn count(&self) -> u8 {
        (0..37).filter(|&c| self.used(c)).count() as u8
    }

    /// The `index`th used channel, counting up from 0.
    pub fn nth(&self, index: u8) -> u8 {
        (0..37).filter(|&c| self.used(c)).nth(index as usize).unwrap_or(0)
    }

    /// Whether it's a map a connection can have: at least two channels, and none above 36. Vol 6 Part B 4.5.8.
    pub fn is_valid(&self) -> bool {
        self.0[4] & 0xe0 == 0 && self.count() >= 2
    }
}

/// Channel selection algorithm #1: the next channel, and `last_unmapped` moved on.
pub fn csa1(last_unmapped: &mut u8, hop: u8, map: &ChannelMap) -> u8 {
    let unmapped = (*last_unmapped + hop) % 37;
    *last_unmapped = unmapped;
    if map.used(unmapped) {
        unmapped
    } else {
        map.nth(unmapped % map.count())
    }
}

/// Algorithm #2's channel identifier: the access address's halves, exclusive-ored.
pub fn channel_identifier(access_address: u32) -> u16 {
    (access_address >> 16) as u16 ^ access_address as u16
}

/// Each byte's bits, reversed.
fn perm(x: u16) -> u16 {
    let [lo, hi] = x.to_le_bytes();
    u16::from_le_bytes([lo.reverse_bits(), hi.reverse_bits()])
}

/// The multiply, add and modulo of the specification.
fn mam(a: u16, b: u16) -> u16 {
    a.wrapping_mul(17).wrapping_add(b)
}

/// Channel selection algorithm #2's channel for event `counter`.
pub fn csa2(counter: u16, channel_id: u16, map: &ChannelMap) -> u8 {
    let mut x = counter ^ channel_id;
    for _ in 0..3 {
        x = mam(perm(x), channel_id);
    }
    let prn_e = x ^ channel_id;
    let unmapped = (prn_e % 37) as u8;
    if map.used(unmapped) {
        unmapped
    } else {
        let index = (u32::from(map.count()) * u32::from(prn_e)) >> 16;
        map.nth(index as u8)
    }
}

/// The radio frequency of a channel index, in MHz above 2400: 37, 38 and 39 are the advertising channels at
/// 2402, 2426 and 2480, and the data channels fill in between, Vol 6 Part B 1.4.1.
pub const fn frequency_offset(channel: u8) -> u8 {
    match channel {
        37 => 2,
        38 => 26,
        39 => 80,
        0..=10 => 4 + 2 * channel,
        _ => 28 + 2 * (channel - 11),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csa2_matches_the_specifications_sample_data() {
        // Vol 6 Part C 3.1: the advertising access address as a connection's, with all channels, then nine.
        let id = channel_identifier(0x8e89_bed6);
        assert_eq!(id, 0x305f);
        let all = ChannelMap::ALL;
        assert_eq!([csa2(1, id, &all), csa2(2, id, &all), csa2(3, id, &all)], [20, 6, 21]);
        let mut nine = ChannelMap([0; 5]);
        for c in [9u8, 10, 21, 22, 23, 33, 34, 35, 36] {
            nine.0[c as usize / 8] |= 1 << (c % 8);
        }
        assert_eq!(nine.count(), 9);
        assert_eq!(
            [csa2(6, id, &nine), csa2(7, id, &nine), csa2(8, id, &nine)],
            [23, 9, 34]
        );
    }

    #[test]
    fn csa1_hops_and_remaps_by_modulo() {
        let all = ChannelMap::ALL;
        let mut last = 0;
        assert_eq!(
            [
                csa1(&mut last, 10, &all),
                csa1(&mut last, 10, &all),
                csa1(&mut last, 10, &all)
            ],
            [10, 20, 30]
        );
        assert_eq!(csa1(&mut last, 10, &all), 3, "40 modulo 37");
        // Only channels 0 to 7: an unmapped 10 is the 10 % 8 = 2nd of them.
        let low = ChannelMap([0xff, 0, 0, 0, 0]);
        let mut last = 0;
        assert_eq!(csa1(&mut last, 10, &low), 2);
        assert_eq!(last, 10, "what's remembered is the unmapped channel");
        assert_eq!(csa1(&mut last, 5, &low), 7, "15 % 8");
        assert_eq!(csa1(&mut last, 5, &low), 4, "20 % 8");
    }

    #[test]
    fn every_used_channel_comes_up_and_no_other() {
        let map = ChannelMap([0x0f, 0x00, 0xf0, 0x00, 0x10]);
        let mut seen = [false; 37];
        let mut last = 0;
        for counter in 0..2000u16 {
            seen[csa2(counter, 0x1234, &map) as usize] = true;
            seen[csa1(&mut last, 7, &map) as usize] = true;
        }
        for c in 0..37u8 {
            assert_eq!(seen[c as usize], map.used(c), "channel {}", c);
        }
    }

    #[test]
    fn maps_and_frequencies() {
        assert!(ChannelMap::ALL.is_valid());
        assert!(!ChannelMap([1, 0, 0, 0, 0]).is_valid());
        assert!(!ChannelMap([0xff, 0, 0, 0, 0x20]).is_valid());
        assert_eq!(
            [frequency_offset(37), frequency_offset(0), frequency_offset(10)],
            [2, 4, 24]
        );
        assert_eq!(
            [
                frequency_offset(38),
                frequency_offset(11),
                frequency_offset(36),
                frequency_offset(39)
            ],
            [26, 28, 78, 80]
        );
    }
}
