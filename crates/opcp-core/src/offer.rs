//! Offering receivers (core, "Offering receivers").
//!
//! A sender that offers receivers to choose from finds them among the
//! programs that have a manifest, the programs in the native registry, the
//! programs that have live instances and the targets of live instances. The
//! profile enumerates them; the rules on which of them may be offered are
//! here.

use crate::content::Content;
use crate::media::{MediaRange, TypeHierarchy, any_matches};

/// Whether every content item matches one of `ranges`: a sender MUST NOT
/// offer a program or a target otherwise.
pub fn accepts_all<D, H>(
    ranges: &[MediaRange],
    content: &[Content<D, H>],
    hierarchy: &dyn TypeHierarchy,
) -> bool {
    !content.is_empty()
        && content
            .iter()
            .all(|c| any_matches(ranges, c.media_type(), hierarchy))
}

/// The media ranges of a program: the `accepts` of its manifest or, when it
/// has no manifest, those that its entry in the native registry declares. A
/// program with neither has none.
pub fn program_ranges<'a>(
    manifest: Option<&'a [MediaRange]>,
    registry: Option<&'a [MediaRange]>,
) -> &'a [MediaRange] {
    manifest.or(registry).unwrap_or(&[])
}

/// How the content of a program without a manifest can be passed to it
/// through the native registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Passable {
    /// Every item can be passed as it is, or without its bytes when they are
    /// the content at its `location`.
    Directly,
    /// Some item can be passed only after saving it to a file.
    AfterSaving,
    /// Some item cannot be passed.
    No,
}

/// How the content would reach a receiver that is offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// Over OPCP: to a live instance, or to the instance that the program
    /// publishes once launched because it has a manifest.
    Opcp,
    /// Launching the program through the native registry with the content.
    Launch,
    /// Launching the program through the native registry after saving some
    /// item to a file.
    LaunchAfterSaving,
}

/// Whether a program whose media ranges match every item may be offered,
/// and how the content would reach it. A program that has no manifest and
/// no live instances is offered only when every item can be passed to it
/// through the native registry, directly or after saving it to a file.
pub fn route(has_manifest: bool, live: bool, passable: Passable) -> Option<Route> {
    if has_manifest || live {
        return Some(Route::Opcp);
    }
    match passable {
        Passable::Directly => Some(Route::Launch),
        Passable::AfterSaving => Some(Route::LaunchAfterSaving),
        Passable::No => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{MediaType, NoHierarchy};

    type C = Content<(), ()>;

    fn text(mt: &str) -> C {
        C::text(MediaType::parse(mt).unwrap(), "x").unwrap()
    }
    fn ranges(r: &[&str]) -> Vec<MediaRange> {
        r.iter().map(|s| MediaRange::parse(s).unwrap()).collect()
    }

    #[test]
    fn every_item_must_match() {
        let r = ranges(&["text/*", "image/png"]);
        assert!(accepts_all(
            &r,
            &[text("text/markdown"), text("image/png")],
            &NoHierarchy
        ));
        assert!(!accepts_all(
            &r,
            &[text("text/markdown"), text("application/json")],
            &NoHierarchy
        ));
        assert!(!accepts_all(&[], &[text("text/plain")], &NoHierarchy));
        assert!(!accepts_all::<(), ()>(&r, &[], &NoHierarchy));
    }

    #[test]
    fn manifest_ranges_before_registry() {
        let m = ranges(&["text/plain"]);
        let n = ranges(&["image/*"]);
        assert_eq!(program_ranges(Some(&m), Some(&n)), &m[..]);
        // An empty `accepts` is still the manifest's: no content.
        assert!(program_ranges(Some(&[]), Some(&n)).is_empty());
        assert_eq!(program_ranges(None, Some(&n)), &n[..]);
        assert!(program_ranges(None, None).is_empty());
    }

    #[test]
    fn routes() {
        use Passable::*;
        for p in [Directly, AfterSaving, No] {
            assert_eq!(route(true, false, p), Some(Route::Opcp));
            assert_eq!(route(false, true, p), Some(Route::Opcp));
        }
        assert_eq!(route(false, false, Directly), Some(Route::Launch));
        assert_eq!(
            route(false, false, AfterSaving),
            Some(Route::LaunchAfterSaving)
        );
        assert_eq!(route(false, false, No), None);
    }
}
