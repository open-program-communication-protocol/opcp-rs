//! What a party knows of the other one (core, "Transport requirements",
//! requirement 4).
//!
//! The transport always yields the user of the other party; without it a
//! receiver answers `denied` and a sender does not send. The program is
//! determined by the profile where it can be, and otherwise is unknown.

use crate::manifest::ProgramId;

/// The program of the other party.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Program {
    /// The profile determined it.
    Known(ProgramId),
    /// The profile could not determine it. The receiver treats the sender as
    /// an unknown program.
    Unknown,
}

impl Program {
    pub fn id(&self) -> Option<&ProgramId> {
        match self {
            Self::Known(id) => Some(id),
            Self::Unknown => None,
        }
    }
}
