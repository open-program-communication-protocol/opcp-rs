//! The `deliver` operation (core, "Operations").

use crate::content::{Bytes, Content};
use crate::error::Error;
use crate::resolve::Reached;
use crate::target::{Target, TargetId};

/// Name of the operation.
pub const DELIVER: &str = "deliver";

/// Arguments of `deliver`: one or more content items, in the sender's order,
/// and optionally the target of the destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deliver<D, H> {
    content: Vec<Content<D, H>>,
    target: Option<TargetId>,
}

/// `deliver` needs at least one content item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("`deliver` needs one or more content items")]
pub struct NoContent;

impl<D, H> Deliver<D, H> {
    pub fn new(content: Vec<Content<D, H>>) -> Result<Self, NoContent> {
        if content.is_empty() {
            return Err(NoContent);
        }
        Ok(Self {
            content,
            target: None,
        })
    }
    pub fn content(&self) -> &[Content<D, H>] {
        &self.content
    }
    /// The target of the destination. Without it, the content is delivered
    /// to the instance, which decides where it goes.
    pub fn target(&self) -> Option<&TargetId> {
        self.target.as_ref()
    }
    /// Sets the target. A sender MUST NOT send it to an instance that has
    /// not listed it in a `targets` result, obtained by any party;
    /// [`crate::resolve::deliver`] sets it from the destination.
    pub fn with_target(mut self, target: Option<TargetId>) -> Self {
        self.target = target;
        self
    }
    /// The target among those that the receiver exposes to the sender
    /// through the endpoint of the channel: `None` without `target`, and
    /// `not_found` when the receiver has no such target.
    pub fn target_in<'a>(&self, exposed: &'a [Target]) -> Result<Option<&'a Target>, Error> {
        self.target
            .as_ref()
            .map(|id| crate::target::find(exposed, id))
            .transpose()
    }
    pub fn into_content(self) -> Vec<Content<D, H>> {
        self.content
    }
}

/// Two content items refer to the same handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("two content items must not refer to the same handle")]
pub struct SharedHandle;

impl<D, H: Ord> Deliver<D, H> {
    /// Checks that no two items refer to the same handle. Where handles are
    /// owned files this holds by construction; where they are references,
    /// such as indices on the wire, it has to be checked.
    pub fn check_handles(&self) -> Result<(), SharedHandle> {
        let mut seen = std::collections::BTreeSet::new();
        for c in &self.content {
            if let Some(Bytes::Handle(h)) = c.bytes() {
                if !seen.insert(h) {
                    return Err(SharedHandle);
                }
            }
        }
        Ok(())
    }
}

/// What the sender gets from `deliver` when it does not fail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The receiver answered with success: it has taken the content. With
    /// the instance, and the endpoint, that took it.
    Delivered(Reached),
    /// The program was launched through the native registry with the
    /// content, without confirmation that it took it. Reported by the sender
    /// itself; it does not travel over the transport.
    Launched,
}

/// What the sender gets from `deliver` when it does not succeed.
#[derive(Debug, thiserror::Error)]
pub enum SendError<T> {
    /// No instance of the program was reached and the program was not
    /// launched with the content. Reported by the sender itself; it does not
    /// travel over the transport.
    #[error("unreachable")]
    Unreachable,
    /// The destination names a target without naming its instance. Nothing
    /// was sent.
    #[error("a destination that names a target must name its instance")]
    TargetWithoutInstance,
    /// The receiver answered with an error.
    #[error("{0}")]
    Rejected(Error),
    /// The request cannot be carried by the transport; nothing was sent.
    #[error("not sent: {0}")]
    Unsendable(T),
    /// The channel ended or failed before the response: the outcome is
    /// unknown. The receiver may have taken the content, and a sender that
    /// retries may deliver it twice.
    #[error("outcome unknown: {0}")]
    Interrupted(T),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::MediaType;

    #[test]
    fn handles_are_not_shared() {
        let mt = || MediaType::parse("text/plain").unwrap();
        let item = |h| Content::<(), u32>::handle(mt(), h).unwrap();
        let text = Content::text(mt(), "x").unwrap();
        let ok = Deliver::new(vec![item(0), text.clone(), item(1)]).unwrap();
        assert_eq!(ok.check_handles(), Ok(()));
        let shared = Deliver::new(vec![item(1), text, item(1)]).unwrap();
        assert_eq!(shared.check_handles(), Err(SharedHandle));
    }

    #[test]
    fn target_is_found_or_not_found() {
        let mt = || MediaType::parse("text/plain").unwrap();
        let d = Deliver::new(vec![Content::<(), ()>::text(mt(), "x").unwrap()]).unwrap();
        let exposed = [Target::new(TargetId::new("p1").unwrap(), "Panel", vec![])];
        assert_eq!(d.target_in(&exposed), Ok(None));
        let d = d.with_target(Some(TargetId::new("p1").unwrap()));
        assert_eq!(d.target_in(&exposed).unwrap().unwrap().name, "Panel");
        let d = d.with_target(Some(TargetId::new("p2").unwrap()));
        assert_eq!(
            d.target_in(&exposed).unwrap_err().code,
            crate::error::ErrorCode::NotFound
        );
        assert_eq!(
            d.target_in(&[]).unwrap_err().code,
            crate::error::ErrorCode::NotFound
        );
    }
}
