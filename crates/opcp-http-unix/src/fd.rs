//! A Unix stream that passes file descriptors with the first byte of the
//! request, and that the HTTP library reads and writes like any other stream.
//!
//! - Sender: the first write is a `sendmsg()` carrying every descriptor in one
//!   `SCM_RIGHTS` message; later writes are plain.
//! - Receiver: the first read is a `recvmsg()` with room for
//!   [`MAX_HANDLES`] descriptors; later reads are plain, so any descriptor sent
//!   later is closed by the kernel.
//! - Both: `ECONNRESET` on reading is the end of the stream (binding,
//!   "Transport requirements", 5).

use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};

use hyper::rt::{Read, ReadBufCursor, Write};
use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
};
use tokio::io::{AsyncRead, AsyncWrite, Interest, ReadBuf};
use tokio::net::UnixStream;

/// Most handles in one request (Linux `SCM_MAX_FD`).
pub const MAX_HANDLES: usize = 253;

/// Size of the first read. Any size works; the descriptors come with the
/// first byte whatever the size.
const FIRST_READ: usize = 8 * 1024;

/// What the first `recvmsg()` brought.
#[derive(Debug, Default)]
pub struct Received {
    pub fds: Vec<OwnedFd>,
    /// The system could not deliver every descriptor (`MSG_CTRUNC`).
    pub truncated: bool,
}

/// Where the receiving side leaves what it got, for the request handler.
pub type ReceivedSlot = Arc<Mutex<Option<Received>>>;

#[derive(Debug)]
enum Mode {
    /// Send these descriptors with the first write.
    Send(Vec<OwnedFd>),
    /// Receive descriptors on the first read and leave them here.
    Recv(ReceivedSlot),
    Plain,
}

#[derive(Debug)]
pub struct FdStream {
    inner: UnixStream,
    mode: Mode,
}

impl FdStream {
    /// A sending stream. With no descriptors it behaves as a plain stream.
    pub fn sender(inner: UnixStream, fds: Vec<OwnedFd>) -> Self {
        let mode = if fds.is_empty() {
            Mode::Plain
        } else {
            Mode::Send(fds)
        };
        Self { inner, mode }
    }

    /// A receiving stream, and the slot where the descriptors will be.
    pub fn receiver(inner: UnixStream) -> (Self, ReceivedSlot) {
        let slot = ReceivedSlot::default();
        (
            Self {
                inner,
                mode: Mode::Recv(slot.clone()),
            },
            slot,
        )
    }

    fn poll_first_recv(
        &mut self,
        cx: &mut Context<'_>,
        buf: &mut ReadBufCursor<'_>,
    ) -> Poll<io::Result<()>> {
        let mut data = [0u8; FIRST_READ];
        let mut space = [MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(MAX_HANDLES))];
        loop {
            ready!(self.inner.poll_read_ready(cx))?;
            let mut control = RecvAncillaryBuffer::new(&mut space);
            let res = self.inner.try_io(Interest::READABLE, || {
                let len = buf.remaining().min(FIRST_READ);
                let mut iov = [IoSliceMut::new(&mut data[..len])];
                recvmsg(&self.inner, &mut iov, &mut control, RecvFlags::CMSG_CLOEXEC)
                    .map_err(io::Error::from)
            });
            match res {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                // The end of the channel: nothing was received.
                Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {
                    self.mode = Mode::Plain;
                    return Poll::Ready(Ok(()));
                }
                Err(e) => return Poll::Ready(Err(e)),
                Ok(msg) => {
                    let mut received = Received {
                        truncated: msg.flags.contains(ReturnFlags::CTRUNC),
                        fds: Vec::new(),
                    };
                    for m in control.drain() {
                        if let RecvAncillaryMessage::ScmRights(fds) = m {
                            received.fds.extend(fds);
                        }
                    }
                    if let Mode::Recv(slot) = &self.mode {
                        *slot.lock().expect("slot poisoned") = Some(received);
                    }
                    self.mode = Mode::Plain;
                    buf.put_slice(&data[..msg.bytes]);
                    return Poll::Ready(Ok(()));
                }
            }
        }
    }

    fn poll_first_send(
        &mut self,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let Mode::Send(fds) = &self.mode else {
            unreachable!()
        };
        let borrowed: Vec<BorrowedFd<'_>> = fds.iter().map(|f| f.as_fd()).collect();
        let mut space =
            vec![MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(borrowed.len()))];
        loop {
            ready!(self.inner.poll_write_ready(cx))?;
            let mut control = SendAncillaryBuffer::new(&mut space);
            if !control.push(SendAncillaryMessage::ScmRights(&borrowed)) {
                return Poll::Ready(Err(io::Error::other("ancillary buffer too small")));
            }
            let res = self.inner.try_io(Interest::WRITABLE, || {
                sendmsg(&self.inner, bufs, &mut control, SendFlags::NOSIGNAL)
                    .map_err(io::Error::from)
            });
            match res {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) => return Poll::Ready(Err(e)),
                Ok(n) => {
                    // The kernel holds its own references now; ours can go.
                    self.mode = Mode::Plain;
                    return Poll::Ready(Ok(n));
                }
            }
        }
    }
}

impl Read for FdStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut buf: ReadBufCursor<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if matches!(this.mode, Mode::Recv(_)) {
            return this.poll_first_recv(cx, &mut buf);
        }
        // Same as hyper-util's TokioIo, with `ECONNRESET` as end of stream.
        let n = unsafe {
            let mut tbuf = ReadBuf::uninit(buf.as_mut());
            match ready!(Pin::new(&mut this.inner).poll_read(cx, &mut tbuf)) {
                Err(e) if e.kind() == io::ErrorKind::ConnectionReset => 0,
                r => {
                    r?;
                    tbuf.filled().len()
                }
            }
        };
        unsafe { buf.advance(n) };
        Poll::Ready(Ok(()))
    }
}

impl Write for FdStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.poll_write_vectored(cx, &[IoSlice::new(buf)])
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if matches!(this.mode, Mode::Send(_)) && bufs.iter().any(|b| !b.is_empty()) {
            return this.poll_first_send(cx, bufs);
        }
        Pin::new(&mut this.inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        true
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}
