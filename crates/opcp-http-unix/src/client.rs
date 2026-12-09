//! The sending side: one connection per request, and one request per
//! connection.

use std::future::Future;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::Path;
use std::pin::Pin;
use std::sync::Mutex;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::{Body, Frame, SizeHint};
use hyper::header::{CONTENT_LENGTH, CONTENT_TYPE, EXPECT, HOST};
use hyper::{Method, Request, StatusCode};
use opcp_core::{Call, Deliver, Error, Manifest, Object, SendError, Target, VERSION};
use tokio::net::UnixStream;
use tokio::sync::oneshot;

use crate::fd::{FdStream, MAX_HANDLES};
use crate::syntax::VERSION_HEADER;
use crate::wire::{Outgoing, WireError, WireTargets, call_result, ijson, ijson_object};
use crate::{multipart, status};

/// Content as the sender passes it: `data` in memory, `handle` as an open file.
pub type OutgoingDeliver = Deliver<Bytes, OwnedFd>;

/// A program operation as the sender passes it, with its content items as
/// in [`OutgoingDeliver`].
pub type OutgoingCall = Call<Bytes, OwnedFd>;

/// Most bytes read from an error or result body.
const MAX_RESPONSE: usize = 64 * 1024;

/// How long the sender waits for `100 Continue` before sending the body.
const CONTINUE_WAIT: Duration = Duration::from_secs(1);

/// How the transport failed, or why the request cannot be carried.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("{0} handles in one request; this binding carries at most {MAX_HANDLES}")]
    TooManyHandles(usize),
    #[error("i/o: {0}")]
    Io(#[from] io::Error),
    #[error("http: {0}")]
    Http(#[from] hyper::Error),
    #[error("the receiver closed the connection before answering")]
    NoResponse,
    #[error("the result is larger than this sender reads")]
    ResultTooLarge,
    #[error("the result does not meet the specification: {0}")]
    MalformedResult(String),
}

/// A result that does not meet the specification: the outcome is unknown.
fn malformed(e: impl std::fmt::Display) -> SendError<ClientError> {
    SendError::Interrupted(ClientError::MalformedResult(e.to_string()))
}

/// How long a sender retries `connect()` while the listen queue of the
/// receiver is full.
const QUEUE_FULL_WAIT: Duration = Duration::from_secs(1);

/// A connection to a receiver, on which one request is made.
#[derive(Debug)]
pub struct Channel {
    stream: UnixStream,
}

impl Channel {
    /// Opens a connection to the socket at `path`. See [`is_absent`] for the
    /// failures that mean that nobody accepts channels there.
    pub async fn connect(path: &Path) -> io::Result<Self> {
        let deadline = tokio::time::Instant::now() + QUEUE_FULL_WAIT;
        loop {
            match UnixStream::connect(path).await {
                Ok(stream) => return Ok(Self { stream }),
                // Linux answers a non-blocking `connect()` with `EAGAIN` while
                // the queue of pending connections is full.
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        && tokio::time::Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// The socket, to obtain the identity of the receiver from it.
    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.stream.as_fd()
    }

    /// Makes `deliver` on this connection.
    pub async fn deliver(self, request: OutgoingDeliver) -> Result<(), SendError<ClientError>> {
        let out = Outgoing::deliver(request);
        let body = post(self.stream, "/", out, false).await?;
        // The result is empty: a JSON object, whose fields are ignored.
        ijson_object::<serde_json::Map<String, serde_json::Value>>(&body)
            .map(drop)
            .map_err(malformed)
    }

    /// Makes `targets` on this connection. A result that does not meet the
    /// specification, such as one with repeated identifiers, leaves the
    /// outcome unknown.
    pub async fn targets(self) -> Result<Vec<Target>, SendError<ClientError>> {
        let body = get(self.stream, "/targets").await?;
        ijson_object::<WireTargets>(&body)
            .and_then(WireTargets::into_core)
            .map_err(malformed)
    }

    /// Makes `describe` on this connection: the manifest of the instance. A
    /// result that is not a valid manifest leaves the outcome unknown; the
    /// syntax that the profile gives to `id` is checked by the profile.
    pub async fn describe(self) -> Result<Manifest, SendError<ClientError>> {
        let body = get(self.stream, "/").await?;
        let v = ijson(&body).map_err(malformed)?;
        Manifest::from_json(&v).map_err(malformed)
    }

    /// Makes `call` on this connection: the result of the program
    /// operation, without its top-level fields that start with `_`. A
    /// result that does not meet the specification leaves the outcome
    /// unknown. Error codes that the program names are kept
    /// ([`opcp_core::ErrorCode::Program`]).
    pub async fn call(self, request: OutgoingCall) -> Result<Object, SendError<ClientError>> {
        let (name, out) = Outgoing::call(request);
        let body = post(self.stream, &format!("/{name}"), out, true).await?;
        call_result(&body).map_err(malformed)
    }
}

/// `connect()` failed because the socket does not exist, nobody listens on
/// it, or the sender is not permitted to connect to it.
pub fn is_absent(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::PermissionDenied
    )
}

/// Sends `deliver` to whoever listens on `socket`, without resolution and
/// without checking the identity of the receiver.
pub async fn deliver(
    socket: &Path,
    request: OutgoingDeliver,
) -> Result<(), SendError<ClientError>> {
    match Channel::connect(socket).await {
        Ok(c) => c.deliver(request).await,
        Err(e) if is_absent(&e) => Err(SendError::Unreachable),
        Err(e) => Err(SendError::Unsendable(e.into())),
    }
}

/// Sends a `POST` request with the arguments of `out`: JSON when it marks
/// no content item, and `multipart/form-data` otherwise.
async fn post(
    stream: UnixStream,
    path: &str,
    out: Outgoing<Bytes, OwnedFd>,
    program: bool,
) -> Result<Bytes, SendError<ClientError>> {
    if out.handles.len() > MAX_HANDLES {
        return Err(SendError::Unsendable(ClientError::TooManyHandles(
            out.handles.len(),
        )));
    }
    let arguments = serde_json::to_vec(&out.arguments).expect("arguments serialize");
    let body = if out.pointers.is_empty() {
        Payload::Json(arguments)
    } else {
        let content = serde_json::to_vec(&out.pointers).expect("pointers serialize");
        Payload::Multipart(multipart::encode(&arguments, &content, &out.data))
    };
    call(stream, out.handles, Method::POST, path, body, program).await
}

/// Sends a `GET` request, which has no content.
async fn get(stream: UnixStream, path: &str) -> Result<Bytes, SendError<ClientError>> {
    call(stream, Vec::new(), Method::GET, path, Payload::None, false).await
}

enum Payload {
    None,
    Json(Vec<u8>),
    Multipart(multipart::Multipart),
}

/// Sends one operation over a connected stream and reads its outcome: the
/// body of the result on success. Once connected, any failure leaves the
/// outcome unknown.
async fn call(
    stream: UnixStream,
    fds: Vec<OwnedFd>,
    method: Method,
    path: &str,
    body: Payload,
    program: bool,
) -> Result<Bytes, SendError<ClientError>> {
    let io = FdStream::sender(stream, fds);
    let (mut sender, conn) = hyper::client::conn::http1::handshake::<_, GatedBody>(io)
        .await
        .map_err(|e| SendError::Interrupted(e.into()))?;
    let conn = tokio::spawn(conn);

    let builder = Request::builder()
        .method(method)
        .uri(path)
        .header(HOST, "localhost")
        .header(VERSION_HEADER, VERSION.to_string());
    let request = match body {
        Payload::None => builder.body(GatedBody::open(Bytes::new())),
        Payload::Json(arguments) => builder
            .header(CONTENT_TYPE, "application/json")
            .header(CONTENT_LENGTH, arguments.len())
            .body(GatedBody::open(arguments.into())),
        Payload::Multipart(mp) => {
            let (body, gate) = GatedBody::gated(mp.body.clone());
            let mut req = builder
                .header(CONTENT_TYPE, mp.content_type())
                .header(CONTENT_LENGTH, mp.body.len())
                .header(EXPECT, "100-continue")
                .body(body)
                .expect("valid request");
            // The body is released when `100 Continue` arrives or after
            // `CONTINUE_WAIT` without an answer, and never if a final response
            // comes first (hyper's client does not wait, #3833).
            let gate = Mutex::new(Some(gate));
            hyper::ext::on_informational(&mut req, move |res| {
                if res.status() == StatusCode::CONTINUE {
                    if let Some(g) = gate.lock().expect("gate poisoned").take() {
                        let _ = g.send(());
                    }
                }
            });
            Ok(req)
        }
    }
    .expect("valid request");

    let outcome = async {
        let response = sender.send_request(request).await?;
        let status = response.status();
        let body = http_body_util::Limited::new(response.into_body(), MAX_RESPONSE)
            .collect()
            .await;
        Ok::<_, ClientError>((status, body.ok().map(|b| b.to_bytes())))
    }
    .await;
    conn.abort();
    // A panic in the connection task is a bug; do not hide it.
    if let Err(e) = conn.await {
        if e.is_panic() {
            std::panic::resume_unwind(e.into_panic());
        }
    }

    let (status, body) = match outcome {
        Ok(v) => v,
        Err(ClientError::Http(e)) if e.is_incomplete_message() => {
            return Err(SendError::Interrupted(ClientError::NoResponse));
        }
        Err(e) => return Err(SendError::Interrupted(e)),
    };
    if status == StatusCode::OK {
        return body.ok_or(SendError::Interrupted(ClientError::ResultTooLarge));
    }
    let error = match body.and_then(|b| WireError::parse(&b)) {
        Some(e) if program => e.into_program_error(),
        Some(e) => Error::from(e),
        None => Error::new(status::code_of(status)),
    };
    Err(SendError::Rejected(error))
}

/// A request body that can hold its bytes until `100 Continue`, for at most
/// `CONTINUE_WAIT`.
#[derive(Debug)]
pub(crate) struct GatedBody {
    gate: Gate,
    data: Option<Bytes>,
    len: u64,
}

#[derive(Debug)]
enum Gate {
    Open,
    Waiting(oneshot::Receiver<()>, Pin<Box<tokio::time::Sleep>>),
    /// A final response came first: the body is never sent. The connection
    /// is dropped once the response is read.
    Shut,
}

impl GatedBody {
    fn open(data: Bytes) -> Self {
        Self {
            gate: Gate::Open,
            len: data.len() as u64,
            data: Some(data),
        }
    }
    fn gated(data: Bytes) -> (Self, oneshot::Sender<()>) {
        let (tx, rx) = oneshot::channel();
        (
            Self {
                gate: Gate::Waiting(rx, Box::pin(tokio::time::sleep(CONTINUE_WAIT))),
                len: data.len() as u64,
                data: Some(data),
            },
            tx,
        )
    }
}

impl Body for GatedBody {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let this = self.get_mut();
        match &mut this.gate {
            Gate::Open => {}
            Gate::Shut => return Poll::Pending,
            Gate::Waiting(rx, wait) => match Pin::new(rx).poll(cx) {
                Poll::Ready(Ok(())) => this.gate = Gate::Open,
                Poll::Ready(Err(_)) => {
                    this.gate = Gate::Shut;
                    return Poll::Pending;
                }
                Poll::Pending => match wait.as_mut().poll(cx) {
                    Poll::Ready(()) => this.gate = Gate::Open,
                    Poll::Pending => return Poll::Pending,
                },
            },
        }
        Poll::Ready(this.data.take().map(|d| Ok(Frame::data(d))))
    }

    fn is_end_stream(&self) -> bool {
        self.data.is_none()
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.len)
    }
}
