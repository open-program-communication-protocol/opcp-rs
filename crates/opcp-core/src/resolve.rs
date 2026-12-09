//! Resolution and activation (core, "Resolution and activation").
//!
//! The sender resolves a destination to a channel with an instance of its
//! program. The algorithm is here, pure; what it needs from the platform
//! (instances, unlisted endpoints, channels, identity, manifests, launching)
//! is the [`Platform`] port, which each profile implements.

use std::future::Future;

use crate::call::{Call, Object};
use crate::content::Content;
use crate::deliver::{Deliver, Outcome, SendError};
use crate::error::ErrorCode;
use crate::identity::Program;
use crate::manifest::{Manifest, ProgramId};
use crate::target::{Target, TargetId};

/// A program and, optionally, one of its instances, one of the targets of
/// that instance, and the unlisted endpoint of that instance through which
/// it is named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Destination {
    pub program: ProgramId,
    /// The identifier of an instance, as the profile defines it.
    pub instance: Option<String>,
    /// The unlisted endpoint of the instance through which it is named, as
    /// the profile identifies it. Only with `instance`.
    pub endpoint: Option<String>,
    /// A target of the instance. Only with `instance`: a destination that
    /// names a target names its instance.
    pub target: Option<TargetId>,
}

impl Destination {
    pub fn program(program: ProgramId) -> Self {
        Self {
            program,
            instance: None,
            endpoint: None,
            target: None,
        }
    }
    pub fn instance(program: ProgramId, instance: impl Into<String>) -> Self {
        Self {
            instance: Some(instance.into()),
            ..Self::program(program)
        }
    }
    /// Names the instance through one of its unlisted endpoints.
    pub fn through(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = Some(endpoint.into());
        self
    }
    pub fn with_target(mut self, target: TargetId) -> Self {
        self.target = Some(target);
        self
    }
}

/// What the sender may do in step 3 of resolution, when the program has no
/// live instance. From a `bool`: whether to launch, without saving.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Activation {
    /// Launch the program.
    pub launch: bool,
    /// When launching a program through the native registry, save content
    /// to a file to pass it ("Saving content to a file"). Never by default.
    pub save: bool,
}

impl Activation {
    /// Launch, saving content to a file when needed.
    pub fn saving() -> Self {
        Self {
            launch: true,
            save: true,
        }
    }
}

impl From<bool> for Activation {
    fn from(launch: bool) -> Self {
        Self {
            launch,
            save: false,
        }
    }
}

/// The instance, and the endpoint, with which the sender opened the
/// channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reached {
    pub instance: String,
    /// The unlisted endpoint, when the channel was opened through one.
    pub endpoint: Option<String>,
}

impl Reached {
    /// A destination that names this instance through the same endpoint,
    /// as a sender SHOULD name a target that it obtained through it.
    pub fn destination(&self, program: ProgramId) -> Destination {
        Destination {
            endpoint: self.endpoint.clone(),
            ..Destination::instance(program, self.instance.clone())
        }
    }
}

/// A channel open to an instance, with what the sender learned of the party
/// that listens on it.
#[derive(Debug)]
pub struct Opened<C> {
    pub channel: C,
    /// Whether the sender obtained the user of the receiver.
    pub user_known: bool,
    /// The program that the profile determines from the identity of the
    /// receiver.
    pub program: Program,
}

/// What resolution and activation need from a profile and its base binding.
pub trait Platform<D, H>: Sync {
    /// An endpoint of a live instance: what the sender needs to open a
    /// channel to it.
    type Instance: Clone + PartialEq + Send + Sync;
    /// An open channel, on which one request is made.
    type Channel: Send;
    /// How the transport fails.
    type Error: Send;

    /// The instance with this identifier, through the unlisted endpoint
    /// `endpoint` when given, if the identifiers are valid. Whether it is
    /// live is learned by opening a channel to it.
    fn named_instance(
        &self,
        program: &ProgramId,
        id: &str,
        endpoint: Option<&str>,
    ) -> Option<Self::Instance>;

    /// An instance that the profile prefers over the order of start when a
    /// destination names only the program. Tried first; when opening a
    /// channel to it fails, resolution goes on with the live instances.
    fn preferred(&self, _program: &ProgramId) -> Option<Self::Instance> {
        None
    }

    /// The live instances of the program, in the order the sender prefers:
    /// by default, the order in which they started.
    fn live_instances(
        &self,
        program: &ProgramId,
    ) -> impl Future<Output = Vec<Self::Instance>> + Send;

    /// The instance identifier and unlisted endpoint of an instance.
    fn reached(&self, instance: &Self::Instance) -> Reached;

    /// Opens a channel to an instance and obtains the identity of the party
    /// that listens on it. `None` when opening the channel fails.
    fn open(
        &self,
        program: &ProgramId,
        instance: &Self::Instance,
    ) -> impl Future<Output = Option<Opened<Self::Channel>>> + Send;

    /// Whether two identifiers name the same program, as the profile compares
    /// them.
    fn same_program(&self, a: &ProgramId, b: &ProgramId) -> bool {
        a == b
    }

    /// The manifest of the program, when it has one.
    fn manifest(&self, program: &ProgramId) -> Option<Manifest>;

    /// Whether the program has a manifest.
    fn has_manifest(&self, program: &ProgramId) -> bool {
        self.manifest(program).is_some()
    }

    /// Launches a program that has a manifest so that it publishes. Whether
    /// the launch started.
    fn launch(&self, program: &ProgramId) -> impl Future<Output = bool> + Send;

    /// Waits, for as long as the platform chooses, for a live instance of the
    /// program other than those in `exclude`.
    fn wait_for_instance(
        &self,
        program: &ProgramId,
        exclude: &[Self::Instance],
    ) -> impl Future<Output = Option<Self::Instance>> + Send;

    /// Launches a program without a manifest through the native registry
    /// with the content, directly or, with `save`, after saving items to
    /// files. `false` when some content item cannot be passed that way, or
    /// the launch fails, even after passing part of it.
    fn launch_with_content(
        &self,
        program: &ProgramId,
        content: &[Content<D, H>],
        save: bool,
    ) -> impl Future<Output = bool> + Send;

    /// Makes `deliver` on an open channel.
    fn deliver(
        &self,
        channel: Self::Channel,
        request: Deliver<D, H>,
    ) -> impl Future<Output = Result<(), SendError<Self::Error>>> + Send;

    /// Makes `targets` on an open channel.
    fn targets(
        &self,
        channel: Self::Channel,
    ) -> impl Future<Output = Result<Vec<Target>, SendError<Self::Error>>> + Send;

    /// Makes `describe` on an open channel. A result that is not a valid
    /// manifest leaves the outcome unknown.
    fn describe(
        &self,
        channel: Self::Channel,
    ) -> impl Future<Output = Result<Manifest, SendError<Self::Error>>> + Send;

    /// Makes `call` on an open channel. The result has no fields at its top
    /// level that start with `_`; a result that does not meet the
    /// requirements leaves the outcome unknown.
    fn call(
        &self,
        channel: Self::Channel,
        request: Call<D, H>,
    ) -> impl Future<Output = Result<Object, SendError<Self::Error>>> + Send;
}

/// What `describe` gave for a destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Described {
    /// The manifest of the instance reached.
    Instance(Manifest),
    /// The instance answered `unsupported`: the manifest of the program,
    /// or `None` when it has none and the sender uses its entry in the
    /// native registry.
    Program(Option<Manifest>),
}

/// Opens a channel and keeps it only when the receiver is the program of the
/// destination; otherwise the channel is closed without sending the request.
async fn open_checked<D, H, P: Platform<D, H>>(
    platform: &P,
    program: &ProgramId,
    instance: &P::Instance,
) -> Option<P::Channel> {
    let opened = platform.open(program, instance).await?;
    match &opened.program {
        Program::Known(p) if opened.user_known && platform.same_program(p, program) => {
            Some(opened.channel)
        }
        _ => None,
    }
}

/// What steps 1 and 2 of resolution found.
enum Found<I, C> {
    Open(I, C),
    /// The destination names an instance, and opening a channel to it
    /// failed.
    NamedFailed,
    /// No live instance could be opened; these were tried and are not live.
    NoneLive(Vec<I>),
}

async fn find<D, H, P: Platform<D, H>>(
    platform: &P,
    to: &Destination,
) -> Found<P::Instance, P::Channel> {
    let program = &to.program;

    // 1. A named instance, through its unlisted endpoint if any, or nothing.
    if let Some(id) = &to.instance {
        let named = platform.named_instance(program, id, to.endpoint.as_deref());
        if let Some(i) = named {
            if let Some(c) = open_checked(platform, program, &i).await {
                return Found::Open(i, c);
            }
        }
        return Found::NamedFailed;
    }

    // 2. The instance that the profile prefers, then the live instances in
    //    order; one that fails is not live.
    if let Some(i) = platform.preferred(program) {
        if let Some(c) = open_checked(platform, program, &i).await {
            return Found::Open(i, c);
        }
    }
    let mut not_live = Vec::new();
    loop {
        let next = platform
            .live_instances(program)
            .await
            .into_iter()
            .find(|i| !not_live.contains(i));
        let Some(instance) = next else { break };
        match open_checked(platform, program, &instance).await {
            Some(c) => return Found::Open(instance, c),
            None => not_live.push(instance),
        }
    }
    Found::NoneLive(not_live)
}

/// Step 3: launches a program that has a manifest, waits for an instance
/// and opens a channel to it.
async fn launch_and_open<D, H, P: Platform<D, H>>(
    platform: &P,
    program: &ProgramId,
    not_live: &[P::Instance],
) -> Option<(P::Instance, P::Channel)> {
    if !platform.launch(program).await {
        return None;
    }
    let instance = platform.wait_for_instance(program, not_live).await?;
    let channel = open_checked(platform, program, &instance).await?;
    Some((instance, channel))
}

/// `targets`, treating `unsupported` as no targets.
async fn listed<D, H, P: Platform<D, H>>(
    platform: &P,
    channel: P::Channel,
) -> Result<Vec<Target>, SendError<P::Error>> {
    match platform.targets(channel).await {
        Err(SendError::Rejected(e)) if e.code == ErrorCode::Unsupported => Ok(Vec::new()),
        r => r,
    }
}

/// Makes `deliver` on a channel open to `instance`, with the target of
/// the destination, if any.
async fn deliver_on<D, H, P: Platform<D, H>>(
    platform: &P,
    instance: P::Instance,
    channel: P::Channel,
    request: Deliver<D, H>,
    target: Option<&TargetId>,
) -> Result<Outcome, SendError<P::Error>> {
    let request = request.with_target(target.cloned());
    platform.deliver(channel, request).await?;
    Ok(Outcome::Delivered(platform.reached(&instance)))
}

/// Delivers `request` to `to`, resolving it as the core describes. With
/// `activation.launch`, a program that has no live instance is launched;
/// with `activation.save` too, content is saved to a file when that is what
/// it takes to launch a program through the native registry with it. The
/// target of the request is the one of the destination, which MUST also
/// name the instance; without the instance it is not sent.
pub async fn deliver<D, H, P>(
    platform: &P,
    to: &Destination,
    request: Deliver<D, H>,
    activation: impl Into<Activation>,
) -> Result<Outcome, SendError<P::Error>>
where
    D: Send + Sync,
    H: Send + Sync,
    P: Platform<D, H>,
{
    let program = &to.program;
    if to.target.is_some() && to.instance.is_none() {
        return Err(SendError::TargetWithoutInstance);
    }
    let target = to.target.as_ref();
    let not_live = match find(platform, to).await {
        Found::Open(i, c) => return deliver_on(platform, i, c, request, target).await,
        Found::NamedFailed => return Err(SendError::Unreachable),
        Found::NoneLive(n) => n,
    };

    // 3. Launch, if the sender wants to.
    let activation = activation.into();
    if !activation.launch {
        return Err(SendError::Unreachable);
    }
    if platform.has_manifest(program) {
        match launch_and_open(platform, program, &not_live).await {
            Some((i, c)) => deliver_on(platform, i, c, request, None).await,
            None => Err(SendError::Unreachable),
        }
    } else if platform
        .launch_with_content(program, request.content(), activation.save)
        .await
    {
        Ok(Outcome::Launched)
    } else {
        Err(SendError::Unreachable)
    }
}

/// Opens a channel to the instance that `to` resolves to: a live one or,
/// with `launch`, one of a program that has a manifest, once launched. A
/// program without a manifest is not launched: only `deliver` launches it
/// through the native registry.
async fn reach<D, H, P: Platform<D, H>>(
    platform: &P,
    to: &Destination,
    launch: bool,
) -> Result<(P::Instance, P::Channel), SendError<P::Error>> {
    let program = &to.program;
    match find(platform, to).await {
        Found::Open(i, c) => Ok((i, c)),
        Found::NamedFailed => Err(SendError::Unreachable),
        Found::NoneLive(not_live) => {
            if !(launch && platform.has_manifest(program)) {
                return Err(SendError::Unreachable);
            }
            launch_and_open(platform, program, &not_live)
                .await
                .ok_or(SendError::Unreachable)
        }
    }
}

/// Describes the instance that `to` resolves to, with the instance and
/// endpoint reached; resolution is as for [`targets`]. When the instance
/// answers `unsupported`, the manifest of the program applies or, without
/// one, its entry in the native registry.
pub async fn describe<D, H, P>(
    platform: &P,
    to: &Destination,
    launch: bool,
) -> Result<(Reached, Described), SendError<P::Error>>
where
    P: Platform<D, H>,
{
    let (instance, channel) = reach(platform, to, launch).await?;
    let reached = platform.reached(&instance);
    match platform.describe(channel).await {
        Ok(m) => Ok((reached, Described::Instance(m))),
        Err(SendError::Rejected(e)) if e.code == ErrorCode::Unsupported => {
            Ok((reached, Described::Program(platform.manifest(&to.program))))
        }
        Err(e) => Err(e),
    }
}

/// Performs a program operation on the instance that `to` resolves to, with
/// the instance and endpoint reached; resolution is as for [`targets`]. A
/// target in `to` is not used: `call` names none.
pub async fn call<D, H, P>(
    platform: &P,
    to: &Destination,
    request: Call<D, H>,
    launch: bool,
) -> Result<(Reached, Object), SendError<P::Error>>
where
    D: Send,
    H: Send,
    P: Platform<D, H>,
{
    let (instance, channel) = reach(platform, to, launch).await?;
    let reached = platform.reached(&instance);
    let result = platform.call(channel, request).await?;
    Ok((reached, result))
}

/// Lists the targets of the instance that `to` resolves to, with the
/// instance and endpoint reached. With `launch`, a program that has a
/// manifest and no live instance is launched. An instance that answers
/// `unsupported` has no targets.
pub async fn targets<D, H, P>(
    platform: &P,
    to: &Destination,
    launch: bool,
) -> Result<(Reached, Vec<Target>), SendError<P::Error>>
where
    P: Platform<D, H>,
{
    let (instance, channel) = reach(platform, to, launch).await?;
    let reached = platform.reached(&instance);
    Ok((reached, listed(platform, channel).await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Error;
    use crate::media::MediaType;
    use std::sync::Mutex;
    use std::task::{Context, Poll, Waker};

    /// Runs a future whose every await is ready at once.
    fn run<F: Future>(f: F) -> F::Output {
        let mut f = std::pin::pin!(f);
        match f.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(v) => v,
            Poll::Pending => panic!("the fake platform never waits"),
        }
    }

    /// How a fake endpoint answers when a channel is opened to it.
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Answer {
        Ok,
        Fails,
        NoUser,
        Program(&'static str),
    }

    /// A fake platform. Endpoints are named `<instance>` when listed and
    /// `<instance>.<key>` when unlisted.
    #[derive(Default)]
    struct Fake {
        /// Listed endpoints, in order of start.
        instances: Mutex<Vec<(&'static str, Answer)>>,
        /// Unlisted endpoints.
        unlisted: Vec<(&'static str, Answer)>,
        /// The endpoint that the profile prefers.
        preferred: Option<&'static str>,
        /// What `targets` answers on each endpoint; absent is `unsupported`.
        targets: Vec<(&'static str, Vec<&'static str>)>,
        manifest: bool,
        launches: bool,
        /// Instance that appears once the program is launched.
        after_launch: Option<(&'static str, Answer)>,
        can_pass: bool,
        log: Mutex<Vec<String>>,
    }

    impl Fake {
        fn with(instances: &[(&'static str, Answer)]) -> Self {
            Self {
                instances: Mutex::new(instances.to_vec()),
                launches: true,
                ..Default::default()
            }
        }
        fn log(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }
        fn note(&self, s: String) {
            self.log.lock().unwrap().push(s);
        }
        fn ids(&self) -> Vec<String> {
            self.instances
                .lock()
                .unwrap()
                .iter()
                .map(|(i, _)| i.to_string())
                .collect()
        }
        fn answer(&self, endpoint: &str) -> Option<Answer> {
            let listed = self.instances.lock().unwrap().clone();
            listed
                .iter()
                .chain(&self.unlisted)
                .find(|(n, _)| *n == endpoint)
                .map(|(_, a)| *a)
        }
    }

    const ID: &str = "org.example.App";

    impl Platform<(), ()> for Fake {
        type Instance = String;
        type Channel = String;
        type Error = ();

        fn named_instance(&self, _: &ProgramId, id: &str, key: Option<&str>) -> Option<String> {
            if id.len() != 8 || key.is_some_and(|k| k.len() != 8) {
                return None;
            }
            Some(match key {
                Some(k) => format!("{id}.{k}"),
                None => id.to_owned(),
            })
        }
        fn preferred(&self, _: &ProgramId) -> Option<String> {
            self.preferred.map(String::from)
        }
        async fn live_instances(&self, _: &ProgramId) -> Vec<String> {
            self.ids()
        }
        fn reached(&self, i: &String) -> Reached {
            match i.split_once('.') {
                Some((i, k)) => Reached {
                    instance: i.into(),
                    endpoint: Some(k.into()),
                },
                None => Reached {
                    instance: i.clone(),
                    endpoint: None,
                },
            }
        }
        async fn open(&self, _: &ProgramId, i: &String) -> Option<Opened<String>> {
            self.note(format!("open {i}"));
            let opened = |user_known, p: &str| Opened {
                channel: i.clone(),
                user_known,
                program: Program::Known(ProgramId::new(p).unwrap()),
            };
            match self.answer(i)? {
                Answer::Fails => None,
                Answer::Ok => Some(opened(true, ID)),
                Answer::NoUser => Some(opened(false, ID)),
                Answer::Program(p) => Some(opened(true, p)),
            }
        }
        fn manifest(&self, p: &ProgramId) -> Option<Manifest> {
            self.manifest.then(|| Manifest::new(p.clone()))
        }
        async fn launch(&self, _: &ProgramId) -> bool {
            self.note("launch".into());
            if self.launches {
                if let Some(i) = self.after_launch {
                    self.instances.lock().unwrap().push(i);
                }
            }
            self.launches
        }
        async fn wait_for_instance(&self, _: &ProgramId, exclude: &[String]) -> Option<String> {
            self.ids().into_iter().find(|i| !exclude.contains(i))
        }
        async fn launch_with_content(
            &self,
            _: &ProgramId,
            c: &[Content<(), ()>],
            save: bool,
        ) -> bool {
            let saving = if save { ", saving" } else { "" };
            self.note(format!("launch with {} items{saving}", c.len()));
            self.can_pass
        }
        async fn deliver(&self, ch: String, d: Deliver<(), ()>) -> Result<(), SendError<()>> {
            match d.target() {
                Some(t) => self.note(format!("deliver to {ch} target {}", t.as_str())),
                None => self.note(format!("deliver to {ch}")),
            }
            Ok(())
        }
        async fn targets(&self, ch: String) -> Result<Vec<Target>, SendError<()>> {
            self.note(format!("targets on {ch}"));
            match self.targets.iter().find(|(e, _)| *e == ch) {
                Some((_, ids)) => Ok(ids
                    .iter()
                    .map(|i| Target::new(TargetId::new(*i).unwrap(), *i, vec![]))
                    .collect()),
                None => Err(SendError::Rejected(Error::unsupported("targets"))),
            }
        }
        async fn describe(&self, ch: String) -> Result<Manifest, SendError<()>> {
            self.note(format!("describe on {ch}"));
            if self.targets.iter().any(|(e, _)| *e == ch) {
                let mut m = Manifest::new(program());
                m.name = Some(ch);
                Ok(m)
            } else {
                Err(SendError::Rejected(Error::unsupported("describe")))
            }
        }
        async fn call(&self, ch: String, c: Call<(), ()>) -> Result<Object, SendError<()>> {
            self.note(format!("call {} on {ch}", c.operation()));
            Ok(c.arguments().clone())
        }
    }

    fn request() -> Deliver<(), ()> {
        let mt = MediaType::parse("text/plain").unwrap();
        Deliver::new(vec![Content::text(mt, "x").unwrap()]).unwrap()
    }
    fn program() -> ProgramId {
        ProgramId::new(ID).unwrap()
    }
    fn to(instance: Option<&str>) -> Destination {
        match instance {
            Some(i) => Destination::instance(program(), i),
            None => Destination::program(program()),
        }
    }
    fn go(p: &Fake, instance: Option<&str>, launch: bool) -> Result<Outcome, SendError<()>> {
        run(deliver(p, &to(instance), request(), launch))
    }
    fn unreachable<T>(r: Result<T, SendError<()>>) -> bool {
        matches!(r, Err(SendError::Unreachable))
    }
    fn delivered(instance: &str, endpoint: Option<&str>) -> Outcome {
        Outcome::Delivered(Reached {
            instance: instance.into(),
            endpoint: endpoint.map(String::from),
        })
    }

    #[test]
    fn first_live_instance_that_opens() {
        let p = Fake::with(&[("aaaaaaaa", Answer::Fails), ("bbbbbbbb", Answer::Ok)]);
        assert_eq!(go(&p, None, true).unwrap(), delivered("bbbbbbbb", None));
        assert_eq!(
            p.log(),
            ["open aaaaaaaa", "open bbbbbbbb", "deliver to bbbbbbbb"]
        );
    }

    #[test]
    fn named_instance_does_not_fall_back() {
        let p = Fake::with(&[("aaaaaaaa", Answer::Ok), ("bbbbbbbb", Answer::Fails)]);
        assert_eq!(
            go(&p, Some("aaaaaaaa"), true).unwrap(),
            delivered("aaaaaaaa", None)
        );
        assert!(unreachable(go(&p, Some("bbbbbbbb"), true)));
        assert!(unreachable(go(&p, Some("cccccccc"), true)));
        assert!(unreachable(go(&p, Some("bad"), true)));
        assert!(!p.log().iter().any(|l| l.starts_with("launch")));
    }

    #[test]
    fn named_instance_through_its_unlisted_endpoint() {
        let p = Fake {
            unlisted: vec![("aaaaaaaa.kkkkkkkk", Answer::Ok)],
            ..Fake::with(&[("aaaaaaaa", Answer::Ok)])
        };
        let named = to(Some("aaaaaaaa")).through("kkkkkkkk");
        assert_eq!(
            run(deliver(&p, &named, request(), true)).unwrap(),
            delivered("aaaaaaaa", Some("kkkkkkkk"))
        );
        assert_eq!(
            p.log(),
            ["open aaaaaaaa.kkkkkkkk", "deliver to aaaaaaaa.kkkkkkkk"]
        );
        // When the endpoint fails, the instance is unreachable: no fall back
        // to its listed endpoint.
        let gone = to(Some("aaaaaaaa")).through("gggggggg");
        assert!(unreachable(run(deliver(&p, &gone, request(), true))));
    }

    #[test]
    fn preferred_instance_first_then_order_of_start() {
        let p = Fake {
            unlisted: vec![("bbbbbbbb.kkkkkkkk", Answer::Ok)],
            preferred: Some("bbbbbbbb.kkkkkkkk"),
            ..Fake::with(&[("aaaaaaaa", Answer::Ok), ("bbbbbbbb", Answer::Ok)])
        };
        assert_eq!(
            go(&p, None, true).unwrap(),
            delivered("bbbbbbbb", Some("kkkkkkkk"))
        );
        assert_eq!(
            p.log(),
            ["open bbbbbbbb.kkkkkkkk", "deliver to bbbbbbbb.kkkkkkkk"]
        );
        // A named instance is not replaced by the preferred one.
        assert_eq!(
            go(&p, Some("aaaaaaaa"), true).unwrap(),
            delivered("aaaaaaaa", None)
        );

        // When it fails, or is another program, resolution goes on.
        for answer in [Answer::Fails, Answer::Program("org.example.Other")] {
            let p = Fake {
                unlisted: vec![("bbbbbbbb.kkkkkkkk", answer)],
                preferred: Some("bbbbbbbb.kkkkkkkk"),
                ..Fake::with(&[("aaaaaaaa", Answer::Ok)])
            };
            assert_eq!(go(&p, None, true).unwrap(), delivered("aaaaaaaa", None));
            assert_eq!(
                p.log(),
                [
                    "open bbbbbbbb.kkkkkkkk",
                    "open aaaaaaaa",
                    "deliver to aaaaaaaa"
                ]
            );
        }
    }

    #[test]
    fn receiver_identity_is_checked_before_sending() {
        let p = Fake::with(&[
            ("aaaaaaaa", Answer::Program("org.example.Other")),
            ("bbbbbbbb", Answer::NoUser),
            ("cccccccc", Answer::Ok),
        ]);
        assert_eq!(go(&p, None, false).unwrap(), delivered("cccccccc", None));
        assert_eq!(
            p.log(),
            [
                "open aaaaaaaa",
                "open bbbbbbbb",
                "open cccccccc",
                "deliver to cccccccc"
            ]
        );
        assert!(unreachable(go(&p, Some("aaaaaaaa"), false)));
        assert!(unreachable(go(&p, Some("bbbbbbbb"), false)));
    }

    #[test]
    fn without_launching_nothing_live_is_unreachable() {
        let p = Fake {
            manifest: true,
            ..Fake::with(&[("aaaaaaaa", Answer::Fails)])
        };
        assert!(unreachable(go(&p, None, false)));
        assert_eq!(p.log(), ["open aaaaaaaa"]);
    }

    #[test]
    fn manifest_launch_waits_and_checks() {
        let p = Fake {
            manifest: true,
            after_launch: Some(("dddddddd", Answer::Ok)),
            ..Fake::with(&[("aaaaaaaa", Answer::Fails)])
        };
        assert_eq!(go(&p, None, true).unwrap(), delivered("dddddddd", None));
        assert_eq!(
            p.log(),
            [
                "open aaaaaaaa",
                "launch",
                "open dddddddd",
                "deliver to dddddddd"
            ]
        );

        let impostor = Fake {
            manifest: true,
            after_launch: Some(("dddddddd", Answer::Program("org.example.Other"))),
            ..Fake::with(&[])
        };
        assert!(unreachable(go(&impostor, None, true)));
        assert_eq!(impostor.log(), ["launch", "open dddddddd"]);

        let no_instance = Fake {
            manifest: true,
            ..Fake::with(&[])
        };
        assert!(unreachable(go(&no_instance, None, true)));

        let launch_fails = Fake {
            manifest: true,
            launches: false,
            ..Fake::with(&[])
        };
        assert!(unreachable(go(&launch_fails, None, true)));
        assert_eq!(launch_fails.log(), ["launch"]);
    }

    #[test]
    fn without_manifest_launches_with_content() {
        let p = Fake {
            can_pass: true,
            ..Fake::with(&[])
        };
        assert_eq!(go(&p, None, true).unwrap(), Outcome::Launched);
        assert_eq!(p.log(), ["launch with 1 items"]);
        // Saving is passed on only when asked for.
        let r = run(deliver(&p, &to(None), request(), Activation::saving()));
        assert_eq!(r.unwrap(), Outcome::Launched);
        assert_eq!(p.log()[1], "launch with 1 items, saving");
        let none = Activation {
            launch: false,
            save: true,
        };
        assert!(unreachable(run(deliver(&p, &to(None), request(), none))));
        assert_eq!(p.log().len(), 2);
        let cannot = Fake::with(&[]);
        assert!(unreachable(go(&cannot, None, true)));
    }

    fn panel() -> TargetId {
        TargetId::new("panel").unwrap()
    }

    #[test]
    fn target_goes_to_the_named_instance() {
        let p = Fake {
            unlisted: vec![("aaaaaaaa.kkkkkkkk", Answer::Ok)],
            ..Fake::with(&[("aaaaaaaa", Answer::Ok)])
        };
        let named = to(Some("aaaaaaaa"))
            .through("kkkkkkkk")
            .with_target(panel());
        assert_eq!(
            run(deliver(&p, &named, request(), true)).unwrap(),
            delivered("aaaaaaaa", Some("kkkkkkkk"))
        );
        // No `targets` request before: any earlier result counts.
        assert_eq!(
            p.log(),
            [
                "open aaaaaaaa.kkkkkkkk",
                "deliver to aaaaaaaa.kkkkkkkk target panel"
            ]
        );

        // A target without an instance is never sent.
        let p = Fake::with(&[("aaaaaaaa", Answer::Ok)]);
        let bare = to(None).with_target(panel());
        let r = run(deliver(&p, &bare, request(), true));
        assert!(matches!(r, Err(SendError::TargetWithoutInstance)), "{r:?}");
        assert!(p.log().is_empty());
    }

    #[test]
    fn targets_resolve_like_deliver() {
        let p = Fake {
            unlisted: vec![("bbbbbbbb.kkkkkkkk", Answer::Ok)],
            preferred: Some("bbbbbbbb.kkkkkkkk"),
            targets: vec![
                ("bbbbbbbb.kkkkkkkk", vec!["panel", "chat"]),
                ("aaaaaaaa", vec!["x"]),
            ],
            ..Fake::with(&[("aaaaaaaa", Answer::Ok), ("bbbbbbbb", Answer::Ok)])
        };
        let (reached, list) = run(targets(&p, &to(None), true)).unwrap();
        assert_eq!(
            reached,
            Reached {
                instance: "bbbbbbbb".into(),
                endpoint: Some("kkkkkkkk".into())
            }
        );
        assert_eq!(
            reached.destination(program()),
            to(Some("bbbbbbbb")).through("kkkkkkkk")
        );
        let ids: Vec<_> = list.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["panel", "chat"]);

        let (reached, list) = run(targets(&p, &to(Some("aaaaaaaa")), true)).unwrap();
        assert_eq!(reached.endpoint, None);
        assert_eq!(list.len(), 1);

        // `unsupported` is an empty list.
        let (_, list) = run(targets(&p, &to(Some("bbbbbbbb")), true)).unwrap();
        assert!(list.is_empty());

        // Launched with a manifest; never through the registry.
        let launched = Fake {
            manifest: true,
            after_launch: Some(("dddddddd", Answer::Ok)),
            ..Fake::with(&[])
        };
        let (reached, _) = run(targets(&launched, &to(None), true)).unwrap();
        assert_eq!(reached.instance, "dddddddd");
        let registry = Fake {
            can_pass: true,
            ..Fake::with(&[])
        };
        assert!(unreachable(run(targets(&registry, &to(None), true))));
        assert!(registry.log().is_empty());
        assert!(unreachable(run(targets(&p, &to(Some("cccccccc")), true))));
    }

    #[test]
    fn describe_falls_back_to_the_program() {
        let p = Fake {
            targets: vec![("aaaaaaaa", vec![])],
            ..Fake::with(&[("aaaaaaaa", Answer::Ok), ("bbbbbbbb", Answer::Ok)])
        };
        let (reached, d) = run(describe(&p, &to(None), false)).unwrap();
        assert_eq!(reached.instance, "aaaaaaaa");
        assert!(matches!(d, Described::Instance(m) if m.name.as_deref() == Some("aaaaaaaa")));
        // `unsupported`: the manifest of the program, or none.
        let (_, d) = run(describe(&p, &to(Some("bbbbbbbb")), false)).unwrap();
        assert_eq!(d, Described::Program(None));
        let p = Fake {
            manifest: true,
            ..Fake::with(&[("bbbbbbbb", Answer::Ok)])
        };
        let (_, d) = run(describe(&p, &to(None), false)).unwrap();
        assert_eq!(d, Described::Program(Some(Manifest::new(program()))));
    }

    #[test]
    fn call_resolves_like_targets() {
        let args = || {
            let mut o = Object::new();
            o.insert("x".into(), 1.into());
            Call::new(crate::name::Name::new("zoom").unwrap(), o).unwrap()
        };
        // No live instance and no manifest: not launched.
        let p = Fake::with(&[]);
        assert!(unreachable(run(call(&p, &to(None), args(), true))));
        assert!(p.log().is_empty());
        // With a manifest, launched when asked.
        let p = Fake {
            manifest: true,
            after_launch: Some(("cccccccc", Answer::Ok)),
            ..Fake::with(&[])
        };
        assert!(unreachable(run(call(&p, &to(None), args(), false))));
        let (reached, result) = run(call(&p, &to(None), args(), true)).unwrap();
        assert_eq!(reached.instance, "cccccccc");
        assert_eq!(result.get("x"), Some(&1.into()));
        assert_eq!(
            p.log(),
            ["launch", "open cccccccc", "call zoom on cccccccc"]
        );
        // The identity of the receiver is checked before calling.
        let p = Fake::with(&[("aaaaaaaa", Answer::Program("org.example.Other"))]);
        assert!(unreachable(run(call(&p, &to(None), args(), false))));
        assert_eq!(p.log(), ["open aaaaaaaa"]);
    }
}
