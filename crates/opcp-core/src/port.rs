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

use std::fmt;
use std::future::Future;

use crate::call::{Call, Object};
use crate::deliver::Deliver;
use crate::error::Error;
use crate::manifest::Manifest;
use crate::name::Name;
use crate::permission::Decision;
use crate::target::Target;

/// An operation of the core, as a request names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op<'a> {
    Describe,
    Targets,
    Deliver,
    /// `call` of the program operation with this name.
    Call(&'a Name),
}

impl Op<'_> {
    /// A key that tells operations apart, program operations by name.
    pub fn key(&self) -> String {
        match self {
            Op::Call(n) => format!("call {n}"),
            other => other.to_string(),
        }
    }
}

impl fmt::Display for Op<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Op::Describe => f.write_str("describe"),
            Op::Targets => f.write_str("targets"),
            Op::Deliver => f.write_str("deliver"),
            Op::Call(n) => write!(f, "call {n}"),
        }
    }
}

/// What a receiver knows about a request before reading its arguments, so
/// that it can reject it without reading them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Admission<'a> {
    /// The operation, which the receiver implements and, for a program
    /// operation, exposes to this sender.
    pub op: Op<'a>,
    /// Size of the body when the sender declared it.
    pub declared_size: Option<u64>,
}

/// A program that receives operations.
///
/// The binding checks a request in the order of the core: the major
/// version, the user of the sender (without it, `denied`), the operation
/// (against [`Receiver::implements`]), then [`Receiver::permit`] (whether
/// the sender is permitted), then the arguments, and only then calls the
/// operation.
///
/// `Peer` is what the adapters tell of the sender: its identity and, where
/// the instance has unlisted endpoints, the endpoint through which the
/// channel arrived, so that the receiver can answer differently.
pub trait Receiver<Peer, D, H>: Send + Sync {
    /// Whether the receiver implements the operation and, for a program
    /// operation, has one with that name that it exposes to this sender
    /// through this endpoint. `deliver` always; the default implements only
    /// it. Others are answered `unsupported`.
    fn implements(&self, _peer: &Peer, op: &Op<'_>) -> bool {
        matches!(op, Op::Deliver)
    }

    /// Checks made before the arguments are read, other than the decision
    /// on the operation: typically `denied` from the identity of the peer,
    /// or `too_large` from the declared size. The default admits
    /// everything.
    fn admit(&self, _peer: &Peer, _request: &Admission<'_>) -> Result<(), Error> {
        Ok(())
    }

    /// The decision of the receiver for this sender and operation. The
    /// profile applies the stricter of it and the default of the core, so
    /// that a receiver can only make the defaults stricter. The default
    /// leaves the defaults as they are.
    fn permission(&self, _peer: &Peer, _op: &Op<'_>) -> Decision {
        Decision::Allow
    }

    /// Asks the user whether to allow the operation to this sender: `true`
    /// when the user allows it. The default cannot ask, and the operation
    /// is denied.
    fn ask(&self, _peer: &Peer, _op: &Op<'_>) -> impl Future<Output = bool> + Send {
        async { false }
    }

    /// Whether the sender is permitted to perform the operation; the binding
    /// calls it before reading the arguments. The default applies
    /// [`Receiver::admit`] and then [`Receiver::permission`], asking with
    /// [`Receiver::ask`]. A profile wraps the receivers that it serves so
    /// that its defaults apply as well.
    fn permit(
        &self,
        peer: &Peer,
        request: &Admission<'_>,
    ) -> impl Future<Output = Result<(), Error>> + Send
    where
        Peer: Sync,
    {
        async move {
            self.admit(peer, request)?;
            decide(self.permission(peer, &request.op), || {
                self.ask(peer, &request.op)
            })
            .await
        }
    }

    /// Handles `describe`: the manifest of the instance for this sender
    /// through this endpoint, whose `id` is the program of the instance.
    /// Called only when [`Receiver::implements`] answers `true` for it.
    fn describe(&self, _peer: &Peer) -> impl Future<Output = Result<Manifest, Error>> + Send {
        async { Err(Error::unsupported("describe")) }
    }

    /// Handles `targets`: the targets that the receiver lists to this sender
    /// through this endpoint, with distinct identifiers. Called only when
    /// [`Receiver::implements`] answers `true` for it.
    fn targets(&self, _peer: &Peer) -> impl Future<Output = Result<Vec<Target>, Error>> + Send {
        async { Err(Error::unsupported("targets")) }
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

    /// Handles `call` of a program operation for which
    /// [`Receiver::implements`] answered `true`. The fields at the top level
    /// of the arguments are names, and those that start with `_` have been
    /// removed. The receiver answers `invalid` first to arguments that it
    /// cannot process as the operation defines, and decides the order of
    /// the rest. The result is a JSON object whose top-level fields are
    /// names, which validates against the `output_schema` that the receiver
    /// gives to this sender; content items in it have no `data` or
    /// `handle`.
    fn call(
        &self,
        _peer: &Peer,
        request: Call<D, H>,
    ) -> impl Future<Output = Result<Object, Error>> + Send
    where
        D: Send,
        H: Send,
    {
        let name = request.operation().clone();
        async move { Err(Error::unsupported(format!("operation {name}"))) }
    }
}

/// Applies a decision: allowed, denied, or the answer of the user.
pub async fn decide<F: Future<Output = bool>>(
    decision: Decision,
    ask: impl FnOnce() -> F,
) -> Result<(), Error> {
    match decision {
        Decision::Allow => Ok(()),
        Decision::Deny => Err(Error::denied("not permitted")),
        Decision::Ask => {
            if ask().await {
                Ok(())
            } else {
                Err(Error::denied("not allowed by the user"))
            }
        }
    }
}
