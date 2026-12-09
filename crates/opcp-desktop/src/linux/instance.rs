//! Instances: publishing, unlisted endpoints, listing and order.

use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use opcp_core::{Answers, ProgramId, Receiver};
use opcp_http_unix::{Endpoint, Limits};
use rustix::fs::{CWD, RenameFlags};
use rustix::io::Errno;

use super::dirs::MAX_PATH;
use super::guard::Guarded;
use super::identity::{Caller, LinuxIdentity, Via};

/// The environment variable that carries the transport address of an
/// unlisted endpoint of the instance that launched a process as a part of
/// itself.
pub const PARENT_VAR: &str = "OPCP_PARENT";

/// Characters of an instance identifier: lowercase base32.
const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
pub const ID_LEN: usize = 8;

/// 8 characters from `a` to `z` and `2` to `7`. Keys of unlisted endpoints
/// have the same syntax.
pub fn is_instance_id(s: &str) -> bool {
    s.len() == ID_LEN && s.bytes().all(|b| ALPHABET.contains(&b))
}

/// The instance and key of the name of an unlisted endpoint,
/// `<instance>.<key>`.
pub fn unlisted_name(name: &str) -> Option<(&str, &str)> {
    let (instance, key) = name.split_once('.')?;
    (is_instance_id(instance) && is_instance_id(key)).then_some((instance, key))
}

/// A random identifier: 40 random bits.
pub fn random_id() -> String {
    let mut b = [0u8; 5];
    let mut filled = 0;
    while filled < b.len() {
        filled += rustix::rand::getrandom(&mut b[filled..], rustix::rand::GetRandomFlags::empty())
            .expect("getrandom");
    }
    let bits = b.iter().fold(0u64, |acc, &x| (acc << 8) | u64::from(x));
    (0..ID_LEN)
        .rev()
        .map(|i| ALPHABET[((bits >> (5 * i)) & 31) as usize] as char)
        .collect()
}

/// An endpoint of an instance in a program directory: its listed entry, or
/// one of its unlisted endpoints when `endpoint` has the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceEntry {
    pub id: String,
    /// The key of the unlisted endpoint, when it is one.
    pub endpoint: Option<String>,
    pub path: PathBuf,
}

/// The entries of `dir` whose names are instance identifiers, in the order
/// in which their instances started: by modification time with the full
/// resolution of the file system, then by identifier. Other entries,
/// unlisted endpoints among them, are ignored.
pub fn list(dir: &Path) -> Vec<InstanceEntry> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<((i64, i64), InstanceEntry)> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let id = e.file_name().into_string().ok()?;
            if !is_instance_id(&id) {
                return None;
            }
            let m = std::fs::symlink_metadata(e.path()).ok()?;
            Some((
                (m.mtime(), m.mtime_nsec()),
                InstanceEntry {
                    id,
                    endpoint: None,
                    path: e.path(),
                },
            ))
        })
        .collect();
    found.sort_by(|(ta, a), (tb, b)| ta.cmp(tb).then_with(|| a.id.cmp(&b.id)));
    found.into_iter().map(|(_, e)| e).collect()
}

/// Removes the entries `<instance>.<key>` of `dir` for which no entry
/// `<instance>` exists. Failures are ignored: a party that cannot write in
/// the directory leaves them.
pub fn clean_unlisted(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    for name in &names {
        if let Some((instance, _)) = unlisted_name(name) {
            if !names.iter().any(|n| n == instance) && !dir.join(instance).exists() {
                let _ = std::fs::remove_file(dir.join(name));
            }
        }
    }
}

/// How the socket is moved to its transport address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rename {
    /// `renameat2()` with `RENAME_NOREPLACE`, and `link()` + `unlink()` where
    /// the file system does not support it.
    NoReplace,
    /// Only `link()` + `unlink()`.
    #[cfg(test)]
    LinkOnly,
}

/// A socket placed at its transport address.
struct Placed {
    name: String,
    path: PathBuf,
    /// Device and inode of the entry at `path`, to remove only our own.
    entry: (u64, u64),
    endpoint: Endpoint,
}

/// Binds a socket to `.<name>` in `dir`, listens on it and renames it to
/// `<name>` without replacing an existing entry, trying the names from
/// `names`. When `.<name>` or `<name>` exists, it tries the next one.
fn place_socket(
    dir: &Path,
    names: &mut dyn Iterator<Item = String>,
    rename: Rename,
) -> io::Result<Placed> {
    for name in names.take(32) {
        let tmp = dir.join(format!(".{name}"));
        if tmp.as_os_str().as_bytes().len() > MAX_PATH {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{}: longer than {MAX_PATH} bytes", tmp.display()),
            ));
        }
        let path = dir.join(&name);
        let endpoint = match Endpoint::bind(&tmp) {
            Ok(e) => e,
            // A stale temporary entry with this name: try another one.
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => continue,
            Err(e) => return Err(e),
        };
        match place(&tmp, &path, rename) {
            Ok(true) => {
                let m = std::fs::symlink_metadata(&path)?;
                return Ok(Placed {
                    name,
                    path,
                    entry: (m.dev(), m.ino()),
                    endpoint,
                });
            }
            Ok(false) => {
                let _ = std::fs::remove_file(&tmp);
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        }
    }
    Err(io::Error::other("no free identifier"))
}

/// Removes the entry at `path` if it is still the one at `entry`.
fn remove_own(path: &Path, entry: (u64, u64)) {
    if let Ok(m) = std::fs::symlink_metadata(path) {
        if (m.dev(), m.ino()) == entry {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// The unlisted endpoints of an instance that still exist: path and entry.
type Registry = Arc<Mutex<Vec<(PathBuf, (u64, u64))>>>;

/// A published instance. Dropping it removes its unlisted endpoints, then
/// its socket, and then closes it.
#[derive(Debug)]
pub struct Instance {
    program: ProgramId,
    id: String,
    dir: PathBuf,
    path: PathBuf,
    entry: (u64, u64),
    proc: PathBuf,
    unlisted: Registry,
    answers: Arc<Answers>,
    endpoint: Endpoint,
}

impl Instance {
    /// Publishes in `dir`, the directory of `program`, trying identifiers
    /// from `ids`.
    pub(crate) fn publish_in(
        dir: &Path,
        program: ProgramId,
        ids: &mut dyn Iterator<Item = String>,
        rename: Rename,
        proc: PathBuf,
    ) -> io::Result<Self> {
        let placed = place_socket(dir, ids, rename)?;
        Ok(Self {
            program,
            id: placed.name,
            dir: dir.to_owned(),
            path: placed.path,
            entry: placed.entry,
            proc,
            unlisted: Registry::default(),
            answers: Arc::default(),
            endpoint: placed.endpoint,
        })
    }

    pub fn program(&self) -> &ProgramId {
        &self.program
    }
    pub fn id(&self) -> &str {
        &self.id
    }
    /// The transport address of the instance.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Serves `receiver` on the published endpoint until accepting fails.
    /// The receiver sees [`Via::Published`].
    ///
    /// The defaults of the core apply: to a sender of the same user that
    /// is not confined, every operation is allowed; to any other,
    /// `describe`, `targets` and `deliver` are allowed and each program
    /// operation asks the user through [`Receiver::ask`], which denies
    /// when the receiver cannot ask. [`Receiver::permission`] can only make
    /// them stricter. Answers are kept for each sender and operation while
    /// the instance runs, across its endpoints. The manifest that
    /// `describe` gives must have the program of the instance as `id`.
    pub async fn serve<R>(&self, receiver: Arc<R>, limits: Limits) -> io::Result<()>
    where
        R: Receiver<Caller, Bytes, OwnedFd> + 'static,
    {
        let identity = Arc::new(LinuxIdentity {
            proc: self.proc.clone(),
            via: Via::Published,
        });
        let guarded = Arc::new(Guarded {
            inner: receiver,
            program: self.program.clone(),
            answers: self.answers.clone(),
        });
        opcp_http_unix::serve(&self.endpoint, guarded, identity, limits).await
    }

    /// Creates an unlisted endpoint, `<instance>.<key>` in the directory of
    /// the program, in the same way as the instance published, with a random
    /// key. Must be called within a Tokio runtime.
    pub fn unlisted(&self) -> io::Result<UnlistedEndpoint> {
        self.unlisted_with(&mut std::iter::repeat_with(random_id), Rename::NoReplace)
    }

    pub(crate) fn unlisted_with(
        &self,
        keys: &mut dyn Iterator<Item = String>,
        rename: Rename,
    ) -> io::Result<UnlistedEndpoint> {
        let id = self.id.clone();
        let mut names = keys.map(|k| format!("{id}.{k}"));
        let placed = place_socket(&self.dir, &mut names, rename)?;
        let key = placed.name[id.len() + 1..].to_owned();
        self.unlisted
            .lock()
            .expect("registry poisoned")
            .push((placed.path.clone(), placed.entry));
        Ok(UnlistedEndpoint {
            program: self.program.clone(),
            instance: id,
            key,
            path: placed.path,
            entry: placed.entry,
            proc: self.proc.clone(),
            registry: self.unlisted.clone(),
            answers: self.answers.clone(),
            endpoint: placed.endpoint,
        })
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        // Unlisted endpoints first, then the own entry, while the socket is
        // still open (the endpoint is dropped after this); each only if it
        // is still ours.
        for (path, entry) in self.unlisted.lock().expect("registry poisoned").drain(..) {
            remove_own(&path, entry);
        }
        remove_own(&self.path, self.entry);
    }
}

/// An unlisted endpoint of an instance: it is not among the live instances
/// that discovery finds, and its address reaches a sender by other means,
/// such as `OPCP_PARENT`. Dropping it removes its entry, then closes it.
#[derive(Debug)]
pub struct UnlistedEndpoint {
    program: ProgramId,
    instance: String,
    key: String,
    path: PathBuf,
    entry: (u64, u64),
    proc: PathBuf,
    registry: Registry,
    answers: Arc<Answers>,
    endpoint: Endpoint,
}

impl UnlistedEndpoint {
    pub fn program(&self) -> &ProgramId {
        &self.program
    }
    /// The identifier of its instance.
    pub fn instance(&self) -> &str {
        &self.instance
    }
    pub fn key(&self) -> &str {
        &self.key
    }
    /// The transport address: `<opcp>/<id>/<instance>.<key>`.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Serves `receiver` on this endpoint until accepting fails. The
    /// receiver sees [`Via::Unlisted`] with the key. Permissions are as in
    /// [`Instance::serve`].
    pub async fn serve<R>(&self, receiver: Arc<R>, limits: Limits) -> io::Result<()>
    where
        R: Receiver<Caller, Bytes, OwnedFd> + 'static,
    {
        let identity = Arc::new(LinuxIdentity {
            proc: self.proc.clone(),
            via: Via::Unlisted(self.key.clone()),
        });
        let guarded = Arc::new(Guarded {
            inner: receiver,
            program: self.program.clone(),
            answers: self.answers.clone(),
        });
        opcp_http_unix::serve(&self.endpoint, guarded, identity, limits).await
    }

    /// Sets `OPCP_PARENT` to this endpoint in a process that the instance
    /// launches as a part of itself.
    pub fn set_parent(&self, command: &mut std::process::Command) {
        command.env(PARENT_VAR, &self.path);
    }
}

/// Removes `OPCP_PARENT` from a process that an instance launches and that
/// is not a part of it.
pub fn clear_parent(command: &mut std::process::Command) {
    command.env_remove(PARENT_VAR);
}

impl Drop for UnlistedEndpoint {
    fn drop(&mut self) {
        let mut registry = self.registry.lock().expect("registry poisoned");
        if let Some(i) = registry.iter().position(|(p, _)| *p == self.path) {
            registry.swap_remove(i);
            remove_own(&self.path, self.entry);
        }
    }
}

/// Sets the sticky bit on `tmp`, by its path, and moves it to `path` without
/// replacing an existing entry. `Ok(false)` when `path` exists.
fn place(tmp: &Path, path: &Path, rename: Rename) -> io::Result<bool> {
    let mode = std::fs::symlink_metadata(tmp)?.mode();
    std::fs::set_permissions(
        tmp,
        std::fs::Permissions::from_mode((mode & 0o7777) | 0o1000),
    )?;
    if rename == Rename::NoReplace {
        match rustix::fs::renameat_with(CWD, tmp, CWD, path, RenameFlags::NOREPLACE) {
            Ok(()) => return Ok(true),
            Err(Errno::EXIST) => return Ok(false),
            // Not supported by the file system: the other way.
            Err(Errno::INVAL) => {}
            Err(e) => return Err(e.into()),
        }
    }
    match rustix::fs::link(tmp, path) {
        Ok(()) => {
            std::fs::remove_file(tmp)?;
            Ok(true)
        }
        Err(Errno::EXIST) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linux::dirs::tests::runtime;

    #[test]
    fn identifiers() {
        for _ in 0..100 {
            assert!(is_instance_id(&random_id()));
        }
        assert_ne!(random_id(), random_id());
        for bad in [
            "",
            "abcdefg",
            "abcdefghi",
            "abcdefg1",
            "ABCDEFGH",
            ".abcdefg",
            "abcdefg8",
        ] {
            assert!(!is_instance_id(bad), "{bad}");
        }
        assert!(is_instance_id("abcdef27"));
    }

    fn dir(name: &str) -> PathBuf {
        let env = runtime(name);
        let id = ProgramId::new("org.example.App").unwrap();
        crate::linux::dirs::program(&env, &id, true).unwrap()
    }

    fn publish(dir: &Path, ids: &[&str], rename: Rename) -> io::Result<Instance> {
        Instance::publish_in(
            dir,
            ProgramId::new("org.example.App").unwrap(),
            &mut ids.iter().map(|s| s.to_string()),
            rename,
            "/proc".into(),
        )
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        v.sort();
        v
    }

    #[tokio::test]
    async fn publishes_by_renaming_a_listening_socket() {
        for rename in [Rename::NoReplace, Rename::LinkOnly] {
            let d = dir(&format!("publish-{rename:?}"));
            let inst = publish(&d, &["aaaaaaaa"], rename).unwrap();
            assert_eq!(inst.id(), "aaaaaaaa");
            assert_eq!(names(&d), ["aaaaaaaa"]);
            let m = std::fs::symlink_metadata(inst.path()).unwrap();
            assert!(std::os::unix::fs::FileTypeExt::is_socket(&m.file_type()));
            assert_ne!(m.mode() & 0o1000, 0, "sticky bit");
            // Listening already: a connection is queued.
            std::os::unix::net::UnixStream::connect(inst.path()).unwrap();
            drop(inst);
            assert!(names(&d).is_empty());
        }
    }

    #[tokio::test]
    async fn existing_entries_are_not_replaced() {
        for rename in [Rename::NoReplace, Rename::LinkOnly] {
            let d = dir(&format!("taken-{rename:?}"));
            std::fs::write(d.join("aaaaaaaa"), "someone else").unwrap();
            let inst = publish(&d, &["aaaaaaaa", "bbbbbbbb"], rename).unwrap();
            assert_eq!(inst.id(), "bbbbbbbb");
            assert_eq!(names(&d), ["aaaaaaaa", "bbbbbbbb"]);
            assert_eq!(
                std::fs::read_to_string(d.join("aaaaaaaa")).unwrap(),
                "someone else"
            );
            assert!(publish(&d, &["aaaaaaaa", "bbbbbbbb"], rename).is_err());
            assert_eq!(names(&d), ["aaaaaaaa", "bbbbbbbb"]);
        }
    }

    #[tokio::test]
    async fn removes_only_its_own_entry() {
        let d = dir("own-entry");
        let inst = publish(&d, &["aaaaaaaa"], Rename::NoReplace).unwrap();
        std::fs::remove_file(inst.path()).unwrap();
        std::fs::write(inst.path(), "replacement").unwrap();
        drop(inst);
        assert_eq!(names(&d), ["aaaaaaaa"]);
    }

    #[tokio::test]
    async fn path_limit() {
        let env = runtime("long");
        let base = env.runtime_dir.clone().unwrap();
        // `<base>/opcp/<id>/.<instance>` with 107 bytes fits; 108 does not.
        let fixed = base.as_os_str().len() + "/opcp/".len() + "/.aaaaaaaa".len();
        for (len, ok) in [(107 - fixed, true), (108 - fixed, false)] {
            let id = ProgramId::new("a".repeat(len)).unwrap();
            let d = crate::linux::dirs::program(&env, &id, true).unwrap();
            let r = Instance::publish_in(
                &d,
                id,
                &mut std::iter::once("aaaaaaaa".to_string()),
                Rename::NoReplace,
                "/proc".into(),
            );
            assert_eq!(r.is_ok(), ok, "{len}");
            assert!(!d.join(".aaaaaaaa").exists());
        }
    }

    #[test]
    fn order_of_start() {
        use rustix::fs::{AtFlags, Timespec, Timestamps, utimensat};
        let d = dir("order");
        let at = |s: i64, ns: i64| Timestamps {
            last_access: Timespec {
                tv_sec: s,
                tv_nsec: ns,
            },
            last_modification: Timespec {
                tv_sec: s,
                tv_nsec: ns,
            },
        };
        for (name, s, ns) in [
            ("cccccccc", 100, 5),
            ("bbbbbbbb", 100, 7),
            ("aaaaaaaa", 101, 0),
            ("dddddddd", 100, 5),
        ] {
            std::fs::write(d.join(name), "").unwrap();
            utimensat(CWD, d.join(name), &at(s, ns), AtFlags::empty()).unwrap();
        }
        for other in [".eeeeeeee", "ABCDEFGH", "abc", "abcdefg1", "aaaaaaaaa"] {
            std::fs::write(d.join(other), "").unwrap();
        }
        let ids: Vec<_> = list(&d).into_iter().map(|e| e.id).collect();
        assert_eq!(ids, ["cccccccc", "dddddddd", "bbbbbbbb", "aaaaaaaa"]);
    }

    #[tokio::test]
    async fn unlisted_endpoints_are_published_the_same_way() {
        for rename in [Rename::NoReplace, Rename::LinkOnly] {
            let d = dir(&format!("unlisted-{rename:?}"));
            let inst = publish(&d, &["aaaaaaaa"], rename).unwrap();
            // An entry with the name, and a stale temporary entry.
            std::fs::write(d.join("aaaaaaaa.bbbbbbbb"), "taken").unwrap();
            std::fs::write(d.join(".aaaaaaaa.cccccccc"), "stale").unwrap();
            let keys = ["bbbbbbbb", "cccccccc", "dddddddd"];
            let u = inst
                .unlisted_with(&mut keys.iter().map(|s| s.to_string()), rename)
                .unwrap();
            assert_eq!(u.key(), "dddddddd");
            assert_eq!(u.instance(), "aaaaaaaa");
            assert_eq!(u.path(), d.join("aaaaaaaa.dddddddd"));
            let m = std::fs::symlink_metadata(u.path()).unwrap();
            assert!(std::os::unix::fs::FileTypeExt::is_socket(&m.file_type()));
            assert_ne!(m.mode() & 0o1000, 0, "sticky bit");
            std::os::unix::net::UnixStream::connect(u.path()).unwrap();
            // Ignored by discovery.
            let ids: Vec<_> = list(&d).into_iter().map(|e| e.id).collect();
            assert_eq!(ids, ["aaaaaaaa"]);

            // Dropping the endpoint removes its entry only.
            drop(u);
            assert_eq!(
                names(&d),
                [".aaaaaaaa.cccccccc", "aaaaaaaa", "aaaaaaaa.bbbbbbbb"]
            );

            // Dropping the instance removes its unlisted endpoints too, even
            // while they are held.
            let u = inst
                .unlisted_with(&mut std::iter::once("eeeeeeee".to_string()), rename)
                .unwrap();
            drop(inst);
            assert_eq!(names(&d), [".aaaaaaaa.cccccccc", "aaaaaaaa.bbbbbbbb"]);
            drop(u);
            assert_eq!(names(&d), [".aaaaaaaa.cccccccc", "aaaaaaaa.bbbbbbbb"]);
        }
    }

    #[tokio::test]
    async fn unlisted_path_limit() {
        let env = runtime("unlisted-long");
        let base = env.runtime_dir.clone().unwrap();
        // `<base>/opcp/<id>/.<instance>.<key>` with 107 bytes fits.
        let fixed = base.as_os_str().len() + "/opcp/".len() + "/.aaaaaaaa.kkkkkkkk".len();
        for (len, ok) in [(107 - fixed, true), (108 - fixed, false)] {
            let id = ProgramId::new("a".repeat(len)).unwrap();
            let d = crate::linux::dirs::program(&env, &id, true).unwrap();
            let inst = publish(&d, &["aaaaaaaa"], Rename::NoReplace).unwrap();
            let r = inst.unlisted_with(
                &mut std::iter::once("kkkkkkkk".to_string()),
                Rename::NoReplace,
            );
            assert_eq!(r.is_ok(), ok, "{len}");
            assert!(!d.join(".aaaaaaaa.kkkkkkkk").exists());
        }
    }

    #[test]
    fn unlisted_names() {
        assert_eq!(
            unlisted_name("aaaaaaaa.bbbbbbbb"),
            Some(("aaaaaaaa", "bbbbbbbb"))
        );
        for bad in [
            "aaaaaaaa",
            "aaaaaaaa.",
            ".aaaaaaaa.bbbbbbbb",
            "aaaaaaaa.bbbbbbbb.c",
            "aaaaaaaa.BBBBBBBB",
        ] {
            assert_eq!(unlisted_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn unlisted_entries_without_instance_are_removed() {
        let d = dir("clean");
        for n in [
            "aaaaaaaa",
            "aaaaaaaa.kkkkkkkk",
            "bbbbbbbb.kkkkkkkk",
            "bbbbbbbb.llllllll",
            "bbbbbbbb.x",
            ".cccccccc.kkkkkkkk",
            ".dddddddd",
            "dddddddd.kkkkkkkk",
        ] {
            std::fs::write(d.join(n), "").unwrap();
        }
        clean_unlisted(&d);
        assert_eq!(
            names(&d),
            [
                ".cccccccc.kkkkkkkk",
                ".dddddddd",
                "aaaaaaaa",
                "aaaaaaaa.kkkkkkkk",
                "bbbbbbbb.x"
            ]
        );
    }
}
