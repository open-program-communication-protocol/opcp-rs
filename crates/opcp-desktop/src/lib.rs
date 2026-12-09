//! OPCP desktop profile (`spec/profiles/desktop.md`): the base binding (HTTP
//! over Unix socket) put together with the adapters of each desktop system.
//!
//! Today, Linux:
//! - [`Desktop`] is the sending side: it implements the outbound port of the
//!   core ([`opcp_core::Platform`]) and resolves and activates destinations
//!   with [`Desktop::deliver`], [`Desktop::targets`], [`Desktop::describe`]
//!   and [`Desktop::call`];
//! - [`Instance`] is a published instance, which serves a
//!   [`opcp_core::Receiver`] with the default permissions of the core;
//! - [`Env`] is everything taken from the environment, so that it can be
//!   replaced.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::*;

pub use opcp_core as core;
pub use opcp_http_unix::{
    ClientError, IncomingCall, IncomingDeliver, Limits, MAX_HANDLES, OutgoingCall, OutgoingDeliver,
};
