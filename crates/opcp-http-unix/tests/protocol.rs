//! Versions, connections, the order of checks and resource limits, against
//! raw peers where the bytes on the socket matter.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use opcp_core::{Deliver, ErrorCode, SendError};
use opcp_http_unix::{Endpoint, Limits, deliver, serve};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

const OK_BODY: &str = r#"{"content":[{"media_type":"text/plain","text":"x"}]}"#;

/// A request with these extra header lines (each ending in CRLF).
fn request(line: &str, headers: &str, body: &str) -> String {
    format!(
        "{line} HTTP/1.1\r\nHost: localhost\r\n{headers}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

async fn raw(path: &std::path::Path, req: &str) -> String {
    let mut s = UnixStream::connect(path).await.unwrap();
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    out
}

fn status_and_body(out: &str) -> (&str, &str) {
    let status = &out[9..12];
    let body = out.split_once("\r\n\r\n").map_or("", |(_, b)| b);
    (status, body)
}

/// A request in another version of HTTP is `invalid`.
#[tokio::test]
async fn http_version() {
    let (path, rec) = start("http-version", Recorder::default());
    for line in ["POST / HTTP/1.0", "GET /targets HTTP/1.0"] {
        let req = request("", "OPCP-Version: 0\r\n", OK_BODY).replacen(" HTTP/1.1", line, 1);
        let out = raw(&path, &req).await;
        let (status, body) = status_and_body(&out);
        assert_eq!(status, "400", "{line}: {out}");
        assert!(body.starts_with(r#"{"code":"invalid""#), "{line}: {out}");
    }
    assert!(rec.got.lock().unwrap().is_empty());
}

#[tokio::test]
async fn version_header() {
    let (path, rec) = start("version", Recorder::default());
    let ok = raw(&path, &request("POST /", "OPCP-Version: 0\r\n", OK_BODY)).await;
    assert_eq!(status_and_body(&ok), ("200", "{}"));

    for headers in [
        "",
        "OPCP-Version: 00\r\n",
        "OPCP-Version: +0\r\n",
        "OPCP-Version: 0.1\r\n",
        "OPCP-Version: zero\r\n",
        "OPCP-Version: \r\n",
        "OPCP-Version: 0\r\nOPCP-Version: 0\r\n",
    ] {
        let out = raw(&path, &request("POST /", headers, OK_BODY)).await;
        let (status, body) = status_and_body(&out);
        assert_eq!(status, "400", "{headers:?}: {out}");
        assert!(
            body.starts_with(r#"{"code":"invalid""#),
            "{headers:?}: {out}"
        );
    }

    for v in ["1", "18446744073709551616000"] {
        let out = raw(
            &path,
            &request("POST /", &format!("OPCP-Version: {v}\r\n"), OK_BODY),
        )
        .await;
        let (status, body) = status_and_body(&out);
        assert_eq!(status, "400", "{out}");
        assert!(
            body.starts_with(r#"{"code":"unsupported_version""#)
                && body.ends_with(r#""versions":[0]}"#),
            "{out}"
        );
    }
    assert_eq!(rec.got.lock().unwrap().len(), 1);
}

/// The sender takes `versions` from an `unsupported_version` answer.
#[tokio::test]
async fn sender_reads_unsupported_version() {
    let path = temp_socket("reads-version");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        let _ = s.read(&mut buf).await.unwrap();
        let body = r#"{"code":"unsupported_version","versions":[1,2]}"#;
        s.write_all(
            format!(
                "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    });
    match deliver(&path, Deliver::new(vec![text("x")]).unwrap()).await {
        Err(SendError::Rejected(e)) => {
            assert_eq!(e.code, ErrorCode::UnsupportedVersion);
            assert_eq!(e.versions, vec![1, 2]);
        }
        other => panic!("{other:?}"),
    }
}

/// One request per connection: the response says `Connection: close`, the
/// receiver closes after it, and a second request on the connection is not
/// served.
#[tokio::test]
async fn one_request_per_connection() {
    let (path, rec) = start("one-request", Recorder::default());
    let one = request("POST /", "OPCP-Version: 0\r\n", OK_BODY);
    let out = raw(&path, &format!("{one}{one}")).await;
    assert_eq!(out.matches("HTTP/1.1 ").count(), 1, "{out}");
    let head = out.split_once("\r\n\r\n").unwrap().0.to_ascii_lowercase();
    assert!(head.contains("\r\nconnection: close"), "{out}");
    assert_eq!(rec.got.lock().unwrap().len(), 1);
}

/// The order of the core: version, user, operation, permission, arguments.
#[tokio::test]
async fn order_of_checks() {
    struct Nobody;
    impl opcp_http_unix::PeerIdentity for Nobody {
        type Peer = u32;
        fn identify(&self, _: std::os::fd::BorrowedFd<'_>) -> std::io::Result<u32> {
            Err(std::io::Error::other("no identity"))
        }
    }
    let nobody = temp_socket("order-nobody");
    let endpoint = Endpoint::bind(&nobody).unwrap();
    tokio::spawn(async move {
        serve(
            &endpoint,
            Arc::new(Recorder::default()),
            Arc::new(Nobody),
            Limits::default(),
        )
        .await
    });
    let (denying, _) = start(
        "order-deny",
        Recorder {
            deny_uid: Some(uid()),
            ..Default::default()
        },
    );
    let (open, _) = start("order-open", Recorder::default());

    let v0 = "OPCP-Version: 0\r\n";
    let v9 = "OPCP-Version: 9\r\n";
    let cases = [
        // The version comes before the user, whatever the method and path.
        (&nobody, "GET /nothing", "", "{", "invalid"),
        (&nobody, "GET /nothing", v9, "{", "unsupported_version"),
        // No user beats the operation.
        (&nobody, "GET /nothing", v0, "{", "denied"),
        // The version comes before the method and the operation.
        (&denying, "POST /open", "", OK_BODY, "invalid"),
        (&denying, "GET /open", v9, OK_BODY, "unsupported_version"),
        // The operation comes before the permission.
        (&denying, "POST /open", v0, OK_BODY, "unsupported"),
        (&denying, "GET /deliver", v0, OK_BODY, "unsupported"),
        (&denying, "GET /", v0, OK_BODY, "unsupported"),
        (&denying, "PUT /", v0, OK_BODY, "invalid"),
        (&denying, "POST /a/b", v0, OK_BODY, "invalid"),
        // The permission comes before the arguments.
        (&denying, "POST /", v0, "{", "denied"),
        (&open, "POST /", v0, "{", "invalid"),
    ];
    for (path, line, headers, body, expected) in cases {
        let out = raw(path, &request(line, headers, body)).await;
        let (_, got) = status_and_body(&out);
        assert!(
            got.starts_with(&format!(r#"{{"code":"{expected}""#)),
            "{line} {headers:?} {body}: {out}"
        );
    }
}

#[tokio::test]
async fn connections_served_at_once_are_limited() {
    let limits = Limits {
        max_connections: 1,
        ..Limits::default()
    };
    let (path, rec) = start_with("max-connections", Recorder::default(), limits);
    let idle = UnixStream::connect(&path).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut waiting = UnixStream::connect(&path).await.unwrap();
    waiting
        .write_all(request("POST /", "OPCP-Version: 0\r\n", OK_BODY).as_bytes())
        .await
        .unwrap();
    let mut b = [0u8; 1];
    assert!(
        tokio::time::timeout(Duration::from_millis(300), waiting.read(&mut b))
            .await
            .is_err(),
        "a second connection was served at once"
    );
    drop(idle);
    let mut out = String::new();
    tokio::time::timeout(Duration::from_secs(5), waiting.read_to_string(&mut out))
        .await
        .unwrap()
        .unwrap();
    assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    assert_eq!(rec.got.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn handles_per_request_are_limited() {
    use std::os::fd::AsFd;
    let limits = Limits {
        max_handles: 2,
        ..Limits::default()
    };
    let (path, rec) = start_with("max-fds", Recorder::default(), limits);
    let fds = [pipe_with(b"a"), pipe_with(b"b"), pipe_with(b"c")];
    let body = r#"{"content":[{"media_type":"text/plain","handle":0}]}"#;
    let req = request("POST /", "OPCP-Version: 0\r\n", body);
    let mut s = UnixStream::connect(&path).await.unwrap();
    let borrowed: Vec<_> = fds.iter().map(|f| f.as_fd()).collect();
    let mut space = vec![std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
    let mut control = rustix::net::SendAncillaryBuffer::new(&mut space);
    assert!(control.push(rustix::net::SendAncillaryMessage::ScmRights(&borrowed)));
    s.writable().await.unwrap();
    let n = rustix::net::sendmsg(
        &s,
        &[std::io::IoSlice::new(req.as_bytes())],
        &mut control,
        rustix::net::SendFlags::empty(),
    )
    .unwrap();
    s.write_all(&req.as_bytes()[n..]).await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    assert!(
        out.starts_with("HTTP/1.1 413") && out.contains(r#""code":"too_large""#),
        "{out}"
    );
    assert!(rec.got.lock().unwrap().is_empty());
}

/// The endpoint listens as soon as it is created, and creating it fails
/// while the path exists.
#[tokio::test]
async fn endpoint_is_created_by_the_receiver() {
    let path = temp_socket("endpoint");
    let endpoint = Endpoint::bind(&path).unwrap();
    // Already listening: a connection is queued before anyone accepts.
    let _queued = UnixStream::connect(&path).await.unwrap();
    assert_eq!(
        Endpoint::bind(&path).unwrap_err().kind(),
        std::io::ErrorKind::AddrInUse
    );
    drop(endpoint);
}

/// Linux answers a non-blocking `connect()` with `EAGAIN` while the queue
/// of pending connections is full: the sender retries for a while, and then
/// treats the instance as not live.
#[tokio::test]
async fn full_queue_is_retried() {
    use rustix::net::{AddressFamily, SocketAddrUnix, SocketType};
    let path = temp_socket("queue-full");
    let fd = rustix::net::socket(AddressFamily::UNIX, SocketType::STREAM, None).unwrap();
    rustix::net::bind(&fd, &SocketAddrUnix::new(&path).unwrap()).unwrap();
    rustix::net::listen(&fd, 0).unwrap();
    // Fill the queue: further non-blocking connections get `EAGAIN`.
    let mut queued = Vec::new();
    loop {
        match std::os::unix::net::UnixStream::connect(&path) {
            Ok(s) if queued.len() < 8 => {
                queued.push(s);
                let probe = rustix::net::socket_with(
                    AddressFamily::UNIX,
                    SocketType::STREAM,
                    rustix::net::SocketFlags::NONBLOCK,
                    None,
                )
                .unwrap();
                match rustix::net::connect(&probe, &SocketAddrUnix::new(&path).unwrap()) {
                    Err(rustix::io::Errno::AGAIN) => break,
                    _ => continue,
                }
            }
            other => panic!("could not fill the queue: {other:?}"),
        }
    }
    let start = std::time::Instant::now();
    let e = opcp_http_unix::Channel::connect(&path).await.unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::WouldBlock);
    assert!(start.elapsed() >= Duration::from_millis(900));
    assert!(!opcp_http_unix::is_absent(&e));

    // Room in the queue while retrying: connected.
    let listener = std::os::unix::net::UnixListener::from(fd);
    let accepting = tokio::task::spawn_blocking(move || {
        std::thread::sleep(Duration::from_millis(200));
        let accepted = listener.accept().unwrap();
        (listener, accepted)
    });
    assert!(opcp_http_unix::Channel::connect(&path).await.is_ok());
    drop((accepting.await.unwrap(), queued));
}

/// The path is compared octet by octet, without decoding; a query, even
/// empty, is `invalid`; `POST` to a path that is neither `/` nor `/` and a
/// name is `invalid`, `GET` to another path is `unsupported`; checked with
/// the operation, before the permission.
#[tokio::test]
async fn path_and_query() {
    let (open, rec) = start("path-open", Recorder::default());
    let (denying, _) = start(
        "path-deny",
        Recorder {
            deny_uid: Some(uid()),
            ..Default::default()
        },
    );
    let v0 = "OPCP-Version: 0\r\n";
    for (path, line, expected) in [
        (&open, "POST /?", "invalid"),
        (&open, "POST /?a=b", "invalid"),
        (&denying, "POST /?a=b", "invalid"),
        (&open, "GET /targets?", "invalid"),
        (&open, "POST /deliv%65r", "invalid"),
        (&open, "POST /%64eliver", "invalid"),
        (&open, "POST /a%20b", "invalid"),
        (&open, "POST /deliver/", "invalid"),
        (&open, "POST //deliver", "invalid"),
        (&open, "POST /1a", "invalid"),
        (&denying, "POST /-a", "invalid"),
        (
            &open,
            format!("POST /{}", "a".repeat(256)).as_str(),
            "invalid",
        ),
        (&open, "DELETE /", "invalid"),
        // A name that the receiver has no program operation for.
        (&open, "POST /deliver", "unsupported"),
        (&open, "POST /Deliver", "unsupported"),
        (&denying, "POST /_x", "unsupported"),
        (
            &open,
            format!("POST /{}", "a".repeat(255)).as_str(),
            "unsupported",
        ),
        (&open, "GET /targets/", "unsupported"),
        (&open, "GET /%74argets", "unsupported"),
        (&open, "GET //", "unsupported"),
    ] {
        let out = raw(path, &request(line, v0, OK_BODY)).await;
        let (_, got) = status_and_body(&out);
        assert!(
            got.starts_with(&format!(r#"{{"code":"{expected}""#)),
            "{line}: {out}"
        );
    }
    assert!(rec.got.lock().unwrap().is_empty());
}

/// A `POST` body has the media type that its arguments need: one without
/// `Content-Type` or with another type is `invalid`, and so is a
/// `multipart/form-data` body that marks nothing. Empty content is `{}`,
/// which `deliver` answers `invalid`.
#[tokio::test]
async fn body_and_content_type() {
    let (path, rec) = start("body-type", Recorder::default());
    let v0 = "OPCP-Version: 0\r\n";
    let head = |line: &str, ct: &str, body: &str| {
        format!(
            "{line} HTTP/1.1\r\nHost: localhost\r\n{v0}{ct}Content-Length: {}\r\n\r\n{body}",
            body.len()
        )
    };
    let ok = "Content-Type: Application/JSON; charset=utf-8\r\n";
    let multipart = |args: &str| {
        let body = format!(
            "--b\r\nContent-Disposition: form-data; name=\"arguments\"\r\nContent-Type: application/json\r\n\r\n{args}\r\n--b--\r\n"
        );
        head(
            "POST /",
            "Content-Type: multipart/form-data; boundary=b\r\n",
            &body,
        )
    };
    let cases = [
        (head("POST /targets", ok, "{}"), "unsupported"),
        (head("POST /", ok, OK_BODY), "200"),
        (head("POST /", "", OK_BODY), "invalid"),
        (head("POST /", ok, ""), "invalid"),
        (
            head("POST /", "Content-Type: text/plain\r\n", OK_BODY),
            "invalid",
        ),
        (multipart(OK_BODY), "invalid"),
    ];
    for (req, expected) in cases {
        let out = raw(&path, &req).await;
        let (status, got) = status_and_body(&out);
        if expected == "200" {
            assert_eq!(status, "200", "{req}: {out}");
        } else {
            assert!(
                got.starts_with(&format!(r#"{{"code":"{expected}""#)),
                "{req}: {out}"
            );
        }
    }
    assert_eq!(rec.got.lock().unwrap().len(), 1);
}

/// `launched` and `unreachable` received as error codes are `failed`.
#[tokio::test]
async fn sender_codes_received_are_failed() {
    for code in ["launched", "unreachable"] {
        let path = temp_socket(&format!("sender-code-{code}"));
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf).await.unwrap();
            let body = format!(r#"{{"code":"{code}"}}"#);
            s.write_all(
                format!(
                    "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        });
        match deliver(&path, Deliver::new(vec![text("x")]).unwrap()).await {
            Err(SendError::Rejected(e)) => assert_eq!(e.code, ErrorCode::Failed, "{code}"),
            other => panic!("{code}: {other:?}"),
        }
    }
}
