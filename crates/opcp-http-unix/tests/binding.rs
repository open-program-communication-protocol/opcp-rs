//! End-to-end tests of the binding: the real client against the real server,
//! and each against a raw peer where the bytes on the socket matter.

mod common;

use std::time::Duration;

use std::os::fd::OwnedFd;

use bytes::Bytes;
use common::*;
use opcp_core::{Content, Deliver, ErrorCode, SendError};
use opcp_http_unix::deliver;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};

fn code<T: std::fmt::Debug>(r: Result<(), SendError<T>>) -> ErrorCode {
    match r {
        Err(SendError::Rejected(e)) => e.code,
        other => panic!("expected an error answer, got {other:?}"),
    }
}

#[tokio::test]
async fn text_only() {
    let (path, rec) = start("text", Recorder::default());
    deliver(&path, Deliver::new(vec![text("hello")]).unwrap())
        .await
        .unwrap();
    assert_eq!(
        *rec.got.lock().unwrap(),
        vec![vec![Got::Text("text/plain".into(), "hello".into())]]
    );
}

#[tokio::test]
async fn handles_in_order() {
    let (path, rec) = start("handles", Recorder::default());
    let file = {
        let p = path.with_file_name("f.txt");
        std::fs::write(&p, b"from a regular file").unwrap();
        std::os::fd::OwnedFd::from(std::fs::File::open(&p).unwrap())
    };
    let items = vec![
        Content::handle(mt("application/pdf"), pipe_with(b"%PDF-1.7 pipe")).unwrap(),
        text("between"),
        Content::handle(mt("text/plain"), file).unwrap(),
    ];
    deliver(&path, Deliver::new(items).unwrap()).await.unwrap();
    assert_eq!(
        *rec.got.lock().unwrap(),
        vec![vec![
            Got::Handle("application/pdf".into(), b"%PDF-1.7 pipe".to_vec()),
            Got::Text("text/plain".into(), "between".into()),
            Got::Handle("text/plain".into(), b"from a regular file".to_vec()),
        ]]
    );
}

/// Sends `request` with `fds` in one `SCM_RIGHTS` message on its first
/// bytes, and returns the whole response.
async fn raw_with_fds(path: &std::path::Path, request: &str, fds: &[OwnedFd]) -> String {
    use std::os::fd::AsFd;
    let mut s = UnixStream::connect(path).await.unwrap();
    let fds: Vec<_> = fds.iter().map(|f| f.as_fd()).collect();
    let mut space =
        vec![std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(fds.len()))];
    let mut control = rustix::net::SendAncillaryBuffer::new(&mut space);
    assert!(control.push(rustix::net::SendAncillaryMessage::ScmRights(&fds)));
    s.writable().await.unwrap();
    let n = rustix::net::sendmsg(
        &s,
        &[std::io::IoSlice::new(request.as_bytes())],
        &mut control,
        rustix::net::SendFlags::empty(),
    )
    .unwrap();
    s.write_all(&request.as_bytes()[n..]).await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    out
}

fn json_request(body: &str) -> String {
    format!(
        "POST / HTTP/1.1\r\nHost: localhost\r\nOPCP-Version: 0\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

#[tokio::test]
async fn same_handle_twice_is_invalid() {
    let (path, rec) = start("same-handle", Recorder::default());
    let args = r#"{"content":[{"media_type":"text/plain","handle":0},{"media_type":"text/plain","handle":0}]}"#;
    let body = format!(
        "{}{}--B--\r\n",
        part("arguments", args),
        part("content", r#"["/content/0","/content/1"]"#)
    );
    let out = raw_with_fds(&path, &multipart_request(&body), &[pipe_with(b"once")]).await;
    assert!(
        out.starts_with("HTTP/1.1 400") && out.contains(r#""code":"invalid""#),
        "{out}"
    );
    assert!(rec.got.lock().unwrap().is_empty());
}

/// Descriptors that no item names are closed, and the request is taken.
#[tokio::test]
async fn unnamed_descriptors_are_closed() {
    let (path, rec) = start("unnamed-fd", Recorder::default());
    // The receiver gets the read end of a pipe that no item names; once it
    // closes it, writing to the pipe fails with EPIPE.
    let (r, w) = rustix::pipe::pipe().unwrap();
    let fds = [pipe_with(b"a"), r];
    let one = r#"{"content":[{"media_type":"text/plain","handle":0}]}"#;
    let body = format!(
        "{}{}--B--\r\n",
        part("arguments", one),
        part("content", r#"["/content/0"]"#)
    );
    let out = raw_with_fds(&path, &multipart_request(&body), &fds).await;
    assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    drop(fds);
    assert_eq!(
        rustix::io::write(&w, b"x"),
        Err(rustix::io::Errno::PIPE),
        "the receiver kept an unnamed descriptor"
    );
    assert_eq!(
        *rec.got.lock().unwrap(),
        vec![vec![Got::Handle("text/plain".into(), b"a".to_vec())]]
    );
}

fn multipart_request(body: &str) -> String {
    format!(
        "POST / HTTP/1.1\r\nHost: localhost\r\nOPCP-Version: 0\r\nContent-Type: multipart/form-data; boundary=B\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

fn part(name: &str, body: &str) -> String {
    format!(
        "--B\r\nContent-Disposition: form-data; name=\"{name}\"\r\nContent-Type: {}\r\n\r\n{body}\r\n",
        if name == "arguments" || name == "content" {
            "application/json"
        } else {
            "application/octet-stream"
        }
    )
}

/// The media type of each part is compared like that of the body:
/// case-insensitively and without its parameters. A part without
/// `Content-Type` is `invalid`.
#[tokio::test]
async fn part_types_are_compared_like_the_body() {
    let (path, rec) = start("part-types", Recorder::default());
    let args = r#"{"content":[{"media_type":"text/plain","data":0}]}"#;
    let typed = |name: &str, ty: &str, body: &str| {
        format!("--B\r\nContent-Disposition: form-data; name=\"{name}\"\r\n{ty}\r\n{body}\r\n")
    };
    let body = format!(
        "{}{}{}--B--\r\n",
        typed(
            "arguments",
            "Content-Type: Application/JSON; charset=utf-8\r\n",
            args
        ),
        typed(
            "content",
            "content-type: application/json ; x=y\r\n",
            r#"["/content/0"]"#
        ),
        typed("0", "Content-Type: APPLICATION/Octet-Stream; a=b\r\n", "hi")
    );
    let out = raw_request(&path, multipart_request(&body).as_bytes()).await;
    assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    let untyped = format!(
        "{}{}{}--B--\r\n",
        part("arguments", args),
        part("content", r#"["/content/0"]"#),
        typed("0", "", "hi")
    );
    let out = raw_request(&path, multipart_request(&untyped).as_bytes()).await;
    assert!(out.starts_with("HTTP/1.1 400"), "{out}");
    assert_eq!(
        *rec.got.lock().unwrap(),
        vec![vec![Got::Data("text/plain".into(), b"hi".to_vec())]]
    );
}

/// Parts that no item names are discarded, and the request is taken.
#[tokio::test]
async fn unnamed_parts_are_discarded() {
    let (path, rec) = start("unnamed-part", Recorder::default());
    let args = r#"{"content":[{"media_type":"text/plain","data":3}]}"#;
    let body = format!(
        "{}{}{}{}{}--B--\r\n",
        part("arguments", args),
        part("content", r#"["/content/0"]"#),
        part("0", "zero"),
        part("3", "three"),
        part("7", "seven")
    );
    let out = raw_request(&path, multipart_request(&body).as_bytes()).await;
    assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    assert_eq!(
        *rec.got.lock().unwrap(),
        vec![vec![Got::Data("text/plain".into(), b"three".to_vec())]]
    );
}

/// Part names are integers in decimal without leading zeros, in increasing
/// order, each once; every `data` names a part, and no two marked items
/// the same. `arguments` and `content` come first, once each.
#[tokio::test]
async fn part_names_are_strict() {
    let (path, rec) = start("part-names", Recorder::default());
    let args = r#"{"content":[{"media_type":"text/plain","data":1}]}"#;
    let marks = r#"["/content/0"]"#;
    for (first, second) in [
        (("content", marks), ("arguments", args)),
        (("arguments", args), ("0", "x")),
        (("arguments", args), ("content", "[]")),
        (("arguments", args), ("content", r#"[0]"#)),
        (("arguments", args), ("content", r#"["/content"]"#)),
        (
            ("arguments", args),
            ("content", r#"["/content/0","/content/0"]"#),
        ),
    ] {
        let body = format!(
            "{}{}{}--B--\r\n",
            part(first.0, first.1),
            part(second.0, second.1),
            part("1", "x")
        );
        let out = raw_request(&path, multipart_request(&body).as_bytes()).await;
        assert!(
            out.starts_with("HTTP/1.1 400") && out.contains(r#""code":"invalid""#),
            "{first:?} {second:?}: {out}"
        );
    }
    for parts in [
        vec![("01", "x")],
        vec![("+1", "x")],
        vec![("1 ", "x")],
        vec![("one", "x")],
        vec![("1", "x"), ("1", "y")],
        vec![("2", "x"), ("1", "y")],
        vec![("0", "x")],
        vec![("arguments", "{}"), ("1", "x")],
        vec![("1", "x"), ("arguments", "{}")],
        vec![("1", "x"), ("data", "y")],
        vec![("1", "x"), ("content", marks)],
        vec![],
    ] {
        let mut body = part("arguments", args) + &part("content", marks);
        for (n, b) in &parts {
            body += &part(n, b);
        }
        body += "--B--\r\n";
        let out = raw_request(&path, multipart_request(&body).as_bytes()).await;
        assert!(
            out.starts_with("HTTP/1.1 400") && out.contains(r#""code":"invalid""#),
            "{parts:?}: {out}"
        );
    }
    let wrong_type = format!(
        "{}{}--B\r\nContent-Disposition: form-data; name=\"1\"\r\nContent-Type: text/plain\r\n\r\nx\r\n--B--\r\n",
        part("arguments", args),
        part("content", marks)
    );
    let out = raw_request(&path, multipart_request(&wrong_type).as_bytes()).await;
    assert!(out.starts_with("HTTP/1.1 400"), "{out}");
    // Two marked items with the same `data`.
    let shared = format!(
        "{}{}{}--B--\r\n",
        part(
            "arguments",
            r#"{"content":[{"media_type":"text/plain","data":1},{"media_type":"text/plain","data":1}]}"#
        ),
        part("content", r#"["/content/0","/content/1"]"#),
        part("1", "x")
    );
    let out = raw_request(&path, multipart_request(&shared).as_bytes()).await;
    assert!(
        out.starts_with("HTTP/1.1 400") && out.contains(r#""code":"invalid""#),
        "{out}"
    );
    assert!(rec.got.lock().unwrap().is_empty());
}

/// In a JSON body nothing is marked, and an item of `deliver` with `data`
/// or `handle` is `invalid`.
#[tokio::test]
async fn data_in_json_body_is_invalid() {
    let (path, rec) = start("data-json", Recorder::default());
    for body in [
        r#"{"content":[{"media_type":"text/plain","data":0}]}"#,
        r#"{"content":[{"media_type":"text/plain","handle":0}]}"#,
        r#"{"content":[{"media_type":"text/plain","location":"file:///a","data":null}]}"#,
    ] {
        let out = raw_with_fds(&path, &json_request(body), &[pipe_with(b"x")]).await;
        assert!(
            out.starts_with("HTTP/1.1 400") && out.contains(r#""code":"invalid""#),
            "{body}: {out}"
        );
    }
    assert!(rec.got.lock().unwrap().is_empty());
}

#[tokio::test]
async fn max_handles() {
    let (path, rec) = start("max-handles", Recorder::default());
    let items: Vec<_> = (0..253)
        .map(|i| Content::handle(mt("text/plain"), pipe_with(format!("{i}").as_bytes())).unwrap())
        .collect();
    deliver(&path, Deliver::new(items).unwrap()).await.unwrap();
    {
        let got = rec.got.lock().unwrap();
        assert_eq!(got[0].len(), 253);
        assert_eq!(
            got[0][252],
            Got::Handle("text/plain".into(), b"252".to_vec())
        );
    }

    let items: Vec<_> = (0..254)
        .map(|_| Content::handle(mt("text/plain"), pipe_with(b"")).unwrap())
        .collect();
    assert!(matches!(
        deliver(&path, Deliver::new(items).unwrap()).await,
        Err(SendError::Unsendable(_))
    ));
}

#[tokio::test]
async fn data_in_multipart() {
    let (path, rec) = start("data", Recorder::default());
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
    let items = vec![
        Content::data(mt("image/png"), Bytes::from(big.clone())).unwrap(),
        text("caption"),
        Content::data(mt("application/octet-stream"), Bytes::from_static(b"")).unwrap(),
    ];
    deliver(&path, Deliver::new(items).unwrap()).await.unwrap();
    assert_eq!(
        *rec.got.lock().unwrap(),
        vec![vec![
            Got::Data("image/png".into(), big),
            Got::Text("text/plain".into(), "caption".into()),
            Got::Data("application/octet-stream".into(), vec![]),
        ]]
    );
}

#[tokio::test]
async fn denied_before_reading() {
    let (path, rec) = start(
        "denied",
        Recorder {
            deny_uid: Some(uid()),
            ..Default::default()
        },
    );
    let items = vec![Content::data(mt("image/png"), Bytes::from(vec![0u8; 1 << 20])).unwrap()];
    assert_eq!(
        code(deliver(&path, Deliver::new(items).unwrap()).await),
        ErrorCode::Denied
    );
    assert!(rec.got.lock().unwrap().is_empty());
}

#[tokio::test]
async fn too_large_before_reading() {
    let (path, rec) = start(
        "too-large",
        Recorder {
            max_size: Some(1000),
            ..Default::default()
        },
    );
    let items = vec![Content::data(mt("image/png"), Bytes::from(vec![0u8; 5000])).unwrap()];
    assert_eq!(
        code(deliver(&path, Deliver::new(items).unwrap()).await),
        ErrorCode::TooLarge
    );
    assert!(rec.admitted.lock().unwrap()[0].unwrap() > 5000);
    assert!(rec.got.lock().unwrap().is_empty());
}

#[tokio::test]
async fn unreachable() {
    let path = temp_socket("unreachable");
    assert!(matches!(
        deliver(&path, Deliver::new(vec![text("x")]).unwrap()).await,
        Err(SendError::Unreachable)
    ));
    // A socket file nobody listens on.
    drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
    assert!(matches!(
        deliver(&path, Deliver::new(vec![text("x")]).unwrap()).await,
        Err(SendError::Unreachable)
    ));
}

/// Without the identity of the sender, the receiver answers `denied`, before
/// reading the body.
#[tokio::test]
async fn no_identity_is_denied() {
    struct Nobody;
    impl opcp_http_unix::PeerIdentity for Nobody {
        type Peer = u32;
        fn identify(&self, _: std::os::fd::BorrowedFd<'_>) -> std::io::Result<u32> {
            Err(std::io::Error::other("no identity"))
        }
    }
    let path = temp_socket("no-identity");
    let rec = std::sync::Arc::new(Recorder::default());
    let endpoint = opcp_http_unix::Endpoint::bind(&path).unwrap();
    let rec2 = rec.clone();
    tokio::spawn(async move {
        opcp_http_unix::serve(
            &endpoint,
            rec2,
            std::sync::Arc::new(Nobody),
            opcp_http_unix::Limits::default(),
        )
        .await
    });
    assert_eq!(
        code(deliver(&path, Deliver::new(vec![text("x")]).unwrap()).await),
        ErrorCode::Denied
    );
    let items = vec![Content::data(mt("image/png"), Bytes::from(vec![0u8; 5000])).unwrap()];
    assert_eq!(
        code(deliver(&path, Deliver::new(items).unwrap()).await),
        ErrorCode::Denied
    );
    assert!(rec.admitted.lock().unwrap().is_empty());
    assert!(rec.got.lock().unwrap().is_empty());
}

/// `connect()` fails with `EACCES` when the sender may not write to the socket.
#[tokio::test]
async fn not_permitted_is_unreachable() {
    use std::os::unix::fs::PermissionsExt;
    if uid() == 0 {
        eprintln!("skipped: root is permitted to connect to any socket");
        return;
    }
    let (path, rec) = start("not-permitted", Recorder::default());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert!(matches!(
        deliver(&path, Deliver::new(vec![text("x")]).unwrap()).await,
        Err(SendError::Unreachable)
    ));
    assert!(rec.got.lock().unwrap().is_empty());
}

// ---- Raw peers ----

async fn read_head(s: &mut UnixStream) -> String {
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        assert_eq!(s.read(&mut b).await.unwrap(), 1, "eof in head");
        head.push(b[0]);
    }
    String::from_utf8(head).unwrap()
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().find_map(|l| {
        l.split_once(':')
            .filter(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim())
    })
}

/// Nothing arrives on `s` within `wait`.
async fn silent(s: &mut UnixStream, wait: Duration) -> bool {
    let mut b = [0u8; 1];
    tokio::time::timeout(wait, s.read(&mut b)).await.is_err()
}

async fn raw_request(path: &std::path::Path, request: &[u8]) -> String {
    let mut s = UnixStream::connect(path).await.unwrap();
    s.write_all(request).await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    out
}

#[tokio::test]
async fn client_waits_for_100_continue() {
    let path = temp_socket("waits-100");
    let listener = UnixListener::bind(&path).unwrap();
    let server = tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        let head = read_head(&mut s).await;
        assert_eq!(header(&head, "expect"), Some("100-continue"));
        assert!(
            header(&head, "content-type")
                .unwrap()
                .starts_with("multipart/form-data; boundary=")
        );
        assert_eq!(header(&head, "host"), Some("localhost"));
        assert_eq!(header(&head, "opcp-version"), Some("0"));
        assert!(
            silent(&mut s, Duration::from_millis(300)).await,
            "body sent before 100 Continue"
        );
        s.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await.unwrap();
        let len: usize = header(&head, "content-length").unwrap().parse().unwrap();
        let mut body = vec![0u8; len];
        s.read_exact(&mut body).await.unwrap();
        s.write_all(
            b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\n\r\n{}",
        )
        .await
        .unwrap();
        String::from_utf8_lossy(&body).into_owned()
    });
    let items = vec![Content::data(mt("text/csv"), Bytes::from_static(b"a,b\n1,2\n")).unwrap()];
    deliver(&path, Deliver::new(items).unwrap()).await.unwrap();
    let body = server.await.unwrap();
    assert!(body.contains("name=\"arguments\""));
    assert!(body.contains("{\"content\":[{\"media_type\":\"text/csv\",\"data\":0}]}"));
    assert!(body.contains(
        "name=\"content\"\r\nContent-Type: application/json\r\n\r\n[\"/content/0\"]\r\n"
    ));
    assert!(
        body.contains("name=\"0\"\r\nContent-Type: application/octet-stream\r\n\r\na,b\n1,2\n\r\n")
    );
}

/// Without `100 Continue` nor a final response, the body goes after one second.
#[tokio::test]
async fn client_sends_body_after_one_second_without_100() {
    let path = temp_socket("no-100");
    let listener = UnixListener::bind(&path).unwrap();
    let server = tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        let head = read_head(&mut s).await;
        assert_eq!(header(&head, "expect"), Some("100-continue"));
        let start = tokio::time::Instant::now();
        let len: usize = header(&head, "content-length").unwrap().parse().unwrap();
        let mut body = vec![0u8; len];
        s.read_exact(&mut body).await.unwrap();
        let waited = start.elapsed();
        s.write_all(
            b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\n\r\n{}",
        )
        .await
        .unwrap();
        waited
    });
    let items = vec![Content::data(mt("text/csv"), Bytes::from_static(b"a,b\n")).unwrap()];
    tokio::time::timeout(
        Duration::from_secs(5),
        deliver(&path, Deliver::new(items).unwrap()),
    )
    .await
    .expect("body never sent without 100 Continue")
    .unwrap();
    let waited = server.await.unwrap();
    assert!(
        waited >= Duration::from_millis(900) && waited < Duration::from_secs(3),
        "{waited:?}"
    );
}

#[tokio::test]
async fn client_never_sends_body_after_final_response() {
    let path = temp_socket("final-first");
    let listener = UnixListener::bind(&path).unwrap();
    let server = tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        read_head(&mut s).await;
        let body = br#"{"code":"denied","message":"no"}"#;
        let resp = format!(
            "HTTP/1.1 403 Forbidden\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
            body.len()
        );
        s.write_all(resp.as_bytes()).await.unwrap();
        s.write_all(body).await.unwrap();
        // The client must not send the body; it closes the connection.
        let mut rest = Vec::new();
        s.read_to_end(&mut rest).await.unwrap();
        rest.len()
    });
    let items = vec![Content::data(mt("image/png"), Bytes::from(vec![7u8; 100_000])).unwrap()];
    assert_eq!(
        code(deliver(&path, Deliver::new(items).unwrap()).await),
        ErrorCode::Denied
    );
    assert_eq!(
        server.await.unwrap(),
        0,
        "body bytes were sent after a final response"
    );
}

#[tokio::test]
async fn server_sends_100_only_when_reading() {
    let (path, _rec) = start("server-100", Recorder::default());
    let mut s = UnixStream::connect(&path).await.unwrap();
    let args = br#"{"content":[{"media_type":"text/plain","data":0}]}"#;
    let body = format!(
        "--B\r\nContent-Disposition: form-data; name=\"arguments\"\r\nContent-Type: application/json\r\n\r\n{}\r\n--B\r\nContent-Disposition: form-data; name=\"content\"\r\nContent-Type: application/json\r\n\r\n[\"/content/0\"]\r\n--B\r\nContent-Disposition: form-data; name=\"0\"\r\nContent-Type: application/octet-stream\r\n\r\nhi\r\n--B--\r\n",
        std::str::from_utf8(args).unwrap()
    );
    let head = format!(
        "POST / HTTP/1.1\r\nHost: localhost\r\nOPCP-Version: 0\r\nContent-Type: multipart/form-data; boundary=B\r\nExpect: 100-continue\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    s.write_all(head.as_bytes()).await.unwrap();
    let mut buf = [0u8; 25];
    s.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"HTTP/1.1 100 Continue\r\n\r\n");
    s.write_all(body.as_bytes()).await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    assert!(out.starts_with("HTTP/1.1 200 OK"), "{out}");
}

#[tokio::test]
async fn server_rejects_without_100() {
    let (path, _rec) = start(
        "server-no-100",
        Recorder {
            deny_uid: Some(uid()),
            ..Default::default()
        },
    );
    let mut s = UnixStream::connect(&path).await.unwrap();
    s.write_all(b"POST / HTTP/1.1\r\nHost: localhost\r\nOPCP-Version: 0\r\nContent-Type: multipart/form-data; boundary=B\r\nExpect: 100-continue\r\nContent-Length: 1000\r\n\r\n").await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    assert!(out.starts_with("HTTP/1.1 403 Forbidden\r\n"), "{out}");
    assert!(!out.contains("100 Continue"));
    assert!(
        out.ends_with(r#"{"code":"denied","message":"uid not allowed"}"#),
        "{out}"
    );
}

#[tokio::test]
async fn methods_operations_and_bad_arguments() {
    let (path, _rec) = start("errors", Recorder::default());
    let req = |line: &str, body: &str| {
        format!(
            "{line} HTTP/1.1\r\nHost: localhost\r\nOPCP-Version: 0\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    };
    let ok = r#"{"content":[{"media_type":"text/plain","text":"x"}]}"#;
    let r = raw_request(&path, req("GET /deliver", "").as_bytes()).await;
    assert!(r.starts_with("HTTP/1.1 501"), "{r}");
    let r = raw_request(&path, req("POST /open", ok).as_bytes()).await;
    assert!(
        r.starts_with("HTTP/1.1 501") && r.contains(r#""code":"unsupported""#),
        "{r}"
    );
    let r = raw_request(
        &path,
        req(
            "POST /",
            r#"{"content":[{"media_type":"text/plain","handle":0}]}"#,
        )
        .as_bytes(),
    )
    .await;
    assert!(
        r.starts_with("HTTP/1.1 400") && r.contains("does not mark"),
        "{r}"
    );
    let r = raw_request(&path, req("POST /", "{").as_bytes()).await;
    assert!(r.starts_with("HTTP/1.1 400"), "{r}");
    let r = raw_request(&path, req("POST /", ok).as_bytes()).await;
    assert!(r.starts_with("HTTP/1.1 200") && r.ends_with("{}"), "{r}");
}

#[tokio::test]
async fn sender_takes_code_from_status_when_body_has_no_error() {
    let path = temp_socket("status-only");
    let listener = UnixListener::bind(&path).unwrap();
    tokio::spawn(async move {
        for status in [
            "415 Unsupported Media Type",
            "404 Not Found",
            "405 Method Not Allowed",
            "400 Bad Request",
            "502 Bad Gateway",
        ] {
            let (mut s, _) = listener.accept().await.unwrap();
            read_head(&mut s).await;
            s.write_all(format!("HTTP/1.1 {status}\r\ncontent-length: 4\r\n\r\noops").as_bytes())
                .await
                .unwrap();
        }
    });
    for expected in [
        ErrorCode::NotAccepted,
        ErrorCode::Unsupported,
        ErrorCode::Invalid,
        ErrorCode::Invalid,
        ErrorCode::Failed,
    ] {
        assert_eq!(
            code(deliver(&path, Deliver::new(vec![text("x")]).unwrap()).await),
            expected
        );
    }
}
