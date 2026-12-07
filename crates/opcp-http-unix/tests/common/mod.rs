#![allow(dead_code)]

use std::io;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use opcp_core::{Admission, Bytes as B, Content, Deliver, Error, MediaType, Receiver};
use opcp_http_unix::{Endpoint, Limits, PeerIdentity, serve};

/// Peer identity from `SO_PEERCRED`, enough for tests.
pub struct Cred;
impl PeerIdentity for Cred {
    type Peer = u32;
    fn identify(&self, socket: BorrowedFd<'_>) -> io::Result<u32> {
        Ok(rustix::net::sockopt::socket_peercred(socket)?.uid.as_raw())
    }
}

/// What a receiver got, with handles already read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Got {
    Text(String, String),
    Data(String, Vec<u8>),
    Handle(String, Vec<u8>),
}

#[derive(Default)]
pub struct Recorder {
    pub got: Mutex<Vec<Vec<Got>>>,
    pub admitted: Mutex<Vec<Option<u64>>>,
    pub deny_uid: Option<u32>,
    pub max_size: Option<u64>,
}

impl Receiver<u32, Bytes, OwnedFd> for Recorder {
    fn admit(&self, peer: &u32, req: &Admission<'_>) -> Result<(), Error> {
        self.admitted.lock().unwrap().push(req.declared_size);
        if self.deny_uid == Some(*peer) {
            return Err(Error::denied("uid not allowed"));
        }
        if let (Some(max), Some(n)) = (self.max_size, req.declared_size) {
            if n > max {
                return Err(Error::too_large(format!("{n} > {max}")));
            }
        }
        Ok(())
    }

    async fn deliver(&self, _peer: &u32, request: Deliver<Bytes, OwnedFd>) -> Result<(), Error> {
        let mut items = Vec::new();
        for c in request.into_content() {
            let mt = c.media_type().as_str().to_owned();
            items.push(match c.into_bytes() {
                Some(B::Text(t)) => Got::Text(mt, t),
                Some(B::Data(d)) => Got::Data(mt, d.to_vec()),
                Some(B::Handle(fd)) => Got::Handle(mt, read_fd(fd)),
                None => Got::Text(mt, String::new()),
            });
        }
        self.got.lock().unwrap().push(items);
        Ok(())
    }
}

pub fn read_fd(fd: OwnedFd) -> Vec<u8> {
    use std::io::Read;
    let mut v = Vec::new();
    std::fs::File::from(fd).read_to_end(&mut v).unwrap();
    v
}

pub fn temp_socket(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("opcp-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("s")
}

pub fn start(name: &str, recorder: Recorder) -> (PathBuf, Arc<Recorder>) {
    start_with(name, recorder, Limits::default())
}

pub fn start_with(name: &str, recorder: Recorder, limits: Limits) -> (PathBuf, Arc<Recorder>) {
    let path = temp_socket(name);
    let endpoint = Endpoint::bind(&path).unwrap();
    let rec = Arc::new(recorder);
    let rec2 = rec.clone();
    tokio::spawn(async move { serve(&endpoint, rec2, Arc::new(Cred), limits).await });
    (path, rec)
}

pub fn mt(s: &str) -> MediaType {
    MediaType::parse(s).unwrap()
}

pub fn text(s: &str) -> Content<Bytes, OwnedFd> {
    Content::text(mt("text/plain"), s).unwrap()
}

/// A pipe already holding `bytes`, its write end closed.
pub fn pipe_with(bytes: &[u8]) -> OwnedFd {
    let (r, w) = rustix::pipe::pipe().unwrap();
    rustix::io::write(&w, bytes).unwrap();
    r
}

pub fn uid() -> u32 {
    rustix::process::getuid().as_raw()
}
