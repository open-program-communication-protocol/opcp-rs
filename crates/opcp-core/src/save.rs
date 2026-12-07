//! Saving content to a file (core, "Saving content to a file").
//!
//! To launch a program through the native registry, the sender may change a
//! content item that has bytes: drop the bytes when they are the content at
//! its `location`, or save them to a new file and pass that file instead.
//! Where and under which name the file is saved is set by the profile.

use crate::content::{Content, Location};

/// How a content item is passed through the native registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Passing {
    /// As it is.
    AsIs,
    /// Without its bytes, which are the content at its `location`.
    WithoutBytes,
    /// Saved to a new file, and passed as that file.
    Saved,
}

/// How `item` is passed: `bytes_at_location` tells whether its bytes are the
/// content at its `location`, and `save` whether the sender saves content to
/// a file. An item without bytes, or with the media type `text/uri-list`, is
/// passed as it is: the latter is not saved. An item that keeps its bytes is
/// passed as it is, and the profile decides whether it can be.
pub fn passing<D, H>(item: &Content<D, H>, bytes_at_location: bool, save: bool) -> Passing {
    if item.bytes().is_none() || item.media_type().essence() == "text/uri-list" {
        Passing::AsIs
    } else if bytes_at_location && item.location().is_some() {
        Passing::WithoutBytes
    } else if save {
        Passing::Saved
    } else {
        Passing::AsIs
    }
}

/// Whether a saved file may have this name: it MUST NOT start with `.`.
pub fn is_valid_saved_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.')
}

impl<D, H> Content<D, H> {
    /// The item without its bytes, when it has a `location`; otherwise the
    /// item as it is.
    pub fn without_bytes(self) -> Self {
        if self.location().is_none() {
            return self;
        }
        Content {
            bytes: None,
            ..self
        }
    }

    /// The item that replaces this one once its bytes are saved to the file
    /// at `location`: the same `media_type` and `filename`, without bytes.
    pub fn saved_at(self, location: Location) -> Self {
        Content {
            location: Some(location),
            bytes: None,
            ..self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content::Bytes;
    use crate::media::MediaType;

    type C = Content<(), u32>;

    fn mt(s: &str) -> MediaType {
        MediaType::parse(s).unwrap()
    }
    fn loc() -> Location {
        Location::new("file:///home/u/a.png").unwrap()
    }

    #[test]
    fn what_is_saved() {
        let at = C::handle(mt("image/png"), 0).unwrap();
        assert_eq!(passing(&at, false, true), Passing::Saved);
        assert_eq!(passing(&at, false, false), Passing::AsIs);
        // Bytes that are the content at `location` are dropped, with or
        // without saving; without `location` there is nothing to drop.
        let file = C::new(mt("image/png"), Some(loc()), Some(Bytes::Handle(0))).unwrap();
        assert_eq!(passing(&file, true, false), Passing::WithoutBytes);
        assert_eq!(passing(&file, true, true), Passing::WithoutBytes);
        assert_eq!(passing(&at, true, true), Passing::Saved);
        // Edited bytes of a file are saved.
        assert_eq!(passing(&file, false, true), Passing::Saved);
        // Nothing to save, and a list of links is never saved.
        let bare = C::new(mt("image/png"), Some(loc()), None).unwrap();
        assert_eq!(passing(&bare, false, true), Passing::AsIs);
        let links = C::text(mt("text/uri-list"), "https://a/").unwrap();
        assert_eq!(passing(&links, false, true), Passing::AsIs);
    }

    #[test]
    fn replaced_items() {
        let file = C::new(mt("image/png"), Some(loc()), Some(Bytes::Handle(0))).unwrap();
        let bare = file.without_bytes();
        assert!(bare.bytes().is_none());
        assert_eq!(bare.location(), Some(&loc()));
        let lone = C::handle(mt("image/png"), 1).unwrap().without_bytes();
        assert!(lone.bytes().is_some());

        let f = crate::content::Filename::new("a.png").unwrap();
        let saved = C::data(mt("image/png"), ())
            .unwrap()
            .with_filename(f.clone())
            .saved_at(loc());
        assert_eq!(saved.media_type(), &mt("image/png"));
        assert_eq!(saved.filename(), Some(&f));
        assert_eq!(saved.location(), Some(&loc()));
        assert!(saved.bytes().is_none());
    }

    #[test]
    fn saved_names() {
        assert!(is_valid_saved_name("a.png"));
        assert!(!is_valid_saved_name(".bash_profile"));
        assert!(!is_valid_saved_name(""));
    }
}
