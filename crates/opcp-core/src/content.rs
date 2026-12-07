//! Content items (core, "Content").
//!
//! A [`Content`] is generic over how its bytes are held, so that the core does
//! not depend on any transport or operating system:
//! - `D` is what holds `data` (an in-memory buffer, a stream, a part index on
//!   the wire);
//! - `H` is what holds `handle` (an open file descriptor, an index on the wire).
//!
//! The invariants of the core are kept by construction: at most one of `text`,
//! `data` and `handle` (an enum), and `location`, the bytes, or both.

use crate::media::MediaType;

/// Why a content item, or one of its fields, is invalid.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ContentError {
    #[error("a content item must contain `location`, the bytes, or both")]
    Empty,
    #[error("an `inode/directory` content item must contain `location` and no bytes")]
    DirectoryWithBytes,
    #[error("`media_type` must not have a `charset` parameter when the content is `text`")]
    TextWithCharset,
    #[error("invalid `filename`: {0}")]
    Filename(&'static str),
    #[error("invalid `location`: {0}")]
    Location(&'static str),
}

/// A suggested file name: no path separators, no NUL, not `.` nor `..`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filename(String);

impl Filename {
    pub fn new(s: impl Into<String>) -> Result<Self, ContentError> {
        let s = s.into();
        if s.contains(['/', '\\', '\0']) {
            return Err(ContentError::Filename("contains a path separator or NUL"));
        }
        if s == "." || s == ".." {
            return Err(ContentError::Filename("is `.` or `..`"));
        }
        Ok(Self(s))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The URI of the original: a URI as defined in RFC 3986, section 3. A
/// relative reference is not allowed; a fragment is.
///
/// Validation is syntactic: a valid scheme, then only characters allowed in a
/// URI, with well-formed percent-encoding, and at most one `#`, which starts
/// the fragment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location(String);

impl Location {
    pub fn new(s: impl Into<String>) -> Result<Self, ContentError> {
        let s = s.into();
        let (scheme, rest) = s
            .split_once(':')
            .ok_or(ContentError::Location("no scheme"))?;
        let mut sc = scheme.bytes();
        if !sc.next().is_some_and(|b| b.is_ascii_alphabetic())
            || !sc.all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
        {
            return Err(ContentError::Location("invalid scheme"));
        }
        let (rest, fragment) = match rest.split_once('#') {
            Some((r, f)) => (r, Some(f)),
            None => (rest, None),
        };
        check_uri_chars(rest, b"-._~:/?[]@!$&'()*+,;=")?;
        if let Some(f) = fragment {
            // RFC 3986: fragment = *( pchar / "/" / "?" ).
            check_uri_chars(f, b"-._~:/?@!$&'()*+,;=")?;
        }
        Ok(Self(s))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
    /// The scheme, lowercased.
    pub fn scheme(&self) -> String {
        self.0
            .split_once(':')
            .map(|(s, _)| s.to_ascii_lowercase())
            .unwrap_or_default()
    }
}

/// Every byte is alphanumeric, one of `allowed`, or a percent-encoded octet.
fn check_uri_chars(s: &str, allowed: &[u8]) -> Result<(), ContentError> {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                if !(i + 2 < b.len()
                    && b[i + 1].is_ascii_hexdigit()
                    && b[i + 2].is_ascii_hexdigit())
                {
                    return Err(ContentError::Location("bad percent-encoding"));
                }
                i += 3;
                continue;
            }
            c if c.is_ascii_alphanumeric() || allowed.contains(&c) => {}
            _ => return Err(ContentError::Location("character not allowed in a URI")),
        }
        i += 1;
    }
    Ok(())
}

/// The bytes of a content item: exactly one of `text`, `data` and `handle`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bytes<D, H> {
    Text(String),
    Data(D),
    Handle(H),
}

impl<D, H> Bytes<D, H> {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Text(_) => "text",
            Self::Data(_) => "data",
            Self::Handle(_) => "handle",
        }
    }
}

/// One piece of content with a media type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Content<D, H> {
    pub(crate) media_type: MediaType,
    pub(crate) filename: Option<Filename>,
    pub(crate) location: Option<Location>,
    pub(crate) bytes: Option<Bytes<D, H>>,
}

impl<D, H> Content<D, H> {
    /// Builds a content item and checks the rules of the core.
    pub fn new(
        media_type: MediaType,
        location: Option<Location>,
        bytes: Option<Bytes<D, H>>,
    ) -> Result<Self, ContentError> {
        if location.is_none() && bytes.is_none() {
            return Err(ContentError::Empty);
        }
        if media_type.is_directory() && (location.is_none() || bytes.is_some()) {
            return Err(ContentError::DirectoryWithBytes);
        }
        if matches!(bytes, Some(Bytes::Text(_))) && media_type.has_param("charset") {
            return Err(ContentError::TextWithCharset);
        }
        Ok(Self {
            media_type,
            filename: None,
            location,
            bytes,
        })
    }

    /// Content as text.
    pub fn text(media_type: MediaType, text: impl Into<String>) -> Result<Self, ContentError> {
        Self::new(media_type, None, Some(Bytes::Text(text.into())))
    }

    /// Content as bytes.
    pub fn data(media_type: MediaType, data: D) -> Result<Self, ContentError> {
        Self::new(media_type, None, Some(Bytes::Data(data)))
    }

    /// Content read from an open file.
    pub fn handle(media_type: MediaType, handle: H) -> Result<Self, ContentError> {
        Self::new(media_type, None, Some(Bytes::Handle(handle)))
    }

    pub fn with_filename(mut self, filename: Filename) -> Self {
        self.filename = Some(filename);
        self
    }

    pub fn media_type(&self) -> &MediaType {
        &self.media_type
    }
    pub fn filename(&self) -> Option<&Filename> {
        self.filename.as_ref()
    }
    pub fn location(&self) -> Option<&Location> {
        self.location.as_ref()
    }
    pub fn bytes(&self) -> Option<&Bytes<D, H>> {
        self.bytes.as_ref()
    }
    pub fn into_bytes(self) -> Option<Bytes<D, H>> {
        self.bytes
    }

    /// Replaces how the bytes are held (for example, a wire index by the
    /// file it refers to). The rules of the core do not depend on `D` and `H`,
    /// so they still hold.
    pub fn try_map<D2, H2, E>(
        self,
        data: impl FnOnce(D) -> Result<D2, E>,
        handle: impl FnOnce(H) -> Result<H2, E>,
    ) -> Result<Content<D2, H2>, E> {
        let bytes = match self.bytes {
            None => None,
            Some(Bytes::Text(t)) => Some(Bytes::Text(t)),
            Some(Bytes::Data(d)) => Some(Bytes::Data(data(d)?)),
            Some(Bytes::Handle(h)) => Some(Bytes::Handle(handle(h)?)),
        };
        Ok(Content {
            media_type: self.media_type,
            filename: self.filename,
            location: self.location,
            bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type C = Content<Vec<u8>, u32>;

    fn mt(s: &str) -> MediaType {
        MediaType::parse(s).unwrap()
    }

    #[test]
    fn needs_location_or_bytes() {
        assert_eq!(
            C::new(mt("text/plain"), None, None),
            Err(ContentError::Empty)
        );
        let loc = Location::new("file:///tmp/a.txt").unwrap();
        assert!(C::new(mt("text/plain"), Some(loc.clone()), None).is_ok());
        assert!(C::new(mt("text/plain"), Some(loc), Some(Bytes::Text("x".into()))).is_ok());
    }

    #[test]
    fn directories_carry_location_only() {
        let loc = Location::new("file:///home/u/Pictures").unwrap();
        assert!(C::new(mt("inode/directory"), Some(loc.clone()), None).is_ok());
        assert_eq!(
            C::new(mt("inode/directory"), Some(loc), Some(Bytes::Handle(0))),
            Err(ContentError::DirectoryWithBytes)
        );
        assert_eq!(
            C::handle(mt("inode/directory"), 0),
            Err(ContentError::DirectoryWithBytes)
        );
    }

    #[test]
    fn text_has_no_charset() {
        assert_eq!(
            C::text(mt("text/plain; charset=utf-8"), "x"),
            Err(ContentError::TextWithCharset)
        );
        assert!(C::data(mt("text/plain; charset=latin1"), vec![0xe9]).is_ok());
    }

    /// Using `text` only with text types is up to the sender; the core does
    /// not check it.
    #[test]
    fn text_with_any_media_type() {
        assert!(C::text(mt("application/json"), "{}").is_ok());
        assert!(C::text(mt("image/svg+xml"), "<svg/>").is_ok());
        assert!(C::text(mt("application/octet-stream"), "x").is_ok());
    }

    #[test]
    fn filenames() {
        for bad in ["a/b", "a\\b", "a\0b", ".", ".."] {
            assert!(Filename::new(bad).is_err(), "{bad:?}");
        }
        for ok in ["a.txt", "...", ".hidden", "informe final.pdf"] {
            assert!(Filename::new(ok).is_ok(), "{ok:?}");
        }
    }

    #[test]
    fn locations() {
        for ok in [
            "file:///tmp/a%20b.txt",
            "https://example.org/x?y=1",
            "urn:isbn:0451450523",
            "mailto:a@b.c",
            "https://x/#frag",
            "file:///tmp/a.pdf#page=3",
            "https://x/?q=1#a/b?c",
            "urn:x#",
        ] {
            assert!(Location::new(ok).is_ok(), "{ok:?}");
        }
        for bad in [
            "/tmp/a",
            "a b:c",
            "1http://x",
            "file:///a b",
            "file:///a%2",
            "https://x/#a#b",
            "https://x/#a[1]",
            "https://x/#a b",
            "#frag",
            "",
            "http://é",
        ] {
            assert!(Location::new(bad).is_err(), "{bad:?}");
        }
        assert_eq!(Location::new("FILE:///x").unwrap().scheme(), "file");
    }

    #[test]
    fn map_keeps_fields() {
        let c = C::handle(mt("application/pdf"), 1)
            .unwrap()
            .with_filename(Filename::new("a.pdf").unwrap());
        let m: Content<Vec<u8>, String> = c.try_map(Ok::<_, ()>, |h| Ok(format!("fd{h}"))).unwrap();
        assert_eq!(m.bytes(), Some(&Bytes::Handle("fd1".to_string())));
        assert_eq!(m.filename().unwrap().as_str(), "a.pdf");
    }
}
