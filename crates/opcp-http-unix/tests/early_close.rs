//! What the sender sees when the receiver answers early and closes while the
//! sender is still writing the body, on a Unix socket.
//!
//! On TCP, closing with unread data sends a RST and the peer may lose the
//! response already in its receive buffer. On a Unix socket the response is
//! queued directly on the sender's socket; these tests check that it is still
//! read, at the socket level and through the HTTP client.

mod common;

use std::io::{Read, Write};
use std::os::unix::net::UnixStream as StdStream;
use std::time::Duration;

use common::*;
use opcp_core::{Content, Deliver, ErrorCode, SendError};
use opcp_http_unix::deliver;

const BIG: usize = 16 * 1024 * 1024;

/// Socket level: the response written before `close()` survives the reset
/// that the writer gets.
#[test]
fn socket_keeps_response_after_peer_closes_with_unread_data() {
    let (mut client, mut server) = StdStream::pair().unwrap();
    let writer = std::thread::spawn(move || {
        let chunk = vec![b'x'; 64 * 1024];
        let mut sent = 0;
        let err = loop {
            match client.write(&chunk) {
                Ok(n) => sent += n,
                Err(e) => break e,
            }
            if sent > BIG {
                panic!("peer never closed");
            }
        };
        let mut resp = String::new();
        let read = client.read_to_string(&mut resp);
        (err.kind(), read.map_err(|e| e.kind()), resp)
    });
    let mut head = [0u8; 100];
    server.read_exact(&mut head).unwrap();
    server
        .write_all(b"HTTP/1.1 413 Payload Too Large\r\ncontent-length: 0\r\n\r\n")
        .unwrap();
    std::thread::sleep(Duration::from_millis(50));
    drop(server);
    let (write_err, read, resp) = writer.join().unwrap();
    eprintln!("write error: {write_err:?}; read: {read:?}; response: {resp:?}");
    assert!(
        resp.starts_with("HTTP/1.1 413"),
        "response lost: {read:?} {resp:?}"
    );
}

/// HTTP client against the real server: a JSON body (no `Expect`) larger
/// than the socket buffers, answered `too_large` from `Content-Length`.
#[tokio::test]
async fn client_reads_early_answer_while_writing_json() {
    let (path, rec) = start(
        "early-json",
        Recorder {
            max_size: Some(1024),
            ..Default::default()
        },
    );
    let big = "y".repeat(BIG);
    let r = deliver(
        &path,
        Deliver::new(vec![Content::text(mt("text/plain"), big).unwrap()]).unwrap(),
    )
    .await;
    eprintln!("outcome: {r:?}");
    match r {
        Err(SendError::Rejected(e)) => assert_eq!(e.code, ErrorCode::TooLarge),
        other => panic!("response lost: {other:?}"),
    }
    assert!(rec.got.lock().unwrap().is_empty());
}

/// A receiver that answers with a body delimited by the close, and closes
/// with unread request bytes: the sender gets `EPIPE` or `ECONNRESET` while
/// writing and `ECONNRESET` on reading after the response, which is the end
/// of the channel, so the result is read.
#[tokio::test]
async fn reset_after_response_is_end() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let path = temp_socket("reset-after-response");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        let mut head = [0u8; 100];
        s.read_exact(&mut head).await.unwrap();
        s.write_all(
            b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n{}",
        )
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
    });
    let big = "y".repeat(BIG);
    let r = deliver(
        &path,
        Deliver::new(vec![Content::text(mt("text/plain"), big).unwrap()]).unwrap(),
    )
    .await;
    assert!(r.is_ok(), "{r:?}");
}
