//! Manifest (core, "Manifest") and the sender rule on offering receivers.

use crate::content::Content;
use crate::media::{MediaRange, TypeHierarchy};

/// Why a manifest field is invalid.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ManifestError {
    #[error("`id` must not be empty and must not contain `/`")]
    Id,
    #[error("invalid entry in `accepts`: {0}")]
    Accepts(#[from] crate::media::MediaError),
}

/// Native identifier of a program. Its syntax beyond this is set by the profile.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProgramId(String);

impl ProgramId {
    pub fn new(s: impl Into<String>) -> Result<Self, ManifestError> {
        let s = s.into();
        if s.is_empty() || s.contains('/') {
            return Err(ManifestError::Id);
        }
        Ok(Self(s))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What a program declares about itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub id: ProgramId,
    pub name: Option<String>,
    /// Absent and empty are the same: the program accepts no content.
    pub accepts: Vec<MediaRange>,
}

impl Manifest {
    /// The name a sender displays: the native one, then `name`, then `id`.
    pub fn display_name<'a>(&'a self, native: Option<&'a str>) -> &'a str {
        native.or(self.name.as_deref()).unwrap_or(self.id.as_str())
    }

    /// Whether some entry of `accepts` matches the content item.
    pub fn accepts_content<D, H>(
        &self,
        content: &Content<D, H>,
        hierarchy: &dyn TypeHierarchy,
    ) -> bool {
        crate::media::any_matches(&self.accepts, content.media_type(), hierarchy)
    }

    /// Whether a sender that offers receivers to choose from may offer this
    /// program for these items: it MUST NOT unless every item matches an
    /// entry of `accepts`.
    pub fn may_be_offered<D, H>(
        &self,
        content: &[Content<D, H>],
        hierarchy: &dyn TypeHierarchy,
    ) -> bool {
        crate::offer::accepts_all(&self.accepts, content, hierarchy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{MediaType, NoHierarchy};

    type C = Content<(), ()>;

    fn manifest(accepts: &[&str]) -> Manifest {
        Manifest {
            id: ProgramId::new("org.example.Viewer").unwrap(),
            name: Some("Viewer".into()),
            accepts: accepts
                .iter()
                .map(|s| MediaRange::parse(s).unwrap())
                .collect(),
        }
    }
    fn text(mt: &str) -> C {
        C::text(MediaType::parse(mt).unwrap(), "x").unwrap()
    }

    #[test]
    fn ids() {
        assert!(ProgramId::new("").is_err());
        assert!(ProgramId::new("a/b").is_err());
        assert!(ProgramId::new("org.gnome.Nautilus").is_ok());
    }

    #[test]
    fn display_name_order() {
        let m = manifest(&[]);
        assert_eq!(m.display_name(Some("Native")), "Native");
        assert_eq!(m.display_name(None), "Viewer");
        let m = Manifest { name: None, ..m };
        assert_eq!(m.display_name(None), "org.example.Viewer");
    }

    #[test]
    fn offered_when_every_item_matches() {
        let m = manifest(&["text/*"]);
        assert!(m.may_be_offered(&[text("text/plain"), text("text/markdown")], &NoHierarchy));
        assert!(!m.may_be_offered(
            &[text("application/json"), text("text/markdown")],
            &NoHierarchy
        ));
        assert!(!m.may_be_offered(&[text("application/json")], &NoHierarchy));
        assert!(!manifest(&[]).may_be_offered(&[text("text/plain")], &NoHierarchy));
    }
}
