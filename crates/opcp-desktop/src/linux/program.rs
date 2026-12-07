//! Program identifiers on Linux: the desktop file ID without `.desktop`, or a
//! reverse-domain identifier for a program without one.

use opcp_core::ProgramId;

/// Elements of `A` to `Z`, `a` to `z`, `0` to `9`, `_` and `-`, separated by
/// `.`, not starting with `.`.
pub fn is_valid(id: &str) -> bool {
    !id.is_empty()
        && id.split('.').all(|e| {
            !e.is_empty()
                && e.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
}

/// A program identifier with the syntax of this profile.
pub fn parse(id: &str) -> Option<ProgramId> {
    is_valid(id).then(|| ProgramId::new(id).expect("valid in the core"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syntax() {
        for ok in [
            "org.gnome.Nautilus",
            "firefox",
            "org.kde.kate",
            "a-b_c.D9",
            "kde4-kate",
        ] {
            assert!(is_valid(ok), "{ok}");
        }
        for bad in [
            "",
            ".a",
            "a.",
            "a..b",
            "a/b",
            "a b",
            "é",
            "a.desktop/",
            "a+b",
        ] {
            assert!(!is_valid(bad), "{bad}");
        }
    }
}
