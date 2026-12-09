//! Errors of operations (core, "Errors").

use std::fmt;

use crate::name::Name;

/// An error code. A code that a party does not know is treated as `failed`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    Denied,
    NotAccepted,
    TooLarge,
    NotFound,
    Unsupported,
    UnsupportedVersion,
    Invalid,
    Failed,
    /// A code that the program of a program operation names. Never one
    /// that starts with `_`, nor `launched` or `unreachable`. A sender that
    /// does not know it treats it as `failed` ([`ErrorCode::or_failed`]).
    Program(Name),
}

impl ErrorCode {
    pub const ALL: [ErrorCode; 8] = [
        Self::Denied,
        Self::NotAccepted,
        Self::TooLarge,
        Self::NotFound,
        Self::Unsupported,
        Self::UnsupportedVersion,
        Self::Invalid,
        Self::Failed,
    ];

    pub fn as_str(&self) -> &str {
        match self {
            Self::Denied => "denied",
            Self::NotAccepted => "not_accepted",
            Self::TooLarge => "too_large",
            Self::NotFound => "not_found",
            Self::Unsupported => "unsupported",
            Self::UnsupportedVersion => "unsupported_version",
            Self::Invalid => "invalid",
            Self::Failed => "failed",
            Self::Program(n) => n.as_str(),
        }
    }

    /// Reads a code of the core; any other code is `failed`.
    pub fn from_code(s: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|c| c.as_str() == s)
            .unwrap_or(Self::Failed)
    }

    /// Reads the code of an error of a program operation: a code of the
    /// core, or one that a program can name. `launched` and `unreachable`,
    /// which only a sender reports, codes that start with `_`, which this
    /// implementation does not know, and strings that are not names are
    /// `failed`.
    pub fn from_program_code(s: &str) -> Self {
        match Self::from_code(s) {
            Self::Failed => Self::program(s).unwrap_or(Self::Failed),
            known => known,
        }
    }

    /// A code that a program names, when it can name it: a name that does
    /// not start with `_`, other than the codes of the core and the
    /// outcomes that only a sender reports.
    pub fn program(s: &str) -> Option<Self> {
        let n = Name::new(s).ok()?;
        let core = Self::ALL.iter().any(|c| c.as_str() == s);
        (!n.is_reserved() && !core && s != "launched" && s != "unreachable")
            .then_some(Self::Program(n))
    }

    /// The code for a sender that knows only the codes of the core.
    pub fn or_failed(self) -> Self {
        match self {
            Self::Program(_) => Self::Failed,
            c => c,
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The error of an operation: a code and, optionally, a description for
/// people. No decision may be based on `message`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub code: ErrorCode,
    pub message: Option<String>,
    /// With `unsupported_version`, the major versions that the receiver
    /// implements. Empty when absent.
    pub versions: Vec<u64>,
}

impl Error {
    pub fn new(code: ErrorCode) -> Self {
        Self {
            code,
            message: None,
            versions: Vec::new(),
        }
    }
    pub fn with_message(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: Some(message.into()),
            versions: Vec::new(),
        }
    }
    pub fn denied(m: impl Into<String>) -> Self {
        Self::with_message(ErrorCode::Denied, m)
    }
    pub fn not_accepted(m: impl Into<String>) -> Self {
        Self::with_message(ErrorCode::NotAccepted, m)
    }
    pub fn too_large(m: impl Into<String>) -> Self {
        Self::with_message(ErrorCode::TooLarge, m)
    }
    pub fn not_found(m: impl Into<String>) -> Self {
        Self::with_message(ErrorCode::NotFound, m)
    }
    pub fn unsupported(m: impl Into<String>) -> Self {
        Self::with_message(ErrorCode::Unsupported, m)
    }
    /// `unsupported_version`, with the major versions this party implements.
    pub fn unsupported_version(m: impl Into<String>) -> Self {
        Self {
            versions: crate::version::SUPPORTED.to_vec(),
            ..Self::with_message(ErrorCode::UnsupportedVersion, m)
        }
    }
    pub fn invalid(m: impl Into<String>) -> Self {
        Self::with_message(ErrorCode::Invalid, m)
    }
    pub fn failed(m: impl Into<String>) -> Self {
        Self::with_message(ErrorCode::Failed, m)
    }
    /// An error with a code that the program of a program operation names.
    /// `None` when the program cannot name that code
    /// ([`ErrorCode::program`]).
    pub fn program(code: &str, m: impl Into<String>) -> Option<Self> {
        Some(Self::with_message(ErrorCode::program(code)?, m))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.message {
            Some(m) => write!(f, "{}: {m}", self.code),
            None => write!(f, "{}", self.code),
        }
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_round_trip_and_unknown_is_failed() {
        for c in ErrorCode::ALL {
            assert_eq!(ErrorCode::from_code(c.as_str()), c);
        }
        assert_eq!(ErrorCode::from_code("busy"), ErrorCode::Failed);
        assert_eq!(ErrorCode::from_code("DENIED"), ErrorCode::Failed);
        assert_eq!(ErrorCode::from_code("org.example.busy"), ErrorCode::Failed);
    }

    #[test]
    fn program_codes() {
        assert_eq!(ErrorCode::from_program_code("busy").as_str(), "busy");
        assert!(matches!(
            ErrorCode::from_program_code("busy"),
            ErrorCode::Program(_)
        ));
        assert_eq!(ErrorCode::from_program_code("denied"), ErrorCode::Denied);
        for failed in ["_busy", "launched", "unreachable", "a b", ""] {
            assert_eq!(
                ErrorCode::from_program_code(failed),
                ErrorCode::Failed,
                "{failed}"
            );
        }
        assert_eq!(
            ErrorCode::from_program_code("busy").or_failed(),
            ErrorCode::Failed
        );
        assert!(Error::program("denied", "x").is_none());
        assert!(Error::program("_x", "x").is_none());
        assert_eq!(
            Error::program("org.example.busy", "x")
                .unwrap()
                .code
                .as_str(),
            "org.example.busy"
        );
    }

    #[test]
    fn unsupported_version_lists_versions() {
        let e = Error::unsupported_version("x");
        assert_eq!(e.code.as_str(), "unsupported_version");
        assert_eq!(e.versions, vec![0]);
        assert!(Error::invalid("x").versions.is_empty());
    }
}
