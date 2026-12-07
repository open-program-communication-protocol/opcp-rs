//! Strict syntax of what this binding puts in headers and part names.

use crate::wire::IJSON_MAX_INT;

/// Name of the header that carries the major version.
pub const VERSION_HEADER: &str = "opcp-version";

/// A non-negative integer in decimal, without leading zeros: `0` or a digit
/// from `1` to `9` followed by digits. `None` for anything else, including
/// signs, spaces and an empty value. A number too large for `u64` saturates.
pub fn decimal(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    let canonical = match b {
        [b'0'] => true,
        [b'1'..=b'9', rest @ ..] => rest.iter().all(u8::is_ascii_digit),
        _ => false,
    };
    canonical.then(|| s.parse::<u64>().unwrap_or(u64::MAX))
}

/// The integer named by a data part, which is the same integer as `data` in
/// the arguments and so within the I-JSON range.
pub fn part_name(s: &str) -> Option<u64> {
    decimal(s).filter(|n| *n <= IJSON_MAX_INT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimals() {
        assert_eq!(decimal("0"), Some(0));
        assert_eq!(decimal("7"), Some(7));
        assert_eq!(decimal("10"), Some(10));
        assert_eq!(decimal("99999999999999999999999"), Some(u64::MAX));
        for bad in [
            "", "00", "01", "+1", "-0", " 0", "0 ", "1.0", "1e3", "0x1", "١",
        ] {
            assert_eq!(decimal(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn part_names() {
        assert_eq!(part_name("0"), Some(0));
        assert_eq!(part_name("9007199254740991"), Some(IJSON_MAX_INT));
        assert_eq!(part_name("9007199254740992"), None);
        assert_eq!(part_name("arguments"), None);
        assert_eq!(part_name("01"), None);
    }
}
