//! OPCP core: the semantics that are the same in every binding and profile.
//!
//! This crate is pure: no I/O, no operating system, no transport. Bindings and
//! platforms are adapters that depend on it through the [`port`] traits; the
//! core never depends on them.

pub mod content;
pub mod deliver;
pub mod error;
pub mod identity;
pub mod manifest;
pub mod media;
pub mod offer;
pub mod port;
pub mod resolve;
pub mod save;
pub mod target;
pub mod version;

pub use content::{Bytes, Content, ContentError, Filename, Location};
pub use deliver::{DELIVER, Deliver, NoContent, Outcome, SendError, SharedHandle};
pub use error::{Error, ErrorCode};
pub use identity::Program;
pub use manifest::{Manifest, ManifestError, ProgramId};
pub use media::{MediaError, MediaRange, MediaType, NoHierarchy, TypeHierarchy};
pub use offer::{Passable, Route};
pub use port::{Admission, Receiver};
pub use resolve::{Activation, Destination, Opened, Platform, Reached};
pub use save::Passing;
pub use target::{TARGETS, Target, TargetError, TargetId};
pub use version::VERSION;
