//! Targets (core, "Targets") and the `targets` operation.

use crate::content::Content;
use crate::error::Error;
use crate::media::{MediaRange, TypeHierarchy};

/// Name of the operation.
pub const TARGETS: &str = "targets";

/// Why a target, or a list of targets, is invalid.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TargetError {
    #[error("the `id` of a target must not be empty")]
    EmptyId,
    #[error("two targets have the identifier {0:?}")]
    Duplicate(String),
}

/// Identifier of a target in its instance: chosen by the instance, not
/// empty, and opaque to the sender.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TargetId(String);

impl TargetId {
    pub fn new(s: impl Into<String>) -> Result<Self, TargetError> {
        let s = s.into();
        if s.is_empty() {
            return Err(TargetError::EmptyId);
        }
        Ok(Self(s))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A part of an instance that can be named as a destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub id: TargetId,
    /// Name to display. Untrusted text.
    pub name: String,
    /// Absent and empty are the same: the target accepts no content.
    pub accepts: Vec<MediaRange>,
}

impl Target {
    pub fn new(id: TargetId, name: impl Into<String>, accepts: Vec<MediaRange>) -> Self {
        Self {
            id,
            name: name.into(),
            accepts,
        }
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
    /// target for these items: it MUST NOT unless every item matches an
    /// entry of `accepts`.
    pub fn may_be_offered<D, H>(
        &self,
        content: &[Content<D, H>],
        hierarchy: &dyn TypeHierarchy,
    ) -> bool {
        crate::offer::accepts_all(&self.accepts, content, hierarchy)
    }
}

/// Checks that the identifiers of a `targets` result are distinct.
pub fn check_distinct(targets: &[Target]) -> Result<(), TargetError> {
    let mut seen = std::collections::BTreeSet::new();
    for t in targets {
        if !seen.insert(&t.id) {
            return Err(TargetError::Duplicate(t.id.as_str().to_owned()));
        }
    }
    Ok(())
}

/// The target named by `id` among those that the receiver exposes to the
/// sender through the endpoint of the channel, or `not_found`.
pub fn find<'a>(exposed: &'a [Target], id: &TargetId) -> Result<&'a Target, Error> {
    exposed
        .iter()
        .find(|t| t.id == *id)
        .ok_or_else(|| Error::not_found(format!("no target {:?}", id.as_str())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;
    use crate::media::{MediaType, NoHierarchy};

    fn t(id: &str, accepts: &[&str]) -> Target {
        Target::new(
            TargetId::new(id).unwrap(),
            id.to_uppercase(),
            accepts
                .iter()
                .map(|r| MediaRange::parse(r).unwrap())
                .collect(),
        )
    }

    #[test]
    fn ids_are_not_empty() {
        assert_eq!(TargetId::new(""), Err(TargetError::EmptyId));
        assert_eq!(TargetId::new(" ").unwrap().as_str(), " ");
    }

    #[test]
    fn ids_are_distinct() {
        assert!(check_distinct(&[t("a", &[]), t("b", &[])]).is_ok());
        assert_eq!(
            check_distinct(&[t("a", &[]), t("b", &[]), t("a", &["*/*"])]),
            Err(TargetError::Duplicate("a".into()))
        );
    }

    #[test]
    fn unknown_target_is_not_found() {
        let exposed = [t("a", &[]), t("b", &[])];
        assert_eq!(
            find(&exposed, &TargetId::new("b").unwrap()).unwrap().name,
            "B"
        );
        let e = find(&exposed, &TargetId::new("c").unwrap()).unwrap_err();
        assert_eq!(e.code, ErrorCode::NotFound);
    }

    #[test]
    fn accepts_like_the_manifest() {
        let text = |mt: &str| Content::<(), ()>::text(MediaType::parse(mt).unwrap(), "x").unwrap();
        let panel = t("p", &["text/*"]);
        assert!(panel.may_be_offered(&[text("text/plain"), text("text/markdown")], &NoHierarchy));
        assert!(!panel.may_be_offered(
            &[text("application/json"), text("text/markdown")],
            &NoHierarchy
        ));
        assert!(!panel.may_be_offered(&[text("application/json")], &NoHierarchy));
        // Absent or empty `accepts`: no content.
        assert!(!t("q", &[]).may_be_offered(&[text("text/plain")], &NoHierarchy));
    }
}
