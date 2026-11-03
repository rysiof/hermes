//! Comparisons that take as long whatever the bytes are, for secrets and what's checked against them.

use subtle::ConstantTimeEq;

/// Whether `a` and `b` are the same. The time depends on their lengths, which aren't secret, and not on
/// where they first differ.
pub fn eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

#[cfg(test)]
mod tests {
    #[test]
    fn equal_is_equal_and_nothing_else_is() {
        assert!(super::eq(b"", b""));
        assert!(super::eq(b"abc", b"abc"));
        assert!(!super::eq(b"abc", b"abd"));
        assert!(!super::eq(b"abc", b"ab"));
        assert!(!super::eq(b"\x00", b"\x80"));
    }
}
