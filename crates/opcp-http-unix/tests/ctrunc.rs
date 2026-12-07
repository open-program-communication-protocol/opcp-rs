//! A receiver that cannot take every descriptor (`RLIMIT_NOFILE`) answers
//! `failed`. Own test binary: it lowers the limit of the whole process.

mod common;

use std::io::IoSlice;
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd};
use std::time::Duration;

use common::*;
use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

fn open_fds() -> u64 {
    std::fs::read_dir("/proc/self/fd").unwrap().count() as u64
}

#[tokio::test(flavor = "current_thread")]
async fn truncated_descriptors_are_failed() {
    const N: usize = 20;
    let (path, rec) = start("ctrunc", Recorder::default());
    let mut s = UnixStream::connect(&path).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await; // let the server accept
    let pipes: Vec<_> = (0..N).map(|_| pipe_with(b"x")).collect();
    let body = format!(
        "{{\"content\":[{}]}}",
        (0..N)
            .map(|i| format!("{{\"media_type\":\"text/plain\",\"handle\":{i}}}"))
            .collect::<Vec<_>>()
            .join(",")
    );
    let req = format!(
        "POST /deliver HTTP/1.1\r\nHost: localhost\r\nOPCP-Version: 0\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );

    // Once the pipes are closed here, the receiver has about ten free slots.
    let old = getrlimit(Resource::Nofile);
    setrlimit(
        Resource::Nofile,
        Rlimit {
            current: Some(open_fds() - 10),
            maximum: old.maximum,
        },
    )
    .unwrap();
    {
        let fds: Vec<BorrowedFd<'_>> = pipes.iter().map(|p| p.as_fd()).collect();
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(N))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        assert!(control.push(SendAncillaryMessage::ScmRights(&fds)));
        s.writable().await.unwrap();
        let n = sendmsg(
            &s,
            &[IoSlice::new(req.as_bytes())],
            &mut control,
            SendFlags::empty(),
        )
        .unwrap();
        drop(pipes);
        s.write_all(&req.as_bytes()[n..]).await.unwrap();
    }
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    setrlimit(Resource::Nofile, old).unwrap();

    assert!(out.starts_with("HTTP/1.1 500"), "{out}");
    assert!(
        out.contains(r#""code":"failed""#) && out.contains("not every file descriptor"),
        "{out}"
    );
    assert!(rec.got.lock().unwrap().is_empty());
}
