//! Peer identity on Linux: `SO_PEERCRED`, `SO_PEERPIDFD` and Flatpak.
//!
//! The user and the process come from `SO_PEERCRED`, taken by the kernel at
//! `connect()` (for the receiver) and at `listen()` (for the sender). The
//! process is read through `/proc/<pid>` only where the kernel provides
//! `SO_PEERPIDFD`: what was read is kept only if the pidfd shows that the
//! process has not exited since, so that its PID was not reused.

use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};

use opcp_core::{Program, ProgramId};
use opcp_http_unix::PeerIdentity;

use super::keyfile::KeyFile;
use super::program;

/// `SO_PEERPIDFD` from `asm-generic/socket.h`; not in the `libc` crate yet.
#[cfg(any(
    target_arch = "x86_64",
    target_arch = "x86",
    target_arch = "aarch64",
    target_arch = "arm",
    target_arch = "riscv64"
))]
const SO_PEERPIDFD: libc::c_int = 77;

/// Whether, and how, the platform confines a process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Confinement {
    /// Not confined.
    None,
    /// In Flatpak. The application ID is its verified identity, when the
    /// process has one.
    Flatpak(Option<ProgramId>),
    /// The process could not be read: in another PID namespace, without
    /// `SO_PEERPIDFD`, exited, or not readable.
    Unknown,
}

/// The process at the other end of a connection.
#[derive(Debug)]
pub struct Peer {
    pub uid: u32,
    /// Whether `uid` is the effective user of this process.
    pub same_user: bool,
    pub gid: u32,
    /// `None` when the process is in another PID namespace.
    pub pid: Option<i32>,
    /// The program of the peer as a receiver sees a sender: its verified
    /// identity, and otherwise unknown.
    pub program: Program,
    pub confinement: Confinement,
    /// Path of the executable, when the process could be read. A receiver
    /// may identify an unknown program by it.
    pub exe: Option<PathBuf>,
    /// A pidfd for the process, when the kernel provides `SO_PEERPIDFD`.
    pub pidfd: Option<OwnedFd>,
}

impl Peer {
    /// Whether the peer is of the same user and the profile determines that
    /// it is not confined: its process could be read and it is not in
    /// Flatpak.
    pub fn same_user_unconfined(&self) -> bool {
        self.same_user && self.confinement == Confinement::None
    }

    /// The key under which the answers of the user about this sender are
    /// kept: its program when it is known, and otherwise the path of its
    /// executable. `None` when neither is known: such a sender is asked
    /// every time.
    pub fn answer_key(&self) -> Option<String> {
        match (&self.program, &self.exe) {
            (Program::Known(id), _) => Some(format!("program {}", id.as_str())),
            (Program::Unknown, Some(exe)) => Some(format!("exe {}", exe.display())),
            (Program::Unknown, None) => None,
        }
    }
}

/// The endpoint of an instance through which a channel arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Via {
    /// The endpoint at which the instance publishes.
    Published,
    /// An unlisted endpoint, by its key.
    Unlisted(String),
}

/// A sender as a receiver sees it: its identity and the endpoint through
/// which its channel arrived, so that the receiver can answer differently.
#[derive(Debug)]
pub struct Caller {
    pub peer: Peer,
    pub via: Via,
}

/// Reads the identity of the peer of `socket`. Fails only when the user
/// cannot be obtained.
pub fn identify(proc: &Path, socket: BorrowedFd<'_>) -> io::Result<Peer> {
    let cred = peer_cred(socket)?;
    let pidfd = peer_pidfd(socket).unwrap_or(None);
    let pid = (cred.pid != 0).then_some(cred.pid);
    let (confinement, exe) = match (pid, &pidfd) {
        (Some(pid), Some(fd)) => read_process(proc, pid, fd),
        _ => (Confinement::Unknown, None),
    };
    let program = match &confinement {
        Confinement::Flatpak(Some(id)) => Program::Known(id.clone()),
        _ => Program::Unknown,
    };
    Ok(Peer {
        uid: cred.uid,
        same_user: cred.uid == rustix::process::geteuid().as_raw(),
        gid: cred.gid,
        pid,
        program,
        confinement,
        exe,
        pidfd,
    })
}

/// The program of a receiver: its verified identity when it has one, and
/// otherwise the program whose directory holds its socket. A process in
/// Flatpak without an application ID has no program.
pub fn receiver_program(peer: &Peer, directory_of: &ProgramId) -> Program {
    match &peer.confinement {
        Confinement::Flatpak(Some(id)) => Program::Known(id.clone()),
        Confinement::Flatpak(None) => Program::Unknown,
        Confinement::None | Confinement::Unknown => Program::Known(directory_of.clone()),
    }
}

/// Reads the confinement and the executable of a live process.
fn read_process(proc: &Path, pid: i32, pidfd: &OwnedFd) -> (Confinement, Option<PathBuf>) {
    let dir = proc.join(pid.to_string());
    let confinement = match flatpak_info(&dir.join("root/.flatpak-info")) {
        Ok(c) => c,
        Err(_) => Confinement::Unknown,
    };
    let exe = std::fs::read_link(dir.join("exe")).ok();
    if alive(pidfd) {
        (confinement, exe)
    } else {
        (Confinement::Unknown, None)
    }
}

/// The confinement that a `.flatpak-info` file states: in Flatpak when it
/// exists, with the `name` key of `[Application]` as verified identity.
pub fn flatpak_info(path: &Path) -> io::Result<Confinement> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Confinement::None),
        Err(e) => return Err(e),
    };
    let id =
        KeyFile::parse(&text).and_then(|kf| kf.get("Application", "name").and_then(program::parse));
    Ok(Confinement::Flatpak(id))
}

/// Identity from the socket, as a receiver obtains it on one endpoint.
#[derive(Debug, Clone)]
pub struct LinuxIdentity {
    pub proc: PathBuf,
    pub via: Via,
}

impl PeerIdentity for LinuxIdentity {
    type Peer = Caller;
    fn identify(&self, socket: BorrowedFd<'_>) -> io::Result<Caller> {
        Ok(Caller {
            peer: identify(&self.proc, socket)?,
            via: self.via.clone(),
        })
    }
}

/// `SO_PEERPIDFD`, or `None` when the kernel does not have it.
/// `SO_PEERCRED`, read as `struct ucred` so that a process ID of 0 (a peer
/// in another PID namespace) is a value and not an error.
fn peer_cred(socket: BorrowedFd<'_>) -> io::Result<libc::ucred> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` and `len` are valid for writes of the sizes given.
    let r = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast(),
            &mut len,
        )
    };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    if len as usize != std::mem::size_of::<libc::ucred>() {
        return Err(io::Error::other("SO_PEERCRED: unexpected size"));
    }
    Ok(cred)
}

fn peer_pidfd(socket: BorrowedFd<'_>) -> io::Result<Option<OwnedFd>> {
    let mut fd: libc::c_int = -1;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `fd` and `len` are valid for writes of the sizes given.
    let r = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            SO_PEERPIDFD,
            (&raw mut fd).cast(),
            &mut len,
        )
    };
    if r == 0 {
        // SAFETY: on success the kernel returns a new descriptor that we own.
        return Ok(Some(unsafe { OwnedFd::from_raw_fd(fd) }));
    }
    match io::Error::last_os_error() {
        e if e.raw_os_error() == Some(libc::ENOPROTOOPT) => Ok(None),
        e => Err(e),
    }
}

/// Whether the process of the pidfd has not exited.
fn alive(pidfd: &OwnedFd) -> bool {
    // SAFETY: pidfd_send_signal with signal 0 only checks; no pointer is read.
    let r = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd.as_raw_fd(),
            0,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    // EPERM still means that the process exists.
    r == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;

    /// A fake `/proc` where this process is in Flatpak with `info`.
    pub fn fake_proc(name: &str, info: Option<&str>) -> PathBuf {
        let proc = std::env::temp_dir().join(format!("opcp-proc-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&proc);
        let root = proc.join(std::process::id().to_string()).join("root");
        std::fs::create_dir_all(&root).unwrap();
        if let Some(info) = info {
            std::fs::write(root.join(".flatpak-info"), info).unwrap();
        }
        proc
    }

    fn has_pidfd() -> bool {
        let (a, _b) = UnixStream::pair().unwrap();
        peer_pidfd(a.as_fd()).unwrap().is_some()
    }

    #[test]
    fn identifies_this_process() {
        let (a, _b) = UnixStream::pair().unwrap();
        let peer = identify(Path::new("/proc"), a.as_fd()).unwrap();
        assert_eq!(peer.pid, Some(std::process::id() as i32));
        assert_eq!(peer.uid, rustix::process::getuid().as_raw());
        assert!(peer.same_user);
        assert_eq!(peer.program, Program::Unknown);
        if peer.pidfd.is_some() {
            assert_eq!(peer.confinement, Confinement::None);
            assert!(peer.same_user_unconfined());
            assert!(peer.answer_key().unwrap().starts_with("exe /"));
            assert_eq!(
                peer.exe.as_deref(),
                Some(std::env::current_exe().unwrap().as_path())
            );
        } else {
            assert_eq!(peer.confinement, Confinement::Unknown);
            assert_eq!(peer.exe, None);
            assert!(!peer.same_user_unconfined());
            assert_eq!(peer.answer_key(), None);
        }
    }

    #[test]
    fn flatpak_application_is_verified() {
        if !has_pidfd() {
            eprintln!("skipped: no SO_PEERPIDFD");
            return;
        }
        let (a, _b) = UnixStream::pair().unwrap();
        let proc = fake_proc("app", Some("[Application]\nname=org.example.Sandboxed\n"));
        let peer = identify(&proc, a.as_fd()).unwrap();
        let id = ProgramId::new("org.example.Sandboxed").unwrap();
        assert_eq!(peer.program, Program::Known(id.clone()));
        assert!(!peer.same_user_unconfined());
        assert_eq!(
            peer.answer_key().as_deref(),
            Some("program org.example.Sandboxed")
        );
        let other = ProgramId::new("org.example.Other").unwrap();
        assert_eq!(receiver_program(&peer, &other), Program::Known(id));

        let proc = fake_proc("runtime", Some("[Runtime]\nruntime=x\n"));
        let peer = identify(&proc, a.as_fd()).unwrap();
        assert_eq!(peer.confinement, Confinement::Flatpak(None));
        assert_eq!(peer.program, Program::Unknown);
        assert_eq!(receiver_program(&peer, &other), Program::Unknown);

        let proc = fake_proc("host", None);
        let peer = identify(&proc, a.as_fd()).unwrap();
        assert_eq!(peer.confinement, Confinement::None);
        assert_eq!(receiver_program(&peer, &other), Program::Known(other));
    }

    /// A receiver whose process cannot be read is the program of the
    /// directory that holds its socket.
    #[test]
    fn unreadable_receiver_is_the_program_of_its_directory() {
        if !has_pidfd() {
            eprintln!("skipped: no SO_PEERPIDFD");
            return;
        }
        let (a, _b) = UnixStream::pair().unwrap();
        // `.flatpak-info` that cannot be read (here, a directory).
        let proc = fake_proc("unreadable", None);
        let root = proc.join(std::process::id().to_string()).join("root");
        std::fs::create_dir(root.join(".flatpak-info")).unwrap();
        let peer = identify(&proc, a.as_fd()).unwrap();
        assert_eq!(peer.confinement, Confinement::Unknown);
        assert_eq!(peer.program, Program::Unknown);
        let dir = ProgramId::new("org.example.Dir").unwrap();
        assert_eq!(receiver_program(&peer, &dir), Program::Known(dir.clone()));
        // No `/proc/<pid>` at all.
        let empty = fake_proc("empty", None);
        std::fs::remove_dir_all(empty.join(std::process::id().to_string())).unwrap();
        let peer = identify(&empty, a.as_fd()).unwrap();
        assert_eq!(receiver_program(&peer, &dir), Program::Known(dir));
    }

    #[test]
    fn exited_process_is_not_alive() {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id() as i32;
        // SAFETY: plain syscall with an integer and flags 0.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        child.wait().unwrap();
        if fd < 0 {
            return; // no pidfd on this kernel
        }
        // SAFETY: pidfd_open returned a new descriptor.
        let fd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
        assert!(!alive(&fd));
        let proc = fake_proc("exited", Some("[Application]\nname=org.example.X\n"));
        assert_eq!(read_process(&proc, pid, &fd), (Confinement::Unknown, None));
    }
}
