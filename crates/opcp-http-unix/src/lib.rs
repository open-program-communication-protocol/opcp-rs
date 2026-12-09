//! OPCP binding: HTTP/1.1 over Unix domain stream sockets
//! (`spec/bindings/http-unix.md`).
//!
//! An adapter of the core: it carries operations over a [`Channel`] for the
//! outbound port of a profile, and drives the inbound port
//! ([`opcp_core::Receiver`]) from [`serve`] on an [`Endpoint`] that the
//! receiver creates itself. Peer identity comes from the profile through
//! [`PeerIdentity`].

mod client;
mod fd;
mod multipart;
mod server;
mod status;
mod syntax;
pub mod wire;

pub use client::{Channel, ClientError, OutgoingCall, OutgoingDeliver, deliver, is_absent};
pub use fd::MAX_HANDLES;
pub use server::{
    Endpoint, IncomingCall, IncomingDeliver, Limits, PeerIdentity, serve, serve_connection,
};
pub use syntax::VERSION_HEADER;
