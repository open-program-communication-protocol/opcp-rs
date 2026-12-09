//! The desktop profile on Linux.

mod dbus;
mod dirs;
mod entry;
mod env;
mod exec;
mod guard;
mod identity;
mod instance;
mod keyfile;
mod launch;
mod manifest;
mod mime;
mod offer;
mod parent;
mod program;
mod save;

use std::io;
use std::os::fd::OwnedFd;
use std::sync::OnceLock;
use std::time::Duration;

use bytes::Bytes;
use opcp_core::{
    Activation, Call, Content, Deliver, Described, Destination, Manifest, Object, Opened, Outcome,
    Platform, ProgramId, Reached, SendError, Target, resolve,
};
use opcp_http_unix::{Channel, ClientError};

pub use entry::DesktopEntry;
pub use env::Env;
pub use identity::{Caller, Confinement, Peer, Via};
pub use instance::{
    Instance, InstanceEntry, PARENT_VAR, UnlistedEndpoint, clear_parent, is_instance_id,
};
pub use manifest::parse as parse_manifest;
pub use mime::SharedMimeInfo;
pub use offer::{Offer, OfferOptions, ReceiverKind};
pub use parent::Parent;
pub use program::is_valid as is_valid_program_id;
pub use save::{SaveDir, download_dir, file_uri, media_type_of};

/// The desktop profile, for a sender and for publishing.
#[derive(Debug)]
pub struct Desktop {
    env: Env,
    /// How long a sender waits for an instance after launching a program
    /// that has a manifest.
    pub launch_wait: Duration,
    /// Most bytes of a file saved to launch a program with it.
    pub save_limit: u64,
    /// How long a sender that offers receivers waits for the targets of each
    /// live instance; the instances are asked at once, so that one does not
    /// delay the others.
    pub targets_wait: Duration,
    mime: OnceLock<SharedMimeInfo>,
}

impl Default for Desktop {
    fn default() -> Self {
        Self::new(Env::from_process())
    }
}

impl Desktop {
    pub fn new(env: Env) -> Self {
        Self {
            env,
            launch_wait: Duration::from_secs(10),
            save_limit: 1 << 30,
            targets_wait: Duration::from_secs(2),
            mime: OnceLock::new(),
        }
    }

    pub fn env(&self) -> &Env {
        &self.env
    }

    /// The type hierarchy of shared-mime-info, read once.
    pub fn hierarchy(&self) -> &SharedMimeInfo {
        self.mime.get_or_init(|| SharedMimeInfo::load(&self.env))
    }

    /// Publishes an instance of `program`: creates the directories it needs,
    /// binds and listens on a temporary entry, and renames it to its
    /// transport address. Must be called within a Tokio runtime.
    pub fn publish(&self, program: &ProgramId) -> io::Result<Instance> {
        if !program::is_valid(program.as_str()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{}: not a program identifier", program.as_str()),
            ));
        }
        // A program with a verified identity publishes only in the
        // directory of that identifier.
        match identity::flatpak_info(&self.env.flatpak_info)? {
            Confinement::Flatpak(Some(own)) if own == *program => {}
            Confinement::Flatpak(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "{}: not the verified identity of this program",
                        program.as_str()
                    ),
                ));
            }
            _ => {}
        }
        let dir = dirs::program(&self.env, program, true)?;
        instance::clean_unlisted(&dir);
        Instance::publish_in(
            &dir,
            program.clone(),
            &mut std::iter::repeat_with(instance::random_id),
            instance::Rename::NoReplace,
            self.env.proc.clone(),
        )
    }

    /// The identity of the peer of a connected socket.
    pub fn identify(&self, socket: std::os::fd::BorrowedFd<'_>) -> io::Result<Peer> {
        identity::identify(&self.env.proc, socket)
    }

    /// The live instances of `program`, in the order in which they started.
    /// Empty when its directories are missing or fail their checks. Unlisted
    /// endpoints are not among them; those of instances that no longer
    /// exist are removed.
    pub fn instances(&self, program: &ProgramId) -> Vec<InstanceEntry> {
        if !program::is_valid(program.as_str()) {
            return Vec::new();
        }
        match dirs::program(&self.env, program, false) {
            Ok(dir) => {
                instance::clean_unlisted(&dir);
                instance::list(&dir)
            }
            Err(_) => Vec::new(),
        }
    }

    /// The instance that `OPCP_PARENT` designates, when its value passes
    /// the checks of the profile.
    pub fn parent(&self) -> Option<Parent> {
        parent::parse(&self.env)
    }

    pub fn manifest(&self, program: &ProgramId) -> Option<Manifest> {
        manifest::find(&self.env, program)
    }

    /// The entry of `program` in the native registry.
    pub fn entry(&self, program: &ProgramId) -> Option<DesktopEntry> {
        DesktopEntry::locate(&self.env, program.as_str())
    }

    /// The name to display: from the native registry, then the manifest,
    /// then the identifier.
    pub fn display_name(&self, program: &ProgramId) -> String {
        let native = self
            .entry(program)
            .and_then(|e| e.name(self.env.locale.as_deref()));
        match self.manifest(program) {
            Some(m) => m.display_name(native.as_deref()).to_owned(),
            None => native.unwrap_or_else(|| program.as_str().to_owned()),
        }
    }

    /// Delivers `request` to `to`, resolving and, with `activation`,
    /// activating it: launching the program and, when asked, saving content
    /// to files to launch it through the native registry. When `to` names
    /// only a program and `OPCP_PARENT` designates an instance of it, that
    /// instance is tried first, through that endpoint.
    pub async fn deliver(
        &self,
        to: &Destination,
        request: Deliver<Bytes, OwnedFd>,
        activation: impl Into<Activation>,
    ) -> Result<Outcome, SendError<ClientError>> {
        if !program::is_valid(to.program.as_str()) {
            return Err(SendError::Unreachable);
        }
        resolve::deliver(self, to, request, activation).await
    }

    /// Describes the instance that `to` resolves to, with the instance and
    /// endpoint reached, resolving as [`Desktop::targets`] does. When the
    /// instance does not implement `describe`, the manifest of the program
    /// applies or, without one, its entry in the native registry
    /// ([`Desktop::entry`]).
    pub async fn describe(
        &self,
        to: &Destination,
        launch: bool,
    ) -> Result<(Reached, Described), SendError<ClientError>> {
        if !program::is_valid(to.program.as_str()) {
            return Err(SendError::Unreachable);
        }
        resolve::describe(self, to, launch).await
    }

    /// Performs a program operation on the instance that `to` resolves to,
    /// resolving as [`Desktop::targets`] does: a program without a manifest
    /// is not launched. Error codes that the program names come as
    /// [`opcp_core::ErrorCode::Program`].
    pub async fn call(
        &self,
        to: &Destination,
        request: Call<Bytes, OwnedFd>,
        launch: bool,
    ) -> Result<(Reached, Object), SendError<ClientError>> {
        if !program::is_valid(to.program.as_str()) {
            return Err(SendError::Unreachable);
        }
        resolve::call(self, to, request, launch).await
    }

    /// Lists the targets of the instance that `to` resolves to, with the
    /// instance and endpoint reached, resolving as [`Desktop::deliver`] does.
    pub async fn targets(
        &self,
        to: &Destination,
        launch: bool,
    ) -> Result<(Reached, Vec<Target>), SendError<ClientError>> {
        if !program::is_valid(to.program.as_str()) {
            return Err(SendError::Unreachable);
        }
        resolve::targets(self, to, launch).await
    }
}

impl Platform<Bytes, OwnedFd> for Desktop {
    type Instance = InstanceEntry;
    type Channel = Channel;
    type Error = ClientError;

    fn named_instance(
        &self,
        program: &ProgramId,
        id: &str,
        endpoint: Option<&str>,
    ) -> Option<InstanceEntry> {
        if !is_instance_id(id) || endpoint.is_some_and(|k| !is_instance_id(k)) {
            return None;
        }
        let dir = dirs::program(&self.env, program, false).ok()?;
        let name = match endpoint {
            Some(key) => format!("{id}.{key}"),
            None => id.to_owned(),
        };
        Some(InstanceEntry {
            id: id.to_owned(),
            endpoint: endpoint.map(String::from),
            path: dir.join(name),
        })
    }

    fn preferred(&self, program: &ProgramId) -> Option<InstanceEntry> {
        let parent = self.parent().filter(|p| p.program == *program)?;
        Some(InstanceEntry {
            id: parent.instance,
            endpoint: Some(parent.key),
            path: parent.path,
        })
    }

    async fn live_instances(&self, program: &ProgramId) -> Vec<InstanceEntry> {
        self.instances(program)
    }

    fn reached(&self, instance: &InstanceEntry) -> Reached {
        Reached {
            instance: instance.id.clone(),
            endpoint: instance.endpoint.clone(),
        }
    }

    async fn open(&self, program: &ProgramId, instance: &InstanceEntry) -> Option<Opened<Channel>> {
        let channel = match Channel::connect(&instance.path).await {
            Ok(c) => c,
            Err(e) => {
                // Its endpoint has ended: the entry may be removed.
                if e.raw_os_error() == Some(libc::ECONNREFUSED) {
                    let _ = std::fs::remove_file(&instance.path);
                }
                return None;
            }
        };
        let (user_known, program) = match identity::identify(&self.env.proc, channel.as_fd()) {
            Ok(peer) => (true, identity::receiver_program(&peer, program)),
            Err(_) => (false, opcp_core::Program::Unknown),
        };
        Some(Opened {
            channel,
            user_known,
            program,
        })
    }

    fn manifest(&self, program: &ProgramId) -> Option<Manifest> {
        Desktop::manifest(self, program)
    }

    async fn launch(&self, program: &ProgramId) -> bool {
        if self.manifest(program).is_none() {
            return false;
        }
        let Some(entry) = self.entry(program) else {
            return false;
        };
        launch::with_manifest(&self.env, &entry).await
    }

    async fn wait_for_instance(
        &self,
        program: &ProgramId,
        exclude: &[InstanceEntry],
    ) -> Option<InstanceEntry> {
        let deadline = tokio::time::Instant::now() + self.launch_wait;
        loop {
            if let Some(i) = self
                .instances(program)
                .into_iter()
                .find(|i| !exclude.contains(i))
            {
                return Some(i);
            }
            if tokio::time::Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn launch_with_content(
        &self,
        program: &ProgramId,
        content: &[Content<Bytes, OwnedFd>],
        save: bool,
    ) -> bool {
        let Some(entry) = self.entry(program) else {
            return false;
        };
        let limit = save.then_some(self.save_limit);
        launch::with_content(&self.env, &entry, content, self.hierarchy(), limit).await
    }

    async fn deliver(
        &self,
        channel: Channel,
        request: Deliver<Bytes, OwnedFd>,
    ) -> Result<(), SendError<ClientError>> {
        channel.deliver(request).await
    }

    async fn targets(&self, channel: Channel) -> Result<Vec<Target>, SendError<ClientError>> {
        channel.targets().await
    }

    /// A manifest whose `id` does not have the syntax of this profile is
    /// invalid: the outcome is unknown.
    async fn describe(&self, channel: Channel) -> Result<Manifest, SendError<ClientError>> {
        let m = channel.describe().await?;
        if !manifest::follows_profile(&m) {
            return Err(SendError::Interrupted(ClientError::MalformedResult(
                "the `id` of the manifest is not a program identifier".into(),
            )));
        }
        Ok(m)
    }

    async fn call(
        &self,
        channel: Channel,
        request: Call<Bytes, OwnedFd>,
    ) -> Result<Object, SendError<ClientError>> {
        channel.call(request).await
    }
}
