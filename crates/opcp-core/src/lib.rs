//! OPCP core: the semantics that are the same in every binding and profile.
//!
//! This crate is pure: no I/O, no operating system, no transport. Bindings and
//! platforms are adapters that depend on it through the [`port`] traits; the
//! core never depends on them.

pub mod call;
pub mod content;
pub mod deliver;
pub mod error;
pub mod identity;
pub mod manifest;
pub mod media;
pub mod name;
pub mod offer;
pub mod operation;
pub mod permission;
pub mod pointer;
pub mod port;
pub mod resolve;
pub mod save;
pub mod target;
pub mod version;

pub use call::{Call, CallError, Marked, Object};
pub use content::{Bytes, Content, ContentError, Filename, Location};
pub use deliver::{Deliver, NoContent, Outcome, SendError, SharedHandle};
pub use error::{Error, ErrorCode};
pub use identity::Program;
pub use manifest::{Manifest, ManifestError, ProgramId};
pub use media::{MediaError, MediaRange, MediaType, NoHierarchy, TypeHierarchy};
pub use name::{Name, NameError};
pub use offer::{Passable, Route};
pub use operation::{Operation, Schema};
pub use permission::{Answers, Decision};
pub use pointer::Pointer;
pub use port::{Admission, Op, Receiver};
pub use resolve::{Activation, Described, Destination, Opened, Platform, Reached};
pub use save::Passing;
pub use target::{Target, TargetError, TargetId};
pub use version::VERSION;
