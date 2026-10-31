// What every AT24 has to do, wherever it is. Included by each test, which supplies `chip()`, its size
// and page size, and a place to work in that's of no interest to anything else.

use hermes::eeprom::{Eeprom, EepromError};

/// Something that won't appear by accident, and differs from byte to byte and from one write to another.
fn pattern(seed: u8, at: usize) -> u8 {
    seed.wrapping_add((at as u8).wrapping_mul(13)) ^ (at >> 8) as u8
}

fn write_and_check(at: usize, length: usize, seed: u8) {
    let mut data = [0; 512];
    let data = &mut data[..length];
    for (index, byte) in data.iter_mut().enumerate() {
        *byte = pattern(seed, index);
    }
    chip().write(at, data).unwrap();
    let mut back = [0; 512];
    chip().read(at, &mut back[..length]).unwrap();
    assert_eq!(&back[..length], &data[..], "at {} length {}", at, length);
}

fn check_out_of_range() {
    let chip = chip();
    let size = chip.size();
    assert_eq!(chip.read(size, &mut [0]), Err(EepromError::OutOfRange));
    assert_eq!(chip.read(size - 1, &mut [0, 0]), Err(EepromError::OutOfRange));
    assert_eq!(chip.write(size, &[0]), Err(EepromError::OutOfRange));
    assert_eq!(chip.write(usize::MAX, &[0, 0]), Err(EepromError::OutOfRange));
    chip.read(size, &mut []).unwrap();
    chip.write(size, &[]).unwrap();
}

/// Across a page, starting at each place in one, with what's on either side left alone.
fn check_across_pages() {
    let page = PAGE;
    for start in [0, 1, page / 2, page - 1] {
        let at = WORK + start;
        let length = page + 3;
        let before = [0x5a];
        let after = [0xa5];
        if at > 0 {
            chip().write(at - 1, &before).unwrap();
        }
        chip().write(at + length, &after).unwrap();
        write_and_check(at, length, start as u8);
        let mut around = [0];
        if at > 0 {
            chip().read(at - 1, &mut around).unwrap();
            assert_eq!(around, before);
        }
        chip().read(at + length, &mut around).unwrap();
        assert_eq!(around, after);
    }
}

fn check_top_of_chip() {
    let size = chip().size();
    write_and_check(size - PAGE - 2, PAGE + 2, 0x77);
}
