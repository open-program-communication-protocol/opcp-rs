//! Ports: the interfaces between the core and its adapters.
//!
//! - [`Receiver`] is the inbound port: a program that publishes implements it,
//!   and a binding drives it with what arrives over its transport.
//! - [`crate::resolve::Platform`] is the outbound port: a profile implements
//!   it, with its base binding, so that the core can resolve a destination
//!   and carry operations to it.
//!
//! The types that hold `data` (`D`) and `handle` (`H`), the peer identity
//! (`Peer`) and the addresses are chosen by the adapters.

use std::future::Future;

use crate::deliver::{DELIVER, Deliver};
use crate::error::Error;
use crate::target::Target;

/// What a receiver knows about a request before reading its arguments, so
/// that it can reject it without reading them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Admission<'a> {
    /// Name of the operation, which the receiver implements.
    pub operation: &'a str,
    /// Size of the body when the sender declared it.
    pub declared_size: Option<u64>,
}

/// A program that receives operations.
///
/// The binding checks a request in the order of the core: the user of the
/// sender (without it, `denied`), the major version, the operation (against
/// [`Receiver::implements`]), then [`Receiver::admit`] (whether the sender is
/// permitted), then the arguments, and only then calls the operation.
///
/// `Peer` is what the adapters tell of the sender: its identity and, where
/// the instance has unlisted endpoints, the endpoint through which the
/// channel arrived, so that the receiver can answer differently.
pub trait Receiver<Peer, D, H>: Send + Sync {
    /// Whether the receiver implements the operation. `deliver` always; a
    /// receiver that implements [`Receiver::targets`] answers `true` for
    /// [`crate::TARGETS`] too. Others are answered `unsupported`.
    fn implements(&self, operation: &str) -> bool {
        operation == DELIVER
    }

    /// Decides whether the sender is permitted to perform the operation,
    /// before the arguments are read. Errors here are answered at once:
    /// typically `denied` from the identity of the peer, or `too_large` from
    /// the declared size. The default admits everything.
    fn admit(&self, _peer: &Peer, _request: &Admission<'_>) -> Result<(), Error> {
        Ok(())
    }

    /// Handles `deliver`. Success means that the receiver has taken all the
    /// content and is responsible for it. On error it MUST NOT keep any of it.
    ///
    /// The binding has already answered `invalid`. The receiver checks the
    /// rest in the order of the core: first `not_found`, for a target that it
    /// does not expose to this sender through this endpoint
    /// ([`Deliver::target_in`]), and then `not_accepted` and `too_large`.
    fn deliver(
        &self,
        peer: &Peer,
        request: Deliver<D, H>,
    ) -> impl Future<Output = Result<(), Error>> + Send;

    /// Handles `targets`: the targets that the receiver lists to this sender
    /// through this endpoint, with distinct identifiers. Called only when
    /// [`Receiver::implements`] answers `true` for it.
    fn targets(&self, _peer: &Peer) -> impl Future<Output = Result<Vec<Target>, Error>> + Send {
        async { Err(Error::unsupported("targets")) }
    }
}
