//! Items on the command line: `KIND[;MEDIA_TYPE]:VALUE`.

use std::fs::File;
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;

use bytes::Bytes;
use opcp_desktop::core::{Content, Filename, Location, MediaType};
use opcp_desktop::{SharedMimeInfo, file_uri, media_type_of};

pub type Item = Content<Bytes, OwnedFd>;

pub fn parse(arg: &str, mime: &SharedMimeInfo) -> Result<Item, String> {
    let (head, value) = arg
        .split_once(':')
        .ok_or_else(|| format!("{arg:?}: expected KIND:VALUE"))?;
    let (kind, explicit) = match head.split_once(';') {
        Some((k, m)) => (k, Some(m)),
        None => (head, None),
    };
    let media_type = |default: &str| {
        MediaType::parse(explicit.unwrap_or(default)).map_err(|e| format!("{arg:?}: {e}"))
    };
    let bad = |e: opcp_desktop::core::ContentError| format!("{arg:?}: {e}");
    match kind {
        "text" => Content::text(media_type("text/plain")?, value).map_err(bad),
        "data" => {
            let bytes = std::fs::read(value).map_err(|e| format!("{value}: {e}"))?;
            let c = Content::data(media_type("application/octet-stream")?, Bytes::from(bytes))
                .map_err(bad)?;
            Ok(with_filename(c, Path::new(value)))
        }
        "handle" if value == "-" => {
            let fd = std::io::stdin()
                .as_fd()
                .try_clone_to_owned()
                .map_err(|e| format!("stdin: {e}"))?;
            Content::handle(media_type("application/octet-stream")?, fd).map_err(bad)
        }
        "handle" => {
            // Opened for reading only, as the core requires.
            let file = File::open(value).map_err(|e| format!("{value}: {e}"))?;
            let path = Path::new(value);
            let location = file_uri(path).and_then(|u| Location::new(u).ok());
            let c = Content::new(
                media_type("application/octet-stream")?,
                location,
                Some(opcp_desktop::core::Bytes::Handle(OwnedFd::from(file))),
            )
            .map_err(bad)?;
            Ok(with_filename(c, path))
        }
        "file" => {
            let path = Path::new(value);
            let mt = match explicit {
                Some(_) => media_type("")?,
                None => media_type_of(path, mime).map_err(|e| format!("{value}: {e}"))?,
            };
            let location = file_uri(path)
                .and_then(|u| Location::new(u).ok())
                .ok_or_else(|| format!("{value}: no file URI for this path"))?;
            if mt.is_directory() {
                return Content::new(mt, Some(location), None).map_err(bad);
            }
            // Opened for reading only, as the core requires.
            let file = File::open(path).map_err(|e| format!("{value}: {e}"))?;
            let c = Content::new(
                mt,
                Some(location),
                Some(opcp_desktop::core::Bytes::Handle(OwnedFd::from(file))),
            )
            .map_err(bad)?;
            Ok(with_filename(c, path))
        }
        "location" => Content::new(
            media_type("application/octet-stream")?,
            Some(Location::new(value).map_err(bad)?),
            None,
        )
        .map_err(bad),
        _ => Err(format!(
            "{arg:?}: unknown kind {kind:?} (text, data, handle, file, location)"
        )),
    }
}

fn with_filename(c: Item, path: &Path) -> Item {
    match path
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| Filename::new(n).ok())
    {
        Some(f) => c.with_filename(f),
        None => c,
    }
}

/// What kind of file a descriptor is, for display.
pub fn file_kind(fd: &OwnedFd) -> &'static str {
    use std::os::unix::fs::FileTypeExt;
    let Ok(file) = fd.try_clone().map(File::from) else {
        return "?";
    };
    match file.metadata().map(|m| m.file_type()) {
        Ok(t) if t.is_file() => "file",
        Ok(t) if t.is_fifo() => "pipe",
        Ok(t) if t.is_socket() => "socket",
        Ok(t) if t.is_char_device() => "char device",
        _ => "other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opcp_desktop::core::Bytes as B;

    fn parse(arg: &str) -> Result<Item, String> {
        let mut mime = SharedMimeInfo::default();
        mime.add_globs2("50:image/png:*.png\n");
        super::parse(arg, &mime)
    }

    #[test]
    fn kinds_and_types() {
        let c = parse("text:hola: mundo").unwrap();
        assert_eq!(c.media_type().as_str(), "text/plain");
        assert!(matches!(c.bytes(), Some(B::Text(t)) if t == "hola: mundo"));
        let c = parse("text;text/markdown:# t").unwrap();
        assert_eq!(c.media_type().as_str(), "text/markdown");
        let c = parse("location;inode/directory:file:///tmp").unwrap();
        assert!(c.bytes().is_none());
        assert!(parse("text;text/plain; charset=utf-8:x").is_err());
        assert!(parse("blob:x").is_err());
        assert!(parse("nocolon").is_err());
    }

    #[test]
    fn file_uris_are_encoded() {
        let dir = std::env::temp_dir().join(format!("opcp cli é {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a#b.txt");
        std::fs::write(&f, "x").unwrap();
        let uri = file_uri(&f).unwrap();
        let tail = format!("/opcp%20cli%20%C3%A9%20{}/a%23b.txt", std::process::id());
        assert!(uri.starts_with("file:///") && uri.ends_with(&tail), "{uri}");
        assert!(Location::new(uri).is_ok());
        let c = parse(&format!("handle:{}", f.display())).unwrap();
        assert_eq!(c.filename().unwrap().as_str(), "a#b.txt");
        assert!(c.location().is_some());
    }

    #[test]
    fn local_files_with_their_type() {
        let dir = std::env::temp_dir().join(format!("opcp-cli-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("cat.png");
        std::fs::write(&png, b"\x89PNG").unwrap();
        let c = parse(&format!("file:{}", png.display())).unwrap();
        assert_eq!(c.media_type().as_str(), "image/png");
        assert_eq!(c.filename().unwrap().as_str(), "cat.png");
        assert!(c.location().unwrap().as_str().ends_with("/cat.png"));
        assert!(matches!(c.bytes(), Some(B::Handle(_))));
        let c = parse(&format!("file;image/x-other:{}", png.display())).unwrap();
        assert_eq!(c.media_type().as_str(), "image/x-other");
        let d = parse(&format!("file:{}", dir.display())).unwrap();
        assert_eq!(d.media_type().as_str(), "inode/directory");
        assert!(d.bytes().is_none());
        assert!(parse("file:/no/such/opcp/file").is_err());
    }
}
