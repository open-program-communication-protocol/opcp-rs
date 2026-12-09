//! What this profile adds to every receiver that an instance serves: the
//! default permissions of the core, the answers of the user kept for each
//! sender and operation, and the `id` of the manifest that `describe`
//! gives.

use std::os::fd::OwnedFd;
use std::sync::Arc;

use bytes::Bytes;
use opcp_core::permission::default_decision;
use opcp_core::{
    Admission, Answers, Call, Decision, Deliver, Error, Manifest, Object, Op, ProgramId, Receiver,
    Target,
};

use super::identity::Caller;

/// A receiver served by an instance of `program`.
#[derive(Debug)]
pub(crate) struct Guarded<R> {
    pub inner: Arc<R>,
    pub program: ProgramId,
    /// Shared by the endpoints of the instance.
    pub answers: Arc<Answers>,
}

impl<R> Receiver<Caller, Bytes, OwnedFd> for Guarded<R>
where
    R: Receiver<Caller, Bytes, OwnedFd>,
{
    fn implements(&self, peer: &Caller, op: &Op<'_>) -> bool {
        self.inner.implements(peer, op)
    }

    fn admit(&self, peer: &Caller, request: &Admission<'_>) -> Result<(), Error> {
        self.inner.admit(peer, request)
    }

    /// The default of the core for this sender, or the decision of the
    /// receiver when it is stricter. A sender is of the same user and not
    /// confined when its process could be read and is not in Flatpak.
    fn permission(&self, peer: &Caller, op: &Op<'_>) -> Decision {
        default_decision(peer.peer.same_user_unconfined(), op).and(self.inner.permission(peer, op))
    }

    /// Asks through the receiver, once for each sender and operation: the
    /// answer is kept while the instance runs. A sender whose program and
    /// executable are unknown is asked every time.
    async fn ask(&self, peer: &Caller, op: &Op<'_>) -> bool {
        let key = peer.peer.answer_key();
        if let Some(answer) = key.as_deref().and_then(|k| self.answers.get(k, op)) {
            return answer;
        }
        let answer = self.inner.ask(peer, op).await;
        if let Some(k) = key {
            self.answers.keep(&k, op, answer);
        }
        answer
    }

    /// The manifest of the instance, whose `id` is its program.
    async fn describe(&self, peer: &Caller) -> Result<Manifest, Error> {
        let m = self.inner.describe(peer).await?;
        if m.id != self.program {
            return Err(Error::failed("the manifest is not the one of this program"));
        }
        Ok(m)
    }

    async fn targets(&self, peer: &Caller) -> Result<Vec<Target>, Error> {
        self.inner.targets(peer).await
    }

    async fn deliver(&self, peer: &Caller, request: Deliver<Bytes, OwnedFd>) -> Result<(), Error> {
        self.inner.deliver(peer, request).await
    }

    async fn call(&self, peer: &Caller, request: Call<Bytes, OwnedFd>) -> Result<Object, Error> {
        self.inner.call(peer, request).await
    }
}
