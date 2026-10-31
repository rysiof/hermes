//! Numbers for format strings and modules, worked out when compiling.
//!
//! A hash and not an address, so that code needs no relocation against a section that isn't
//! loaded, whose addresses are nowhere near the code's on some boards. `tools/log_decode` refuses
//! a dictionary in which two different call sites came out the same.

const FNV_OFFSET: u32 = 0x811c_9dc5;
const FNV_PRIME: u32 = 0x0100_0193;

const fn fnv(mut hash: u32, bytes: &[u8]) -> u32 {
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u32;
        hash = hash.wrapping_mul(FNV_PRIME);
        i += 1;
    }
    hash
}

/// What identifies a module in a binary record. Only 16 bits, as it's in every record, but a
/// collision can't mislead anyone: the call site's entry in the dictionary has the name itself.
pub const fn module_id(name: &str) -> u16 {
    let hash = fnv(FNV_OFFSET, name.as_bytes());
    (hash ^ (hash >> 16)) as u16
}

/// What identifies a call site in a binary record.
pub const fn site_id(module: &str, file: &str, line: u32, format: &str) -> u32 {
    let hash = fnv(FNV_OFFSET, module.as_bytes());
    let hash = fnv(hash, file.as_bytes());
    let hash = fnv(hash, &line.to_le_bytes());
    fnv(hash, format.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    // tools/log_decode's tests check the same values.
    #[test]
    fn known_values() {
        assert_eq!(module_id("sensor"), 0xb5cd);
        assert_eq!(site_id("sensor", "main.rs", 12, "x={}"), 0xc1e9_5364);
    }

    #[test]
    fn every_part_counts() {
        let base = site_id("m", "f", 1, "t");
        assert_ne!(base, site_id("n", "f", 1, "t"));
        assert_ne!(base, site_id("m", "g", 1, "t"));
        assert_ne!(base, site_id("m", "f", 2, "t"));
        assert_ne!(base, site_id("m", "f", 1, "u"));
    }

    #[test]
    fn usable_when_compiling() {
        const ID: u16 = module_id("abc");
        assert_eq!(ID, module_id("abc"));
    }
}
