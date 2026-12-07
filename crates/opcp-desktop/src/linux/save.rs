//! Saving content to a file, to launch a program through the native
//! registry with it: the download directory, the name of the file and how
//! it is created.

use std::io::{self, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use opcp_core::{Bytes, Content, MediaType};
use rustix::fs::{AtFlags, Mode, OFlags, RenameFlags};
use rustix::io::Errno;

use super::env::Env;
use super::mime::SharedMimeInfo;

/// Name of a saved file when the item has no `filename`.
const DEFAULT_NAME: &str = "content";

/// Most names tried for one file before giving up.
const MAX_TRIES: u32 = 1000;

/// The download directory: `XDG_DOWNLOAD_DIR` in `user-dirs.dirs` under
/// `$XDG_CONFIG_HOME`, or under `$HOME/.config`, when it is an absolute path
/// to an existing directory; otherwise `$HOME`. `None` without `$HOME`.
pub fn download_dir(env: &Env) -> Option<PathBuf> {
    let home = env.home.as_deref()?;
    let config = match &env.config_home {
        Some(c) => c.clone(),
        None => home.join(".config"),
    };
    let found = std::fs::read(config.join("user-dirs.dirs"))
        .ok()
        .and_then(|text| user_dir(&text, "XDG_DOWNLOAD_DIR", home))
        .filter(|p| p.is_absolute() && p.is_dir());
    Some(found.unwrap_or_else(|| home.to_owned()))
}

/// The value of `key` in a `user-dirs.dirs` file: `KEY="<path>"`, where
/// `<path>` is an absolute path or `$HOME` optionally followed by `/` and a
/// relative path. As GLib and `xdg-user-dir` read it, spaces around `=` and
/// text after the closing quote are allowed, and `\` escapes the next
/// character (as in `xdg-user-dir`). A value in any other form is ignored;
/// the last value that is not ignored applies.
fn user_dir(text: &[u8], key: &str, home: &Path) -> Option<PathBuf> {
    let mut found = None;
    for line in text.split(|&b| b == b'\n') {
        let line = line.trim_ascii();
        if line.starts_with(b"#") {
            continue;
        }
        let Some(rest) = line.strip_prefix(key.as_bytes()) else {
            continue;
        };
        let Some(rest) = rest.trim_ascii_start().strip_prefix(b"=") else {
            continue;
        };
        let Some(quoted) = rest.trim_ascii().strip_prefix(b"\"") else {
            continue;
        };
        // The value up to the closing quote, unescaped.
        let mut value = Vec::new();
        let mut closed = false;
        let mut it = quoted.iter();
        while let Some(&b) = it.next() {
            match b {
                b'\\' => value.extend(it.next()),
                b'"' => {
                    closed = true;
                    break;
                }
                _ => value.push(b),
            }
        }
        if !closed {
            continue;
        }
        found = Some(match value.strip_prefix(b"$HOME") {
            Some([]) => home.to_owned(),
            Some(r) if r.starts_with(b"/") => {
                let mut p = home.as_os_str().as_bytes().to_vec();
                p.extend_from_slice(r);
                PathBuf::from(std::ffi::OsString::from_vec(p))
            }
            None if value.starts_with(b"/") => PathBuf::from(std::ffi::OsString::from_vec(value)),
            _ => continue,
        });
    }
    found
}

/// The name of a saved file, as a function of the attempt: the first, then
/// `name (1).ext`, `name (2).ext`... It comes from `filename` with control
/// characters replaced and leading `.` removed, ends in an extension that
/// shared-mime-info associates with the media type when it has any, and is
/// shortened to `max` bytes keeping its extension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedName {
    stem: String,
    /// The extension, with its `.`, or empty.
    ext: String,
    max: usize,
}

impl SavedName {
    pub fn new(filename: Option<&str>, extensions: &[String], max: usize) -> Self {
        let clean: String = filename
            .unwrap_or("")
            .chars()
            .map(|c| if c.is_control() || c == '/' { '_' } else { c })
            .collect();
        let clean = clean.trim_start_matches('.');
        let name = if clean.is_empty() {
            DEFAULT_NAME
        } else {
            clean
        };
        let lower = name.to_lowercase();
        // The longest associated extension that the name already ends in.
        let kept = extensions
            .iter()
            .filter(|e| {
                let dotted = format!(".{}", e.to_lowercase());
                lower.len() > dotted.len() && lower.ends_with(&dotted)
            })
            .max_by_key(|e| e.len());
        let (stem, ext) = match (kept, extensions.first()) {
            (Some(e), _) => {
                let at = name.len() - e.len() - 1;
                (name[..at].to_owned(), name[at..].to_owned())
            }
            (None, Some(first)) => (name.to_owned(), format!(".{first}")),
            // Without associated extensions, the extension of the name.
            (None, None) => match name.rfind('.') {
                Some(at) if at > 0 => (name[..at].to_owned(), name[at..].to_owned()),
                _ => (name.to_owned(), String::new()),
            },
        };
        Self { stem, ext, max }
    }

    /// The name for attempt `n`.
    pub fn attempt(&self, n: u32) -> String {
        let tail = match n {
            0 => self.ext.clone(),
            n => format!(" ({n}){}", self.ext),
        };
        if tail.len() >= self.max {
            return truncate(&format!("{}{tail}", self.stem), self.max).to_owned();
        }
        let stem = truncate(&self.stem, self.max - tail.len());
        let stem = if stem.is_empty() { DEFAULT_NAME } else { stem };
        format!("{stem}{tail}")
    }
}

/// The longest prefix of `s` of at most `max` bytes that ends on a
/// character boundary.
fn truncate(s: &str, max: usize) -> &str {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Why saving failed.
#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("the content is larger than {0} bytes")]
    TooLarge(u64),
    #[error("no free name")]
    NoName,
}

/// The download directory, open and checked.
#[derive(Debug)]
pub struct SaveDir {
    fd: OwnedFd,
    path: PathBuf,
    name_max: usize,
}

impl SaveDir {
    /// Opens the download directory. The user chooses it: it is not
    /// checked, and a symbolic link to a directory is followed. Files are
    /// created in it relative to the open directory.
    pub fn open(env: &Env) -> io::Result<Self> {
        let path = download_dir(env)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?;
        Self::open_at(path)
    }

    pub fn open_at(path: PathBuf) -> io::Result<Self> {
        let fd = rustix::fs::open(
            &path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let name_max = rustix::fs::fstatvfs(&fd)
            .map(|s| s.f_namemax as usize)
            .unwrap_or(255)
            .clamp(16, 255);
        Ok(Self { fd, path, name_max })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn name_max(&self) -> usize {
        self.name_max
    }

    /// Writes at most `limit` bytes from `source` to a new file without
    /// execute permission, named by `name`: created under a temporary name
    /// that starts with `.`, then renamed without replacing any entry. The
    /// path of the file.
    pub fn save(
        &self,
        name: &SavedName,
        source: &mut dyn Read,
        limit: u64,
    ) -> Result<PathBuf, SaveError> {
        let (tmp, file) = self.create_temporary()?;
        let placed = write_limited(file, source, limit).and_then(|()| self.place(&tmp, name));
        if placed.is_err() {
            let _ = rustix::fs::unlinkat(&self.fd, &tmp, AtFlags::empty());
        }
        placed.map(|n| self.path.join(n))
    }

    fn create_temporary(&self) -> io::Result<(String, std::fs::File)> {
        loop {
            let tmp = format!(".opcp-{}.part", super::instance::random_id());
            match rustix::fs::openat(
                &self.fd,
                &tmp,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::from_raw_mode(0o666),
            ) {
                Ok(fd) => return Ok((tmp, std::fs::File::from(fd))),
                Err(Errno::EXIST) => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// Moves `tmp` to the first name of `name` under which no entry exists.
    fn place(&self, tmp: &str, name: &SavedName) -> Result<String, SaveError> {
        let mut link_only = false;
        for n in 0..MAX_TRIES {
            let to = name.attempt(n);
            debug_assert!(opcp_core::save::is_valid_saved_name(&to));
            if !link_only {
                match rustix::fs::renameat_with(
                    &self.fd,
                    tmp,
                    &self.fd,
                    &to,
                    RenameFlags::NOREPLACE,
                ) {
                    Ok(()) => return Ok(to),
                    Err(Errno::EXIST) => continue,
                    // Not supported by the file system: the other way.
                    Err(Errno::INVAL) => link_only = true,
                    Err(e) => return Err(io::Error::from(e).into()),
                }
            }
            match rustix::fs::linkat(&self.fd, tmp, &self.fd, &to, AtFlags::empty()) {
                Ok(()) => {
                    rustix::fs::unlinkat(&self.fd, tmp, AtFlags::empty())
                        .map_err(io::Error::from)?;
                    return Ok(to);
                }
                Err(Errno::EXIST) => continue,
                Err(e) => return Err(io::Error::from(e).into()),
            }
        }
        Err(SaveError::NoName)
    }
}

fn write_limited(
    mut file: std::fs::File,
    source: &mut dyn Read,
    limit: u64,
) -> Result<(), SaveError> {
    let copied = io::copy(&mut source.take(limit), &mut file)?;
    if copied == limit {
        // One more byte means it is larger than the limit.
        let mut one = [0u8; 1];
        if source.read(&mut one)? > 0 {
            return Err(SaveError::TooLarge(limit));
        }
    }
    file.flush()?;
    Ok(())
}

/// Saves the bytes of `item` in `dir`, under a name derived from its
/// `filename` and media type. The path of the file.
pub fn save_item<D: AsRef<[u8]>>(
    dir: &SaveDir,
    item: &Content<D, OwnedFd>,
    mime: &SharedMimeInfo,
    limit: u64,
) -> Result<PathBuf, SaveError> {
    let name = SavedName::new(
        item.filename().map(|f| f.as_str()),
        &mime.extensions(item.media_type()),
        dir.name_max(),
    );
    match item.bytes() {
        Some(Bytes::Text(t)) => dir.save(&name, &mut t.as_bytes(), limit),
        Some(Bytes::Data(d)) => dir.save(&name, &mut d.as_ref(), limit),
        Some(Bytes::Handle(fd)) => {
            let mut file = std::fs::File::from(fd.as_fd().try_clone_to_owned()?);
            dir.save(&name, &mut file, limit)
        }
        None => Err(io::Error::new(io::ErrorKind::InvalidInput, "no bytes to save").into()),
    }
}

/// Whether the bytes of `item` are the content at its `location`: its
/// handle is the regular file at the path of its `file` URI.
pub fn bytes_at_location<D>(item: &Content<D, OwnedFd>) -> bool {
    use std::os::unix::fs::MetadataExt;
    let (Some(Bytes::Handle(fd)), Some(loc)) = (item.bytes(), item.location()) else {
        return false;
    };
    let Some(path) = super::launch::file_path(loc.as_str()) else {
        return false;
    };
    let (Ok(st), Ok(m)) = (rustix::fs::fstat(fd), std::fs::metadata(path)) else {
        return false;
    };
    m.is_file()
        && rustix::fs::FileType::from_raw_mode(st.st_mode).is_file()
        && st.st_dev == m.dev()
        && st.st_ino == m.ino()
}

/// The media type of a local file: `inode/directory` for a directory, then
/// by the glob patterns of its name, then `text/plain` when its first bytes
/// are UTF-8 text without NUL, and otherwise `application/octet-stream`.
pub fn media_type_of(path: &Path, mime: &SharedMimeInfo) -> io::Result<MediaType> {
    let parse = |s| MediaType::parse(s).expect("valid");
    let m = std::fs::metadata(path)?;
    if m.is_dir() {
        return Ok(parse("inode/directory"));
    }
    if let Some(t) = path
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| mime.type_of_name(n))
    {
        return Ok(t);
    }
    let mut head = Vec::new();
    std::fs::File::open(path)?
        .take(4096)
        .read_to_end(&mut head)?;
    let text = match std::str::from_utf8(&head) {
        Ok(s) => !s.contains('\0'),
        // A character cut at the end of what was read.
        Err(e) => e.error_len().is_none() && !head[..e.valid_up_to()].contains(&0),
    };
    Ok(parse(if text && !head.is_empty() {
        "text/plain"
    } else {
        "application/octet-stream"
    }))
}

/// The `file` URI (RFC 8089) of a local path, made absolute and with
/// symbolic links resolved, percent-encoded.
pub fn file_uri(path: &Path) -> Option<String> {
    let abs = std::fs::canonicalize(path).ok()?;
    let mut s = String::from("file://");
    for &b in abs.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn root(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("opcp-save-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        d
    }

    #[test]
    fn user_dirs_file() {
        let home = Path::new("/home/u");
        let get = |t: &str| user_dir(t.as_bytes(), "XDG_DOWNLOAD_DIR", home);
        assert_eq!(
            get("# c\nXDG_DESKTOP_DIR=\"$HOME/Desktop\"\nXDG_DOWNLOAD_DIR=\"$HOME/Descargas\"\n"),
            Some("/home/u/Descargas".into())
        );
        assert_eq!(get("XDG_DOWNLOAD_DIR=\"/srv/dl\""), Some("/srv/dl".into()));
        assert_eq!(get("XDG_DOWNLOAD_DIR=\"$HOME\""), Some("/home/u".into()));
        assert_eq!(
            get("XDG_DOWNLOAD_DIR=\"$HOME/a \\\"b\\\"\""),
            Some("/home/u/a \"b\"".into())
        );
        // The last one applies.
        assert_eq!(
            get("XDG_DOWNLOAD_DIR=\"/a\"\nXDG_DOWNLOAD_DIR=\"/b\"\n"),
            Some("/b".into())
        );
        assert_eq!(get("XDG_DOWNLOAD_DIR=\"$HOMEX/a\""), None);
        assert_eq!(get("XDG_DOWNLOAD_DIR=/a"), None);
        assert_eq!(get("XDG_DOWNLOAD_DIR=\"/a"), None);
        assert_eq!(get("XDG_DOWNLOAD_DIRX=\"/a\""), None);
        assert_eq!(get("XDG_DOWNLOAD_DIR=\"rel\""), None);
        assert_eq!(get("XDG_DOWNLOAD_DIR=\"\""), None);
        assert_eq!(get("XDG_DOWNLOAD_DIR=\"${HOME}/a\""), None);
        assert_eq!(get("XDG_DOWNLOAD_DIR=\"~/a\""), None);
        assert_eq!(get("XDG_DOWNLOAD_DIR='/a'"), None);
        // An ignored value does not replace an earlier one.
        for later in ["\"rel\"", "\"$HOMEX\"", "/c", "\"/c"] {
            assert_eq!(
                get(&format!(
                    "XDG_DOWNLOAD_DIR=\"/a\"\nXDG_DOWNLOAD_DIR={later}\n"
                )),
                Some("/a".into()),
                "{later}"
            );
        }
        // Spaces around `=` and text after the closing quote, as GLib.
        assert_eq!(get("XDG_DOWNLOAD_DIR = \"/a\" # x"), Some("/a".into()));
    }

    #[test]
    fn download_directory() {
        let r = root("dl");
        let home = r.join("home");
        let config = r.join("config");
        std::fs::create_dir_all(home.join(".config")).unwrap();
        std::fs::create_dir_all(home.join("Descargas")).unwrap();
        std::fs::create_dir_all(&config).unwrap();
        let mut env = Env {
            home: Some(home.clone()),
            config_home: None,
            ..Env::from_process()
        };
        // No file: $HOME.
        assert_eq!(download_dir(&env), Some(home.clone()));
        std::fs::write(
            home.join(".config/user-dirs.dirs"),
            "XDG_DOWNLOAD_DIR=\"$HOME/Descargas\"\n",
        )
        .unwrap();
        assert_eq!(download_dir(&env), Some(home.join("Descargas")));
        // $XDG_CONFIG_HOME, when set, without the key: $HOME.
        env.config_home = Some(config.clone());
        assert_eq!(download_dir(&env), Some(home.clone()));
        // Not an existing directory, or relative: $HOME.
        std::fs::write(
            config.join("user-dirs.dirs"),
            "XDG_DOWNLOAD_DIR=\"$HOME/No\"\n",
        )
        .unwrap();
        assert_eq!(download_dir(&env), Some(home.clone()));
        std::fs::write(
            config.join("user-dirs.dirs"),
            "XDG_DOWNLOAD_DIR=\"Descargas\"\n",
        )
        .unwrap();
        assert_eq!(download_dir(&env), Some(home.clone()));
        env.home = None;
        assert_eq!(download_dir(&env), None);
    }

    fn ext(e: &[&str]) -> Vec<String> {
        e.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn names() {
        let png = ext(&["png"]);
        let n = |f: Option<&str>, e: &[String]| SavedName::new(f, e, 255).attempt(0);
        assert_eq!(n(Some("cat.png"), &png), "cat.png");
        assert_eq!(n(Some("cat.PNG"), &png), "cat.PNG");
        assert_eq!(n(Some("cat"), &png), "cat.png");
        assert_eq!(n(Some("cat.jpg"), &png), "cat.jpg.png");
        assert_eq!(n(None, &png), "content.png");
        assert_eq!(n(Some(".bash_profile"), &[]), "bash_profile");
        assert_eq!(n(Some("..."), &[]), "content");
        assert_eq!(n(Some(".png"), &png), "png.png");
        assert_eq!(n(Some("a\nb\u{7f}c.txt"), &ext(&["txt"])), "a_b_c.txt");
        assert_eq!(n(Some("a.tar.gz"), &ext(&["tar.gz", "tgz"])), "a.tar.gz");
        // Without associated extensions, the name keeps its own.
        let s = SavedName::new(Some("notes.md"), &[], 255);
        assert_eq!(s.attempt(2), "notes (2).md");
        assert_eq!(SavedName::new(None, &[], 255).attempt(1), "content (1)");
        assert_eq!(
            SavedName::new(Some("cat"), &png, 255).attempt(3),
            "cat (3).png"
        );
    }

    #[test]
    fn names_are_shortened_keeping_the_extension() {
        let long = "é".repeat(200);
        let s = SavedName::new(Some(&long), &ext(&["png"]), 255);
        let a = s.attempt(0);
        assert!(a.len() <= 255 && a.ends_with(".png"), "{a}");
        let b = s.attempt(12);
        assert!(b.len() <= 255 && b.ends_with(" (12).png"), "{b}");
        let tiny = SavedName::new(Some("abcdef"), &ext(&["longextension"]), 10);
        assert_eq!(tiny.attempt(0), "abcdef.lon");
    }

    fn saver(name: &str) -> SaveDir {
        let d = root(name);
        SaveDir::open_at(d).unwrap()
    }

    #[test]
    fn saving() {
        use std::os::unix::fs::MetadataExt;
        let dir = saver("files");
        let name = SavedName::new(Some("a.txt"), &ext(&["txt"]), dir.name_max());
        let p = dir.save(&name, &mut &b"hello"[..], 100).unwrap();
        assert_eq!(p, dir.path().join("a.txt"));
        assert_eq!(std::fs::read(&p).unwrap(), b"hello");
        assert_eq!(std::fs::metadata(&p).unwrap().mode() & 0o111, 0);
        // An existing entry, also a dangling symbolic link, is never
        // replaced: the next name is used.
        std::os::unix::fs::symlink("/nonexistent", dir.path().join("a (1).txt")).unwrap();
        let p = dir.save(&name, &mut &b"second"[..], 100).unwrap();
        assert_eq!(p, dir.path().join("a (2).txt"));
        assert_eq!(std::fs::read(dir.path().join("a.txt")).unwrap(), b"hello");
        // Too large: nothing is left behind.
        assert!(matches!(
            dir.save(&name, &mut &b"0123456789"[..], 9),
            Err(SaveError::TooLarge(9))
        ));
        assert!(dir.save(&name, &mut &b"012345678"[..], 9).is_ok());
        let left: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.starts_with('.'))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn directory_is_not_checked() {
        let d = root("checks");
        let real = d.join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(SaveDir::open_at(real.clone()).is_ok());
        // The user chose it: a symbolic link, or writable by others.
        std::os::unix::fs::symlink(&real, d.join("link")).unwrap();
        let link = SaveDir::open_at(d.join("link")).unwrap();
        let name = SavedName::new(Some("a.txt"), &[], link.name_max());
        assert!(link.save(&name, &mut &b"x"[..], 10).is_ok());
        assert!(real.join("a.txt").exists());
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(SaveDir::open_at(real.clone()).is_ok());
        std::fs::write(d.join("file"), "x").unwrap();
        assert!(SaveDir::open_at(d.join("file")).is_err());
    }

    #[test]
    fn handles_at_their_location() {
        use opcp_core::{Location, MediaType};
        let d = root("at");
        let f = d.join("a b.txt");
        std::fs::write(&f, "x").unwrap();
        std::fs::write(d.join("other.txt"), "x").unwrap();
        let mt = MediaType::parse("text/plain").unwrap();
        let item = |path: &Path, open: &Path| {
            let fd = OwnedFd::from(std::fs::File::open(open).unwrap());
            Content::<Vec<u8>, OwnedFd>::new(
                mt.clone(),
                Some(Location::new(file_uri(path).unwrap()).unwrap()),
                Some(Bytes::Handle(fd)),
            )
            .unwrap()
        };
        assert!(bytes_at_location(&item(&f, &f)));
        assert!(!bytes_at_location(&item(&f, &d.join("other.txt"))));
        let data = Content::<Vec<u8>, OwnedFd>::new(
            mt,
            Some(Location::new(file_uri(&f).unwrap()).unwrap()),
            Some(Bytes::Data(b"x".to_vec())),
        )
        .unwrap();
        assert!(!bytes_at_location(&data));
    }

    #[test]
    fn media_types_of_files() {
        let d = root("types");
        let mut mime = SharedMimeInfo::default();
        mime.add_globs2("50:image/png:*.png\n");
        let t = |name: &str, bytes: &[u8]| {
            let p = d.join(name);
            std::fs::write(&p, bytes).unwrap();
            media_type_of(&p, &mime).unwrap().as_str().to_owned()
        };
        assert_eq!(t("a.png", b"\x89PNG"), "image/png");
        assert_eq!(t("notes", "héllo".as_bytes()), "text/plain");
        assert_eq!(t("blob", b"\0\x01"), "application/octet-stream");
        assert_eq!(t("empty", b""), "application/octet-stream");
        assert_eq!(
            media_type_of(&d, &mime).unwrap().as_str(),
            "inode/directory"
        );
    }
}
