//! Versioning (core, "Versioning").
//!
//! How a request carries its major version is up to each binding; the
//! version itself is a non-negative integer.

/// The major version that this implementation sends: this draft is version 0.
pub const VERSION: u64 = 0;

/// The major versions that this implementation receives.
pub const SUPPORTED: &[u64] = &[VERSION];

/// Whether a receiver of this implementation implements major version `v`.
pub fn is_supported(v: u64) -> bool {
    SUPPORTED.contains(&v)
}
