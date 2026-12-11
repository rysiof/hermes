//! What survives a warm reset: a checksummed block of RAM the boot code doesn't clear.
//!
//! All of it is words in a slice, so nothing here knows where the block really is. On a cold
//! boot the block holds whatever RAM powered up with, so nothing in it is believed until the
//! magic number, the size and the checksum all agree.
//!
//! | Word | Holds |
//! |---|---|
//! | 0 | [`MAGIC`] |
//! | 1 | Warm boots since the last cold one |
//! | 2 | What the image asked for just before resetting |
//! | 3.. | The application's data |
//! | last | CRC-32 of everything before it, which a block of another size won't have there |

const MAGIC: u32 = 0x4852_4d31;
/// Left by a cold reboot, in a block that's otherwise wiped: a cold reset is free to lose RAM,
/// but on boards where it doesn't this tells a requested reset from a power cycle.
const COLD_MARK: u32 = 0x434f_4c44;

const WORD_MAGIC: usize = 0;
const WORD_BOOTS: usize = 1;
const WORD_REQUEST: usize = 2;
const HEADER_WORDS: usize = 3;

/// The smallest usable block: a header and a checksum, with no room for application data.
pub const MIN_WORDS: usize = HEADER_WORDS + 1;

const REQUEST_NONE: u32 = 0;
const REQUEST_WARM: u32 = 1;

/// Whether RAM was believed to have survived.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BootKind {
    /// Nothing from before can be trusted.
    Cold,
    /// The retained block was intact, so this follows a reset that kept RAM.
    Warm,
}

/// Why the machine started, as well as can be told. None of the QEMU machines has a register
/// that says, so it comes entirely from what the retained block holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BootReason {
    /// The block held nothing recognisable: power was applied.
    PowerOn,
    /// The block was recognisable, but failed its checksum: RAM got damaged, or power was lost
    /// for long enough to lose some of it. Nothing in it is kept.
    Damaged,
    /// `sys_reboot(Warm)`.
    SoftwareWarm,
    /// `sys_reboot(Cold)`, on a board whose cold reset left the mark in RAM.
    SoftwareCold,
    /// The block was intact and the image hadn't asked: something else reset the machine,
    /// such as a watchdog, a debugger or a reset button.
    Unexplained,
}

/// What a boot found.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BootInfo {
    pub kind: BootKind,
    pub reason: BootReason,
    /// Warm boots since the last cold boot.
    pub warm_boots: u32,
}

/// CRC-32 (IEEE) of words, least significant byte first. Never inlined: into `on_boot` it costs the 8 KB boards
/// 800 bytes of flash, which a change of how this crate is split into codegen units once did unseen (§7.76).
#[inline(never)]
pub fn crc32(words: &[u32]) -> u32 {
    words
        .iter()
        .fold(0, |crc, word| crate::crc::crc32_ieee_update(crc, &word.to_le_bytes()))
}

fn seal(block: &mut [u32]) {
    let last = block.len() - 1;
    block[last] = crc32(&block[..last]);
}

/// True if the block's header and checksum agree.
pub fn is_valid(block: &[u32]) -> bool {
    let Some((crc, body)) = block.split_last() else {
        return false;
    };
    block.len() >= MIN_WORDS && body[WORD_MAGIC] == MAGIC && crc32(body) == *crc
}

fn format(block: &mut [u32]) {
    block.fill(0);
    block[WORD_MAGIC] = MAGIC;
    seal(block);
}

fn is_cold_marked(block: &[u32]) -> bool {
    block.len() >= 2 && block[0] == COLD_MARK && block[1] == !COLD_MARK
}

/// Decides what kind of boot this is, and leaves the block valid for the rest of this run.
pub fn on_boot(block: &mut [u32]) -> BootInfo {
    assert!(block.len() >= MIN_WORDS, "retained block too small");
    if is_valid(block) {
        let reason = match block[WORD_REQUEST] {
            REQUEST_WARM => BootReason::SoftwareWarm,
            _ => BootReason::Unexplained,
        };
        block[WORD_BOOTS] = block[WORD_BOOTS].wrapping_add(1);
        block[WORD_REQUEST] = REQUEST_NONE;
        seal(block);
        return BootInfo {
            kind: BootKind::Warm,
            reason,
            warm_boots: block[WORD_BOOTS],
        };
    }
    let reason = if is_cold_marked(block) {
        BootReason::SoftwareCold
    } else if block[WORD_MAGIC] == MAGIC {
        BootReason::Damaged
    } else {
        BootReason::PowerOn
    };
    format(block);
    BootInfo {
        kind: BootKind::Cold,
        reason,
        warm_boots: 0,
    }
}

/// Call just before a warm reset, so the next boot can say why it happened.
pub fn request_warm(block: &mut [u32]) {
    block[WORD_REQUEST] = REQUEST_WARM;
    seal(block);
}

/// Call just before a cold reset. Everything retained goes, as it would with the power off.
pub fn request_cold(block: &mut [u32]) {
    block.fill(0);
    block[0] = COLD_MARK;
    block[1] = !COLD_MARK;
}

fn data_range(block: &[u32]) -> core::ops::Range<usize> {
    HEADER_WORDS..block.len() - 1
}

/// How many bytes of application data a block holds.
pub fn capacity(block: &[u32]) -> usize {
    data_range(block).len() * 4
}

/// Copies application data out. `None` if the range goes beyond the block.
pub fn read(block: &[u32], offset: usize, out: &mut [u8]) -> Option<()> {
    let end = offset.checked_add(out.len())?;
    if end > capacity(block) {
        return None;
    }
    let data = &block[data_range(block)];
    for (i, byte) in out.iter_mut().enumerate() {
        let at = offset + i;
        *byte = data[at / 4].to_le_bytes()[at % 4];
    }
    Some(())
}

/// Copies application data in and reseals the block. `None`, with nothing changed, if the
/// range goes beyond the block.
pub fn write(block: &mut [u32], offset: usize, bytes: &[u8]) -> Option<()> {
    let end = offset.checked_add(bytes.len())?;
    if end > capacity(block) {
        return None;
    }
    let range = data_range(block);
    let data = &mut block[range];
    for (i, byte) in bytes.iter().enumerate() {
        let at = offset + i;
        let mut word = data[at / 4].to_le_bytes();
        word[at % 4] = *byte;
        data[at / 4] = u32::from_le_bytes(word);
    }
    seal(block);
    Some(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_checksum_is_the_standard_one() {
        // A board can't tell, as what seals a block is what checks it. What's in retained RAM from
        // an older image would be found damaged, so this has to stay as it is.
        let words = [u32::from_le_bytes(*b"1234"), u32::from_le_bytes(*b"5678")];
        assert_eq!(super::crc32(&words), 0x9ae0_daaf);
    }

    use super::*;
    use crate::testutil::Rng;
    use std::vec;
    use std::vec::Vec;

    const WORDS: usize = 16;

    #[test]
    fn crc_matches_a_known_value() {
        // CRC-32 of "123456789" padded to whole words would differ, so this uses one that fits:
        // the bytes 0x00 0x00 0x00 0x00, whose CRC-32 is well known.
        assert_eq!(crc32(&[0]), 0x2144_df1c);
    }

    #[test]
    fn zeroed_ram_is_a_power_on() {
        let mut block = [0; WORDS];
        let info = on_boot(&mut block);
        assert_eq!(info.kind, BootKind::Cold);
        assert_eq!(info.reason, BootReason::PowerOn);
        assert_eq!(info.warm_boots, 0);
        assert!(is_valid(&block));
    }

    #[test]
    fn a_warm_request_survives_and_counts() {
        let mut block = [0; WORDS];
        on_boot(&mut block);
        write(&mut block, 3, b"kept").unwrap();
        request_warm(&mut block);
        let info = on_boot(&mut block);
        assert_eq!(info.kind, BootKind::Warm);
        assert_eq!(info.reason, BootReason::SoftwareWarm);
        assert_eq!(info.warm_boots, 1);
        let mut out = [0; 4];
        read(&block, 3, &mut out).unwrap();
        assert_eq!(&out, b"kept");
    }

    #[test]
    fn a_reset_nobody_asked_for_is_unexplained() {
        let mut block = [0; WORDS];
        on_boot(&mut block);
        request_warm(&mut block);
        on_boot(&mut block);
        // No request this time, and the last one mustn't still count.
        let info = on_boot(&mut block);
        assert_eq!(info.kind, BootKind::Warm);
        assert_eq!(info.reason, BootReason::Unexplained);
        assert_eq!(info.warm_boots, 2);
    }

    #[test]
    fn a_cold_request_forgets_everything_and_says_so() {
        let mut block = [0; WORDS];
        on_boot(&mut block);
        write(&mut block, 0, b"gone").unwrap();
        request_warm(&mut block);
        on_boot(&mut block);
        request_cold(&mut block);
        let info = on_boot(&mut block);
        assert_eq!(info.kind, BootKind::Cold);
        assert_eq!(info.reason, BootReason::SoftwareCold);
        assert_eq!(info.warm_boots, 0);
        let mut out = [0xff; 4];
        read(&block, 0, &mut out).unwrap();
        assert_eq!(out, [0; 4]);
        // The mark doesn't last beyond the boot that read it.
        assert_eq!(on_boot(&mut block).reason, BootReason::Unexplained);
    }

    #[test]
    fn damage_is_told_from_power_on_where_it_can_be() {
        let mut block = [0; WORDS];
        on_boot(&mut block);
        write(&mut block, 0, b"precious").unwrap();
        let good = block;
        block[WORD_REQUEST + 1] ^= 1;
        let info = on_boot(&mut block);
        assert_eq!(info.kind, BootKind::Cold);
        assert_eq!(info.reason, BootReason::Damaged);
        assert_eq!(info.warm_boots, 0);
        let mut out = [0xff; 8];
        read(&block, 0, &mut out).unwrap();
        assert_eq!(out, [0; 8], "nothing from a damaged block is kept");
        // Damage to the magic number itself leaves nothing to recognise.
        block = good;
        block[WORD_MAGIC] ^= 1;
        assert_eq!(on_boot(&mut block).reason, BootReason::PowerOn);
    }

    #[test]
    fn any_single_bit_flip_is_found() {
        let mut block = [0; WORDS];
        on_boot(&mut block);
        write(&mut block, 0, b"some data here").unwrap();
        for word in 0..WORDS {
            for bit in 0..32 {
                let mut damaged = block;
                damaged[word] ^= 1 << bit;
                assert!(!is_valid(&damaged), "word {word} bit {bit}");
            }
        }
    }

    #[test]
    fn a_block_from_an_image_with_another_size_is_not_believed() {
        let mut block = [0; WORDS];
        on_boot(&mut block);
        assert!(!is_valid(&block[..WORDS - 1]));
        let mut larger = vec![0; WORDS + 1];
        larger[..WORDS].copy_from_slice(&block);
        assert!(!is_valid(&larger));
    }

    #[test]
    fn out_of_range_data_is_refused_without_change() {
        let mut block = [0; WORDS];
        on_boot(&mut block);
        let before = block;
        let room = capacity(&block);
        assert_eq!(room, (WORDS - MIN_WORDS) * 4);
        assert!(write(&mut block, room, b"x").is_none());
        assert!(write(&mut block, usize::MAX, b"xx").is_none());
        assert_eq!(block, before);
        assert!(read(&block, room - 1, &mut [0; 2]).is_none());
        assert!(read(&block, room - 1, &mut [0; 1]).is_some());
    }

    /// A naive idea of retention, with the operations in any order, and RAM randomly damaged or
    /// lost between boots.
    #[test]
    fn agrees_with_a_model() {
        #[derive(Clone)]
        struct Model {
            data: Vec<u8>,
            warm_boots: u32,
            request_warm: bool,
        }
        for seed in 0..200 {
            let mut rng = Rng::new(seed);
            let mut block = [0u32; WORDS];
            for word in &mut block {
                *word = rng.next() as u32;
            }
            let room = capacity(&block);
            let mut info = on_boot(&mut block);
            assert_eq!(info.reason, BootReason::PowerOn, "seed {seed}");
            let mut model = Model {
                data: vec![0; room],
                warm_boots: 0,
                request_warm: false,
            };
            for _ in 0..200 {
                match rng.below(5) {
                    0 | 1 => {
                        let at = rng.below(room as u64) as usize;
                        let len = rng.below((room - at) as u64 + 1) as usize;
                        let bytes: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
                        write(&mut block, at, &bytes).unwrap();
                        model.data[at..at + len].copy_from_slice(&bytes);
                    }
                    2 => {
                        // Lost or damaged RAM.
                        let expected = if rng.below(2) == 0 {
                            for word in &mut block {
                                *word = rng.next() as u32;
                            }
                            BootReason::PowerOn
                        } else {
                            let at = 1 + rng.below(WORDS as u64 - 1) as usize;
                            block[at] ^= 1 << rng.below(32);
                            BootReason::Damaged
                        };
                        info = on_boot(&mut block);
                        assert_eq!(info.reason, expected, "seed {seed}");
                        assert_eq!(info.kind, BootKind::Cold, "seed {seed}");
                        model = Model {
                            data: vec![0; room],
                            warm_boots: 0,
                            request_warm: false,
                        };
                    }
                    3 => {
                        request_warm(&mut block);
                        model.request_warm = true;
                        info = on_boot(&mut block);
                        model.warm_boots += 1;
                        assert_eq!(info.reason, BootReason::SoftwareWarm, "seed {seed}");
                        model.request_warm = false;
                    }
                    _ => {
                        info = on_boot(&mut block);
                        model.warm_boots += 1;
                        assert_eq!(info.reason, BootReason::Unexplained, "seed {seed}");
                    }
                }
                assert_eq!(info.warm_boots, model.warm_boots, "seed {seed}");
                let mut out = vec![0; room];
                read(&block, 0, &mut out).unwrap();
                assert_eq!(out, model.data, "seed {seed}");
                assert!(is_valid(&block), "seed {seed}");
            }
        }
    }
}
