//! Names (core, "Names").
//!
//! A name is 1 to 255 characters from `A` to `Z`, `a` to `z`, `0` to `9`,
//! `_`, `-` and `.`, whose first character is a letter or `_`. Names are
//! compared byte by byte. Those that start with `_` are reserved to the
//! specification in every namespace.

use std::fmt;

/// Most characters in a name.
pub const MAX_NAME: usize = 255;

/// A string that does not have the syntax of a name.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} is not a name: 1 to 255 of A-Z a-z 0-9 _ - ., starting with a letter or _")]
pub struct NameError(pub String);

/// Whether `s` has the syntax of a name.
pub fn is_name(s: &str) -> bool {
    let b = s.as_bytes();
    match b.first() {
        Some(c) if c.is_ascii_alphabetic() || *c == b'_' => {}
        _ => return false,
    }
    b.len() <= MAX_NAME
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
}

/// A name, such as that of a program operation, an error code or a field at
/// the top level of the arguments or result of a program operation.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Name(String);

impl Name {
    pub fn new(s: impl Into<String>) -> Result<Self, NameError> {
        let s = s.into();
        if is_name(&s) {
            Ok(Self(s))
        } else {
            Err(NameError(s))
        }
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
    /// Whether it starts with `_`: reserved to the specification, and
    /// assigned only by its revisions.
    pub fn is_reserved(&self) -> bool {
        self.0.starts_with('_')
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for Name {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syntax() {
        for ok in [
            "a",
            "Z",
            "_",
            "_x",
            "a.b-c_d",
            "Pause",
            "x1",
            &"a".repeat(255),
        ] {
            assert!(is_name(ok), "{ok:?}");
        }
        for bad in [
            "",
            "1a",
            "-a",
            ".a",
            "a b",
            "a/b",
            "é",
            "a\n",
            "a:b",
            &"a".repeat(256),
        ] {
            assert!(!is_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn compared_byte_by_byte() {
        assert_ne!(Name::new("Pause").unwrap(), Name::new("pause").unwrap());
        assert!(Name::new("_x").unwrap().is_reserved());
        assert!(!Name::new("x_").unwrap().is_reserved());
        assert_eq!(Name::new("a b"), Err(NameError("a b".into())));
    }
}
