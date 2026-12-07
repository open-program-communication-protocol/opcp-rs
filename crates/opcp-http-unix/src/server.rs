//! The receiving side: creates its endpoint, accepts connections and drives
//! a [`Receiver`].

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use futures_util::StreamExt;
use http_body_util::{BodyExt, BodyStream, Full, Limited};
use hyper::body::Incoming;
use hyper::header::{CONNECTION, CONTENT_LENGTH, CONTENT_TYPE};
use hyper::{Method, Request, Response};
use opcp_core::target::check_distinct;
use opcp_core::version::is_supported;
use opcp_core::{Admission, Bytes as B, DELIVER, Deliver, Error, MediaType, Receiver, TARGETS};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Semaphore;

use crate::fd::{FdStream, MAX_HANDLES, Received, ReceivedSlot};
use crate::status::status_of;
use crate::syntax::{VERSION_HEADER, decimal, part_name};
use crate::wire::{WireDeliver, WireError, WireTargets, ijson_object};

/// Content as the receiver gets it: `data` in memory, `handle` as an open file.
pub type IncomingDeliver = Deliver<Bytes, OwnedFd>;

/// How the receiver learns the identity of the peer from the socket. The
/// mechanism belongs to the profile; this binding only asks for it. An error
/// means that the user of the peer cannot be obtained.
pub trait PeerIdentity: Send + Sync + 'static {
    type Peer: Send + Sync + 'static;
    fn identify(&self, socket: BorrowedFd<'_>) -> io::Result<Self::Peer>;
}

/// Limits on the resources that a receiver gives to its senders.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Most bytes of a body held in memory. Bodies with a larger declared
    /// size are answered `too_large` before reading.
    pub max_body: u64,
    /// Most connections served at once. Further connections wait in the
    /// listen queue.
    pub max_connections: usize,
    /// Most handles taken in one request; more are answered `too_large`.
    pub max_handles: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_body: 256 * 1024 * 1024,
            max_connections: 64,
            max_handles: MAX_HANDLES,
        }
    }
}

/// A listening socket that this process created and listens on itself, so
/// that the identity a sender obtains from it is the identity of this
/// process.
#[derive(Debug)]
pub struct Endpoint {
    listener: UnixListener,
}

impl Endpoint {
    /// Creates a socket, binds it to `path` and listens on it with the
    /// largest backlog that the system allows. Fails while `path` exists.
    /// Must be called within a Tokio runtime.
    pub fn bind(path: &Path) -> io::Result<Self> {
        use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
        let fd = rustix::net::socket_with(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
            None,
        )?;
        rustix::net::bind(&fd, &SocketAddrUnix::new(path)?)?;
        // The system lowers the backlog to its own maximum (Linux:
        // `net.core.somaxconn`).
        if let Err(e) = rustix::net::listen(&fd, i32::MAX) {
            let _ = std::fs::remove_file(path);
            return Err(e.into());
        }
        let std = std::os::unix::net::UnixListener::from(fd);
        Ok(Self {
            listener: UnixListener::from_std(std)?,
        })
    }

    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.listener.as_fd()
    }
}

/// Accepts connections on `endpoint` until accepting fails, one task per
/// connection and at most `limits.max_connections` at once. The endpoint
/// stays with the caller, who closes it.
pub async fn serve<R, I>(
    endpoint: &Endpoint,
    receiver: Arc<R>,
    identity: Arc<I>,
    limits: Limits,
) -> io::Result<()>
where
    R: Receiver<I::Peer, Bytes, OwnedFd> + 'static,
    I: PeerIdentity,
{
    let slots = Arc::new(Semaphore::new(limits.max_connections.max(1)));
    loop {
        let permit = slots.clone().acquire_owned().await.expect("never closed");
        let (stream, _) = endpoint.listener.accept().await?;
        let (receiver, identity) = (receiver.clone(), identity.clone());
        tokio::spawn(async move {
            let _ = serve_connection(stream, receiver, identity, limits).await;
            drop(permit);
        });
    }
}

/// Serves the single request of one connection, and closes it after the
/// response.
pub async fn serve_connection<R, I>(
    stream: UnixStream,
    receiver: Arc<R>,
    identity: Arc<I>,
    limits: Limits,
) -> Result<(), hyper::Error>
where
    R: Receiver<I::Peer, Bytes, OwnedFd> + 'static,
    I: PeerIdentity,
{
    // Taken when the connection is accepted: the kernel recorded it at
    // `connect()`.
    let peer = Arc::new(identity.identify(stream.as_fd()));
    let (io, slot) = FdStream::receiver(stream);
    let service = hyper::service::service_fn(move |req| {
        let (receiver, peer, slot) = (receiver.clone(), peer.clone(), slot.clone());
        async move {
            // The major version comes first, whatever the method, path,
            // body and sender (binding, "Invariants"); then the user of the
            // sender, without which the answer is `denied`.
            let result = match (check_version(&req), peer.as_ref()) {
                (Err(e), _) => Err(e),
                (Ok(()), Ok(peer)) => handle(req, receiver.as_ref(), peer, &slot, limits).await,
                (Ok(()), Err(e)) => Err(Error::denied(format!("no peer identity: {e}"))),
            };
            Ok::<_, std::convert::Infallible>(respond(result))
        }
    });
    hyper::server::conn::http1::Builder::new()
        .keep_alive(false)
        .serve_connection(io, service)
        .await
}

fn respond(result: Result<Bytes, Error>) -> Response<Full<Bytes>> {
    let (status, body) = match result {
        Ok(result) => (hyper::StatusCode::OK, result),
        Err(e) => (
            status_of(e.code),
            Bytes::from(serde_json::to_vec(&WireError::from(&e)).expect("error serializes")),
        ),
    };
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/json")
        .header(CONNECTION, "close")
        .body(Full::new(body))
        .expect("valid response")
}

/// Checks the major version of the request.
fn check_version(req: &Request<Incoming>) -> Result<(), Error> {
    let mut values = req.headers().get_all(VERSION_HEADER).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return Err(Error::invalid("one OPCP-Version header is required"));
    };
    let version = value
        .to_str()
        .ok()
        .and_then(decimal)
        .ok_or_else(|| Error::invalid("OPCP-Version must be a decimal integer"))?;
    if !is_supported(version) {
        return Err(Error::unsupported_version(format!(
            "version {version} is not implemented"
        )));
    }
    Ok(())
}

/// The result of a request: its body on success.
async fn handle<P, R>(
    req: Request<Incoming>,
    receiver: &R,
    peer: &P,
    slot: &ReceivedSlot,
    limits: Limits,
) -> Result<Bytes, Error>
where
    R: Receiver<P, Bytes, OwnedFd>,
{
    // The version and the user of the sender were checked by the caller;
    // then the order of the core: operation (with the method), permission,
    // arguments. Up to the arguments everything comes from the head, so the
    // body is still unread and, with `Expect: 100-continue`, unsent.
    if req.method() != Method::POST {
        return Err(Error::invalid("only POST is allowed"));
    }
    if req.uri().query().is_some() {
        return Err(Error::invalid("the target URI must not have a query"));
    }
    // Compared octet by octet: the path is not percent-decoded.
    let path = req.uri().path().strip_prefix('/').unwrap_or_default();
    let operation = match [DELIVER, TARGETS].into_iter().find(|o| *o == path) {
        Some(o) if receiver.implements(o) => o,
        _ => return Err(Error::unsupported(format!("operation `{path}`"))),
    };
    let declared_size = match req.headers().get(CONTENT_LENGTH) {
        Some(v) => Some(
            v.to_str()
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or_else(|| Error::invalid("bad Content-Length"))?,
        ),
        None => None,
    };
    receiver.admit(
        peer,
        &Admission {
            operation,
            declared_size,
        },
    )?;

    if declared_size.is_some_and(|n| n > limits.max_body) {
        return Err(Error::too_large(
            "body larger than this receiver holds in memory",
        ));
    }
    // Received with the first bytes, before the head was parsed.
    let received = slot
        .lock()
        .expect("slot poisoned")
        .take()
        .unwrap_or_default();
    if received.truncated {
        return Err(Error::failed("not every file descriptor was received"));
    }
    if received.fds.len() > limits.max_handles {
        return Err(Error::too_large(format!(
            "at most {} handles in one request",
            limits.max_handles
        )));
    }

    let content_type = req
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| MediaType::parse(v).ok())
        .ok_or_else(|| Error::invalid("missing or bad Content-Type"))?;
    let body = req.into_body();
    if operation == TARGETS {
        // No arguments: `{}`, in a JSON body.
        if content_type.essence() != "application/json" {
            return Err(Error::invalid("Content-Type must be application/json"));
        }
        ijson_object::<serde_json::Map<String, serde_json::Value>>(&read_all(body, limits).await?)
            .map_err(|e| Error::invalid(format!("arguments: {e}")))?;
        let targets = receiver.targets(peer).await?;
        check_distinct(&targets).map_err(|e| Error::failed(e.to_string()))?;
        let json = serde_json::to_vec(&WireTargets::from_core(&targets)).expect("serializes");
        return Ok(Bytes::from(json));
    }
    let (arguments, parts) = match content_type.essence().as_str() {
        "application/json" => {
            let args = parse_arguments(&read_all(body, limits).await?)?;
            if args
                .content()
                .iter()
                .any(|c| matches!(c.bytes(), Some(B::Data(_))))
            {
                return Err(Error::invalid(
                    "`data` is carried only in a multipart/form-data body",
                ));
            }
            (args, BTreeMap::new())
        }
        "multipart/form-data" => read_multipart(body, content_type.as_str(), limits).await?,
        _ => {
            return Err(Error::invalid(
                "Content-Type must be application/json or multipart/form-data",
            ));
        }
    };
    let deliver = resolve(arguments, parts, received)?;
    receiver.deliver(peer, deliver).await?;
    Ok(Bytes::from_static(b"{}"))
}

fn parse_arguments(json: &[u8]) -> Result<Deliver<u64, u64>, Error> {
    ijson_object::<WireDeliver>(json)
        .map_err(|e| Error::invalid(format!("arguments: {e}")))?
        .into_core()
}

async fn read_all(body: Incoming, limits: Limits) -> Result<Bytes, Error> {
    Limited::new(body, limits.max_body as usize)
        .collect()
        .await
        .map(|b| b.to_bytes())
        .map_err(|e| match e.downcast::<http_body_util::LengthLimitError>() {
            Ok(_) => Error::too_large("body too large"),
            Err(e) => Error::failed(format!("reading the body: {e}")),
        })
}

/// Reads the `arguments` part, then the data parts in increasing order of
/// their integer. Parts that no content item names are read and dropped.
async fn read_multipart(
    body: Incoming,
    content_type: &str,
    limits: Limits,
) -> Result<(Deliver<u64, u64>, BTreeMap<u64, Bytes>), Error> {
    let boundary =
        multer::parse_boundary(content_type).map_err(|e| Error::invalid(e.to_string()))?;
    let stream = BodyStream::new(body).filter_map(|f| async move {
        match f {
            Ok(frame) => frame.into_data().ok().map(Ok),
            Err(e) => Some(Err(e)),
        }
    });
    let constraints = multer::Constraints::new()
        .size_limit(multer::SizeLimit::new().whole_stream(limits.max_body));
    let mut mp = multer::Multipart::with_constraints(stream, boundary, constraints);
    let mp_err = |e: multer::Error| match e {
        multer::Error::StreamSizeExceeded { .. } => Error::too_large("body too large"),
        e => Error::invalid(format!("multipart: {e}")),
    };

    let first = mp
        .next_field()
        .await
        .map_err(mp_err)?
        .ok_or_else(|| Error::invalid("empty multipart body"))?;
    if first.name() != Some("arguments") || !is_type(&first, "application/json") {
        return Err(Error::invalid(
            "the first part must be `arguments`, application/json",
        ));
    }
    let arguments = parse_arguments(&first.bytes().await.map_err(mp_err)?)?;
    if !arguments
        .content()
        .iter()
        .any(|c| matches!(c.bytes(), Some(B::Data(_))))
    {
        return Err(Error::invalid(
            "a multipart/form-data body is for content with `data`",
        ));
    }
    let named: BTreeSet<u64> = arguments
        .content()
        .iter()
        .filter_map(|c| match c.bytes() {
            Some(B::Data(i)) => Some(*i),
            _ => None,
        })
        .collect();

    let mut parts = BTreeMap::new();
    let mut last = None;
    while let Some(mut field) = mp.next_field().await.map_err(mp_err)? {
        let n = field
            .name()
            .and_then(part_name)
            .ok_or_else(|| Error::invalid("a data part is named by a decimal integer"))?;
        if last.is_some_and(|l| n <= l) {
            return Err(Error::invalid(
                "data parts follow in increasing order, each integer once",
            ));
        }
        last = Some(n);
        if !is_type(&field, "application/octet-stream") {
            return Err(Error::invalid(
                "data parts must be application/octet-stream",
            ));
        }
        if named.contains(&n) {
            parts.insert(n, field.bytes().await.map_err(mp_err)?);
        } else {
            while field.chunk().await.map_err(mp_err)?.is_some() {}
        }
    }
    Ok((arguments, parts))
}

fn is_type(field: &multer::Field<'_>, essence: &str) -> bool {
    field
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| MediaType::parse(v).ok())
        .is_some_and(|m| m.essence() == essence)
}

/// Replaces `data` and `handle` indices by the parts and descriptors. What
/// no item names is dropped: descriptors are closed, parts discarded.
fn resolve(
    d: Deliver<u64, u64>,
    mut parts: BTreeMap<u64, Bytes>,
    received: Received,
) -> Result<IncomingDeliver, Error> {
    let mut fds: Vec<Option<OwnedFd>> = received.fds.into_iter().map(Some).collect();
    let target = d.target().cloned();
    // No two items name the same handle (checked with the arguments), and
    // parts are unique by name, so each one moves into its item.
    let content = d
        .into_content()
        .into_iter()
        .map(|c| {
            c.try_map(
                |i| {
                    parts
                        .remove(&i)
                        .ok_or_else(|| Error::invalid(format!("no part for data {i}")))
                },
                |i| {
                    usize::try_from(i)
                        .ok()
                        .and_then(|i| fds.get_mut(i))
                        .and_then(Option::take)
                        .ok_or_else(|| Error::invalid(format!("no file descriptor for handle {i}")))
                },
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Deliver::new(content)
        .expect("non-empty by construction")
        .with_target(target))
}
