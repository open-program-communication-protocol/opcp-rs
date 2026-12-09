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
use hyper::header::{CONNECTION, CONTENT_LENGTH, CONTENT_TYPE, TRANSFER_ENCODING};
use hyper::{Method, Request, Response};
use opcp_core::call::check_fields;
use opcp_core::target::check_distinct;
use opcp_core::version::is_supported;
use opcp_core::{Admission, Bytes as B, Deliver, Error, Marked, MediaType, Name, Op, Receiver};
use serde_json::{Map, Value};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Semaphore;

use crate::fd::{FdStream, MAX_HANDLES, Received, ReceivedSlot};
use crate::status::status_of;
use crate::syntax::{VERSION_HEADER, decimal, part_name};
use crate::wire::{self, WireError, WireTargets, call_from, deliver_from, ijson};

/// Content as the receiver gets it: `data` in memory, `handle` as an open file.
pub type IncomingDeliver = Deliver<Bytes, OwnedFd>;

/// A program operation as the receiver gets it, with its content items as
/// in [`IncomingDeliver`].
pub type IncomingCall = opcp_core::Call<Bytes, OwnedFd>;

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
            status_of(&e.code),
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

/// The operation of a request, from its method and path.
enum Route {
    Describe,
    Targets,
    Deliver,
    Call(Name),
}

impl Route {
    fn op(&self) -> Op<'_> {
        match self {
            Route::Describe => Op::Describe,
            Route::Targets => Op::Targets,
            Route::Deliver => Op::Deliver,
            Route::Call(n) => Op::Call(n),
        }
    }
}

/// `GET /` is `describe`, `GET /targets` is `targets`, `POST /` is
/// `deliver` and `POST /<name>` is `call`, in HTTP/1.1. The path is compared octet by
/// octet, without percent-decoding.
fn route(req: &Request<Incoming>) -> Result<Route, Error> {
    if req.version() != hyper::Version::HTTP_11 {
        return Err(Error::invalid("the request must be HTTP/1.1"));
    }
    if req.uri().query().is_some() {
        return Err(Error::invalid("the target URI must not have a query"));
    }
    let path = req.uri().path();
    match *req.method() {
        Method::GET => match path {
            "/" => Ok(Route::Describe),
            "/targets" => Ok(Route::Targets),
            _ => Err(Error::unsupported(format!("GET {path}"))),
        },
        Method::POST => match path.strip_prefix('/') {
            Some("") => Ok(Route::Deliver),
            Some(name) => Name::new(name)
                .map(Route::Call)
                .map_err(|_| Error::invalid(format!("POST {path}: not / nor / and a name"))),
            None => Err(Error::invalid(format!("POST {path}"))),
        },
        _ => Err(Error::invalid("only GET and POST are allowed")),
    }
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
    P: Sync,
    R: Receiver<P, Bytes, OwnedFd>,
{
    // The version and the user of the sender were checked by the caller;
    // then the order of the core: operation, permission, arguments. Up to
    // the arguments everything comes from the head, so the body is still
    // unread and, with `Expect: 100-continue`, unsent.
    let route = route(&req)?;
    if !receiver.implements(peer, &route.op()) {
        return Err(Error::unsupported(route.op().to_string()));
    }
    let declared_size = match req.headers().get(CONTENT_LENGTH) {
        Some(v) => Some(
            v.to_str()
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or_else(|| Error::invalid("bad Content-Length"))?,
        ),
        None => None,
    };
    receiver
        .permit(
            peer,
            &Admission {
                op: route.op(),
                declared_size,
            },
        )
        .await?;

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

    let chunked = req.headers().contains_key(TRANSFER_ENCODING);
    if req.method() == Method::GET {
        // A GET request has no content.
        if chunked || declared_size.is_some_and(|n| n != 0) {
            return Err(Error::invalid("a GET request has no content"));
        }
        return match route {
            Route::Describe => {
                let m = receiver.describe(peer).await?;
                if !m.has_distinct_operations() {
                    return Err(Error::failed("the manifest repeats an operation"));
                }
                Ok(json_bytes(&m.to_json()))
            }
            _ => {
                let targets = receiver.targets(peer).await?;
                check_distinct(&targets).map_err(|e| Error::failed(e.to_string()))?;
                Ok(Bytes::from(
                    serde_json::to_vec(&WireTargets::from_core(&targets)).expect("serializes"),
                ))
            }
        };
    }

    // POST: the arguments, `{}` when the content is empty.
    let content_type = req
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| MediaType::parse(v).ok());
    let empty = declared_size == Some(0) || (declared_size.is_none() && !chunked);
    let (arguments, marked) = if empty {
        (Value::Object(Map::new()), Vec::new())
    } else {
        read_arguments(req.into_body(), content_type, limits).await?
    };
    let marked = attach(marked, received)?;
    match route {
        Route::Deliver => {
            let deliver = deliver_from(arguments, marked)?;
            receiver.deliver(peer, deliver).await?;
            Ok(Bytes::from_static(b"{}"))
        }
        Route::Call(name) => {
            let call = call_from(name, arguments, marked)?;
            let result = receiver.call(peer, call).await?;
            check_fields(&result)
                .map_err(|k| Error::failed(format!("the result has the field {k:?}")))?;
            Ok(json_bytes(&Value::Object(result)))
        }
        Route::Describe | Route::Targets => unreachable!("GET"),
    }
}

fn json_bytes(v: &Value) -> Bytes {
    Bytes::from(serde_json::to_vec(v).expect("JSON serializes"))
}

/// Reads the arguments of a `POST` request whose content may not be empty:
/// a JSON body, or a `multipart/form-data` body that marks content items.
/// Content that turns out to be empty is `{}`, whatever its `Content-Type`.
async fn read_arguments(
    body: Incoming,
    content_type: Option<MediaType>,
    limits: Limits,
) -> Result<(Value, Vec<Marked<Bytes, u64>>), Error> {
    let is_multipart = content_type
        .as_ref()
        .is_some_and(|m| m.essence() == "multipart/form-data");
    if !is_multipart {
        let bytes = read_all(body, limits).await?;
        if bytes.is_empty() {
            return Ok((Value::Object(Map::new()), Vec::new()));
        }
        if content_type.is_none_or(|m| m.essence() != "application/json") {
            return Err(Error::invalid(
                "Content-Type must be application/json or multipart/form-data",
            ));
        }
        let arguments = arguments_json(&bytes)?;
        return Ok((arguments, Vec::new()));
    }
    let mut frames = BodyStream::new(body);
    // The first bytes tell whether the content is empty.
    let first = loop {
        match frames.next().await {
            None => return Ok((Value::Object(Map::new()), Vec::new())),
            Some(Err(e)) => return Err(Error::failed(format!("reading the body: {e}"))),
            Some(Ok(f)) => match f.into_data() {
                Ok(d) if !d.is_empty() => break d,
                _ => {}
            },
        }
    };
    let rest = frames.filter_map(|f| async move {
        match f {
            Ok(frame) => frame.into_data().ok().map(Ok),
            Err(e) => Some(Err(e)),
        }
    });
    let stream = futures_util::stream::once(async { Ok(first) }).chain(rest);
    let content_type = content_type.expect("multipart");
    read_multipart(stream, content_type.as_str(), limits).await
}

fn arguments_json(bytes: &[u8]) -> Result<Value, Error> {
    let v = ijson(bytes).map_err(|e| Error::invalid(format!("arguments: {e}")))?;
    if !v.is_object() {
        return Err(Error::invalid("the arguments are a JSON object"));
    }
    Ok(v)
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

/// Reads the `arguments` part, the `content` part and then the data parts
/// in increasing order of their integer. The marked items come back with
/// their bytes for `data` and the index of their file descriptor for
/// `handle`. Parts that no marked item names are read and dropped.
async fn read_multipart<S>(
    stream: S,
    content_type: &str,
    limits: Limits,
) -> Result<(Value, Vec<Marked<Bytes, u64>>), Error>
where
    S: futures_util::Stream<Item = Result<Bytes, hyper::Error>> + Send + 'static,
{
    let boundary =
        multer::parse_boundary(content_type).map_err(|e| Error::invalid(e.to_string()))?;
    let constraints = multer::Constraints::new()
        .size_limit(multer::SizeLimit::new().whole_stream(limits.max_body));
    let mut mp = multer::Multipart::with_constraints(stream, boundary, constraints);
    let mp_err = |e: multer::Error| match e {
        multer::Error::StreamSizeExceeded { .. } => Error::too_large("body too large"),
        e => Error::invalid(format!("multipart: {e}")),
    };

    let mut json_part = async |name: &str| {
        let field = mp
            .next_field()
            .await
            .map_err(mp_err)?
            .filter(|f| f.name() == Some(name) && is_type(f, "application/json"))
            .ok_or_else(|| {
                Error::invalid(format!("the part `{name}`, application/json, is missing"))
            })?;
        field.bytes().await.map_err(mp_err)
    };
    let arguments = arguments_json(&json_part("arguments").await?)?;
    let pointers: Vec<String> = ijson(&json_part("content").await?)
        .ok()
        .and_then(|v| serde_json::from_value(v).ok())
        .ok_or_else(|| Error::invalid("the part `content` is a JSON array of strings"))?;
    if pointers.is_empty() {
        return Err(Error::invalid(
            "a multipart/form-data body is for content with data or handle",
        ));
    }
    let marked = wire::marked(&arguments, &pointers)?;
    let named: BTreeSet<u64> = marked
        .iter()
        .filter_map(|m| match m.content.bytes() {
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
    let marked = marked
        .into_iter()
        .map(|m| {
            let content = m.content.try_map(
                |i| {
                    parts
                        .get(&i)
                        .cloned()
                        .ok_or_else(|| Error::invalid(format!("no part for data {i}")))
                },
                Ok,
            )?;
            Ok(Marked {
                pointer: m.pointer,
                content,
            })
        })
        .collect::<Result<_, Error>>()?;
    Ok((arguments, marked))
}

fn is_type(field: &multer::Field<'_>, essence: &str) -> bool {
    field
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| MediaType::parse(v).ok())
        .is_some_and(|m| m.essence() == essence)
}

/// Replaces `handle` indices by the file descriptors received. What no
/// marked item names is closed.
fn attach(
    marked: Vec<Marked<Bytes, u64>>,
    received: Received,
) -> Result<Vec<Marked<Bytes, OwnedFd>>, Error> {
    let mut fds: Vec<Option<OwnedFd>> = received.fds.into_iter().map(Some).collect();
    // No two items name the same handle (checked with the marks).
    marked
        .into_iter()
        .map(|m| {
            let content = m.content.try_map(Ok, |i| {
                usize::try_from(i)
                    .ok()
                    .and_then(|i| fds.get_mut(i))
                    .and_then(Option::take)
                    .ok_or_else(|| Error::invalid(format!("no file descriptor for handle {i}")))
            })?;
            Ok(Marked {
                pointer: m.pointer,
                content,
            })
        })
        .collect()
}
