//! The desktop profile on Linux, end to end: publishing, resolution,
//! clean-up, the identity of the receiver, launching and D-Bus activation.
#![cfg(target_os = "linux")]

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use opcp_desktop::core::{Activation, Route};
use opcp_desktop::core::{
    Content, Deliver, Destination, Error, Location, MediaRange, MediaType, Outcome, Program,
    ProgramId, Reached, Receiver, SendError, Target, TargetId,
};
use opcp_desktop::{Caller, Desktop, Env, Limits, OfferOptions, ReceiverKind, Via};

const APP: &str = "org.example.App";

fn id(s: &str) -> ProgramId {
    ProgramId::new(s).unwrap()
}

/// A runtime directory, user and system data directories and a directory
/// for scripts, all fresh.
struct World {
    root: PathBuf,
    env: Env,
}

impl World {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("opcp-dt-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in [
            "rt",
            "home/applications",
            "sys/applications",
            "bin",
            "home/opcp/manifests",
            "sys/mime",
            "user/.config",
        ] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::set_permissions(root.join("rt"), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(root.join("user"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        std::fs::write(
            root.join("sys/mime/globs2"),
            "50:image/png:*.png\n50:text/plain:*.txt\n",
        )
        .unwrap();
        let env = Env {
            runtime_dir: Some(root.join("rt")),
            home: Some(root.join("user")),
            config_home: None,
            data_home: Some(root.join("home")),
            data_dirs: vec![root.join("sys")],
            path: vec![root.join("bin"), "/usr/bin".into(), "/bin".into()],
            locale: None,
            parent: None,
            ..Env::from_process()
        };
        Self { root, env }
    }

    fn desktop(&self) -> Desktop {
        let mut d = Desktop::new(self.env.clone());
        d.launch_wait = Duration::from_millis(500);
        d
    }

    /// A script that appends its arguments, `|`-separated, as one line of
    /// `<name>.log`. It is run by `/bin/sh`: executing a file that another
    /// test thread may still hold open for writing across a `fork()` fails
    /// with `ETXTBSY`.
    fn script(&self, name: &str) -> PathBuf {
        let path = self.root.join("bin").join(name);
        let log = self.root.join(format!("{name}.log"));
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\nline=\nfor a in \"$@\"; do line=\"$line$a|\"; done\nprintf '%s\\n' \"$line\" >> '{}'\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// Waits for `n` lines in the log of a script.
    fn log(&self, name: &str, n: usize) -> Vec<String> {
        let log = self.root.join(format!("{name}.log"));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let lines: Vec<String> = std::fs::read_to_string(&log)
                .unwrap_or_default()
                .lines()
                .map(String::from)
                .collect();
            if lines.len() >= n || Instant::now() > deadline {
                return lines;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn manifest(&self, id: &str, json: &str) {
        std::fs::write(
            self.root
                .join("home/opcp/manifests")
                .join(format!("{id}.json")),
            json,
        )
        .unwrap();
    }

    fn entry(&self, id: &str, body: &str) {
        std::fs::write(
            self.root
                .join("sys/applications")
                .join(format!("{id}.desktop")),
            format!("[Desktop Entry]\nType=Application\nName={id}\n{body}"),
        )
        .unwrap();
    }

    fn program_dir(&self, id: &str) -> PathBuf {
        self.root.join("rt/opcp").join(id)
    }
}

#[derive(Default)]
struct Recorder {
    got: Mutex<Vec<(String, Program, u32)>>,
}

impl Receiver<Caller, Bytes, OwnedFd> for Recorder {
    async fn deliver(
        &self,
        caller: &Caller,
        request: Deliver<Bytes, OwnedFd>,
    ) -> Result<(), Error> {
        let peer = &caller.peer;
        let text = match request.content()[0].bytes() {
            Some(opcp_desktop::core::Bytes::Text(t)) => t.clone(),
            _ => String::new(),
        };
        self.got
            .lock()
            .unwrap()
            .push((text, peer.program.clone(), peer.uid));
        Ok(())
    }
}

fn text(s: &str) -> Deliver<Bytes, OwnedFd> {
    let c = Content::text(MediaType::parse("text/plain").unwrap(), s).unwrap();
    Deliver::new(vec![c]).unwrap()
}

/// Publishes an instance and serves a recorder on it in the background.
fn publish(d: &Desktop, program: &str) -> (Arc<opcp_desktop::Instance>, Arc<Recorder>) {
    let inst = Arc::new(d.publish(&id(program)).unwrap());
    let rec = Arc::new(Recorder::default());
    let (i, r) = (inst.clone(), rec.clone());
    tokio::spawn(async move { i.serve(r, Limits::default()).await });
    (inst, rec)
}

/// A socket entry that nobody listens on: bound, never listening, and
/// closed. A listening socket would be inherited by a process that another
/// test forks before it executes, and could still take a connection.
fn dead_socket(path: &Path) {
    use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
    let fd = rustix::net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC,
        None,
    )
    .unwrap();
    rustix::net::bind(&fd, &SocketAddrUnix::new(path).unwrap()).unwrap();
}

fn unreachable<T>(r: Result<T, SendError<opcp_desktop::ClientError>>) -> bool {
    matches!(r, Err(SendError::Unreachable))
}

fn delivered(r: Result<Outcome, SendError<opcp_desktop::ClientError>>) -> Reached {
    match r {
        Ok(Outcome::Delivered(reached)) => reached,
        other => panic!("not delivered: {other:?}"),
    }
}

#[tokio::test]
async fn publishes_and_delivers_to_the_first_started() {
    let w = World::new("first");
    let d = w.desktop();
    let (first, rec1) = publish(&d, APP);
    tokio::time::sleep(Duration::from_millis(10)).await;
    let (second, rec2) = publish(&d, APP);
    assert_eq!(
        d.instances(&id(APP))
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>(),
        [first.id(), second.id()]
    );
    let to = Destination::program(id(APP));
    let reached = delivered(d.deliver(&to, text("a"), false).await);
    assert_eq!(
        (reached.instance.as_str(), reached.endpoint),
        (first.id(), None)
    );
    let to2 = Destination::instance(id(APP), second.id());
    assert_eq!(
        delivered(d.deliver(&to2, text("b"), false).await).instance,
        second.id()
    );
    let me = rustix::process::getuid().as_raw();
    assert_eq!(
        *rec1.got.lock().unwrap(),
        vec![("a".to_string(), Program::Unknown, me)]
    );
    assert_eq!(rec2.got.lock().unwrap()[0].0, "b");
}

#[tokio::test]
async fn entries_of_ended_instances_are_removed() {
    let w = World::new("ended");
    let d = w.desktop();
    let dir = w.program_dir(APP);
    let (live, rec) = publish(&d, APP);
    // An older socket with nobody listening: ECONNREFUSED.
    let dead = dir.join("aaaaaaaa");
    dead_socket(&dead);
    let old = rustix::fs::Timestamps {
        last_access: rustix::fs::Timespec {
            tv_sec: 1,
            tv_nsec: 0,
        },
        last_modification: rustix::fs::Timespec {
            tv_sec: 1,
            tv_nsec: 0,
        },
    };
    rustix::fs::utimensat(rustix::fs::CWD, &dead, &old, rustix::fs::AtFlags::empty()).unwrap();
    assert_eq!(d.instances(&id(APP))[0].id, "aaaaaaaa");

    let to = Destination::program(id(APP));
    delivered(d.deliver(&to, text("x"), false).await);
    assert!(!dead.exists(), "the dead entry was not removed");
    assert_eq!(rec.got.lock().unwrap().len(), 1);
    // A named instance that has ended is unreachable.
    let gone = Destination::instance(id(APP), "bbbbbbbb");
    assert!(unreachable(d.deliver(&gone, text("x"), false).await));
    drop(live);
}

#[tokio::test]
async fn nothing_without_a_runtime_directory() {
    let w = World::new("no-runtime");
    let mut env = w.env.clone();
    env.runtime_dir = None;
    let d = Desktop::new(env);
    assert!(d.publish(&id(APP)).is_err());
    assert!(d.instances(&id(APP)).is_empty());
    let to = Destination::program(id(APP));
    assert!(unreachable(d.deliver(&to, text("x"), false).await));
}

#[tokio::test]
async fn discovery_creates_no_directories() {
    let w = World::new("no-create");
    let d = w.desktop();
    assert!(d.instances(&id(APP)).is_empty());
    let to = Destination::program(id(APP));
    assert!(unreachable(d.deliver(&to, text("x"), false).await));
    assert!(unreachable(d.targets(&to, false).await));
    assert!(!w.root.join("rt/opcp").exists());
    let _inst = d.publish(&id(APP)).unwrap();
    assert!(w.program_dir(APP).is_dir());
}

/// A receiver whose verified identity is not the program of the directory
/// does not get the request.
#[tokio::test]
async fn receiver_identity_is_checked() {
    let w = World::new("impostor");
    let d = w.desktop();
    let (_inst, rec) = publish(&d, APP);

    // A fake /proc in which the receiver (this process) is in Flatpak.
    let proc = w.root.join("proc");
    let root = proc.join(std::process::id().to_string()).join("root");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join(".flatpak-info"),
        "[Application]\nname=org.example.Other\n",
    )
    .unwrap();
    let mut env = w.env.clone();
    env.proc = proc;
    let sender = Desktop::new(env);
    if sender_without_pidfd() {
        eprintln!("skipped: no SO_PEERPIDFD");
        return;
    }
    let to = Destination::program(id(APP));
    assert!(unreachable(sender.deliver(&to, text("x"), false).await));
    assert!(rec.got.lock().unwrap().is_empty());
    std::fs::write(
        root.join(".flatpak-info"),
        format!("[Application]\nname={APP}\n"),
    )
    .unwrap();
    delivered(sender.deliver(&to, text("x"), false).await);
}

/// Whether the kernel lacks `SO_PEERPIDFD`, without which the profile does
/// not read the process of a peer.
fn sender_without_pidfd() -> bool {
    use std::os::fd::AsFd;
    let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
    let peer = Desktop::default().identify(a.as_fd()).unwrap();
    peer.pidfd.is_none()
}

/// `exec` is not a field of the manifest: a program with a manifest is
/// launched only through its desktop entry, and then waited for.
#[tokio::test]
async fn launches_through_the_entry_and_waits() {
    let w = World::new("exec");
    let d = w.desktop();
    let starter = w.script("starter");
    w.manifest(
        APP,
        &format!(
            r#"{{"id":"{APP}","exec":["sh","{}","--publish","a b"]}}"#,
            starter.display()
        ),
    );
    let to = Destination::program(id(APP));
    // Without a desktop entry it cannot be launched: unreachable at once.
    let start = Instant::now();
    assert!(unreachable(d.deliver(&to, text("x"), true).await));
    assert!(start.elapsed() < Duration::from_millis(500));
    assert!(w.log("starter", 0).is_empty());
    w.entry(
        APP,
        &format!("Exec=/bin/sh {} --publish \"a b\"\n", starter.display()),
    );
    // Not launched unless the sender wants to.
    assert!(unreachable(d.deliver(&to, text("x"), false).await));
    assert!(w.log("starter", 0).is_empty());
    // Launched, but no instance appears: unreachable after the wait.
    let start = Instant::now();
    assert!(unreachable(d.deliver(&to, text("x"), true).await));
    assert!(start.elapsed() >= Duration::from_millis(500));
    assert_eq!(w.log("starter", 1), ["--publish|a b|"]);
}

#[tokio::test]
async fn launched_instance_gets_the_request() {
    let w = World::new("exec-publish");
    let d = Arc::new(w.desktop());
    w.manifest(APP, &format!(r#"{{"id":"{APP}"}}"#));
    w.entry(APP, "Exec=true\n");
    // The launch runs `true`; an instance of this test stands for the
    // program it would start.
    let (d2, recs) = (d.clone(), Arc::new(Mutex::new(Vec::new())));
    let r2 = recs.clone();
    let publisher = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let (inst, rec) = publish(&d2, APP);
        r2.lock().unwrap().push(rec);
        inst
    });
    let to = Destination::program(id(APP));
    delivered(d.deliver(&to, text("x"), true).await);
    let _inst = publisher.await.unwrap();
    assert_eq!(recs.lock().unwrap()[0].got.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn launches_entry_without_files_when_manifest() {
    let w = World::new("entry-no-files");
    let d = w.desktop();
    let script = w.script("app");
    w.manifest(APP, &format!(r#"{{"id":"{APP}"}}"#));
    w.entry(
        APP,
        &format!("Exec=/bin/sh {} --new %U\nIcon=app\n", script.display()),
    );
    let to = Destination::program(id(APP));
    assert!(unreachable(d.deliver(&to, text("x"), true).await));
    assert_eq!(w.log("app", 1), ["--new|"]);
}

fn at(mt: &str, uri: &str) -> Content<Bytes, OwnedFd> {
    Content::new(
        MediaType::parse(mt).unwrap(),
        Some(Location::new(uri).unwrap()),
        None,
    )
    .unwrap()
}

#[tokio::test]
async fn launches_with_content_through_the_registry() {
    let w = World::new("with-content");
    let d = w.desktop();
    let script = w.script("viewer");
    w.entry(
        APP,
        &format!(
            "Exec=/bin/sh {} %U\nMimeType=image/png;text/plain;x-scheme-handler/https;\n",
            script.display()
        ),
    );
    let to = Destination::program(id(APP));
    let items = vec![
        at("image/png", "file:///tmp/a%20b.png"),
        at("text/markdown", "https://example.org/r.md"),
        Content::text(
            MediaType::parse("text/uri-list").unwrap(),
            "https://example.org/\r\n",
        )
        .unwrap(),
    ];
    // text/markdown matches text/plain through shared-mime-info.
    assert_eq!(
        d.deliver(&to, Deliver::new(items).unwrap(), true)
            .await
            .unwrap(),
        Outcome::Launched
    );
    assert_eq!(
        w.log("viewer", 1),
        ["/tmp/a b.png|https://example.org/r.md|https://example.org/|"]
    );
    // An item that cannot be passed: nothing is launched.
    assert!(unreachable(d.deliver(&to, text("bytes"), true).await));
    let jpeg = Deliver::new(vec![at("image/jpeg", "file:///a.jpg")]).unwrap();
    assert!(unreachable(d.deliver(&to, jpeg, true).await));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(w.log("viewer", 1).len(), 1);
}

#[tokio::test]
async fn one_launch_per_item_with_single_file_codes() {
    let w = World::new("per-item");
    let d = w.desktop();
    let script = w.script("one");
    w.entry(
        APP,
        &format!(
            "Exec=/bin/sh {} --open %f\nMimeType=image/png;\n",
            script.display()
        ),
    );
    let to = Destination::program(id(APP));
    let items = vec![
        at("image/png", "file:///a.png"),
        at("image/png", "file:///b.png"),
    ];
    assert_eq!(
        d.deliver(&to, Deliver::new(items).unwrap(), true)
            .await
            .unwrap(),
        Outcome::Launched
    );
    let mut lines = w.log("one", 2);
    lines.sort();
    assert_eq!(lines, ["--open|/a.png|", "--open|/b.png|"]);
    // %f does not take URLs.
    let web = Deliver::new(vec![at("image/png", "https://x/a.png")]).unwrap();
    assert!(unreachable(d.deliver(&to, web, true).await));

    // %u: one launch per URI, also for the URIs of one `text/uri-list`.
    let script = w.script("each");
    w.entry(
        "org.example.Each",
        &format!(
            "Exec=/bin/sh {} %u\nMimeType=x-scheme-handler/https;\n",
            script.display()
        ),
    );
    let links = Content::text(
        MediaType::parse("text/uri-list").unwrap(),
        "https://a/\nhttps://b/\n",
    )
    .unwrap();
    let to = Destination::program(id("org.example.Each"));
    assert_eq!(
        d.deliver(&to, Deliver::new(vec![links]).unwrap(), true)
            .await
            .unwrap(),
        Outcome::Launched
    );
    let mut lines = w.log("each", 2);
    lines.sort();
    assert_eq!(lines, ["https://a/|", "https://b/|"]);
}

// ---- D-Bus activation, on a private bus ----

struct Bus {
    daemon: std::process::Child,
    address: String,
}

impl Bus {
    fn start(dir: &Path) -> Option<Self> {
        use std::io::BufRead;
        let socket = dir.join("bus");
        let mut daemon = std::process::Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .arg(format!("--address=unix:path={}", socket.display()))
            .stdout(std::process::Stdio::piped())
            .spawn()
            .ok()?;
        let mut line = String::new();
        std::io::BufReader::new(daemon.stdout.take()?)
            .read_line(&mut line)
            .ok()?;
        Some(Self {
            daemon,
            address: line.trim().to_owned(),
        })
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

struct FakeApp(Arc<Mutex<Vec<String>>>);

#[zbus::interface(name = "org.freedesktop.Application")]
impl FakeApp {
    fn activate(&self, _platform_data: HashMap<String, zbus::zvariant::OwnedValue>) {
        self.0.lock().unwrap().push("Activate".into());
    }
    fn open(&self, uris: Vec<String>, _platform_data: HashMap<String, zbus::zvariant::OwnedValue>) {
        self.0
            .lock()
            .unwrap()
            .push(format!("Open {}", uris.join(" ")));
    }
}

#[tokio::test]
async fn dbus_activatable_programs() {
    let w = World::new("dbus");
    let Some(bus) = Bus::start(&w.root) else {
        eprintln!("skipped: no dbus-daemon");
        return;
    };
    let calls = Arc::new(Mutex::new(Vec::new()));
    let bus_name = "org.example.Bus-App";
    let _server = zbus::connection::Builder::address(bus.address.as_str())
        .unwrap()
        .name(bus_name)
        .unwrap()
        .serve_at("/org/example/Bus_App", FakeApp(calls.clone()))
        .unwrap()
        .build()
        .await
        .unwrap();
    let mut env = w.env.clone();
    env.session_bus = Some(bus.address.clone());
    let mut d = Desktop::new(env);
    d.launch_wait = Duration::from_millis(200);
    // Without `Exec`: a `DBusActivatable` program is launched with `Open`.
    w.entry(bus_name, "DBusActivatable=true\nMimeType=image/png;\n");
    let to = Destination::program(id(bus_name));

    // Without a manifest: Open with the URIs.
    let items = vec![
        at("image/png", "file:///a.png"),
        at("image/png", "https://x/b.png"),
    ];
    assert_eq!(
        d.deliver(&to, Deliver::new(items).unwrap(), true)
            .await
            .unwrap(),
        Outcome::Launched
    );
    // With a manifest: Activate, then wait for an instance.
    w.manifest(bus_name, &format!(r#"{{"id":"{bus_name}"}}"#));
    assert!(unreachable(d.deliver(&to, text("x"), true).await));
    assert_eq!(
        *calls.lock().unwrap(),
        ["Open file:///a.png https://x/b.png", "Activate"]
    );
}

// ---- Unlisted endpoints, targets and OPCP_PARENT ----

/// A receiver with one target through every endpoint and another only
/// through unlisted endpoints. It records the target and the endpoint of
/// each delivery.
#[derive(Default)]
struct Panels {
    got: Mutex<Vec<(Option<String>, Via)>>,
}

fn target(id: &str) -> Target {
    Target::new(
        TargetId::new(id).unwrap(),
        format!("Panel {id}"),
        vec![MediaRange::parse("text/*").unwrap()],
    )
}

impl Panels {
    fn exposed(via: &Via) -> Vec<Target> {
        match via {
            Via::Published => vec![target("shared")],
            Via::Unlisted(_) => vec![target("shared"), target("private")],
        }
    }
}

impl Receiver<Caller, Bytes, OwnedFd> for Panels {
    fn implements(&self, _: &Caller, op: &opcp_desktop::core::Op<'_>) -> bool {
        matches!(
            op,
            opcp_desktop::core::Op::Deliver | opcp_desktop::core::Op::Targets
        )
    }
    async fn deliver(
        &self,
        caller: &Caller,
        request: Deliver<Bytes, OwnedFd>,
    ) -> Result<(), Error> {
        request.target_in(&Self::exposed(&caller.via))?;
        let t = request.target().map(|t| t.as_str().to_owned());
        self.got.lock().unwrap().push((t, caller.via.clone()));
        Ok(())
    }
    async fn targets(&self, caller: &Caller) -> Result<Vec<Target>, Error> {
        Ok(Self::exposed(&caller.via))
    }
}

/// Publishes an instance with an unlisted endpoint, serving `Panels` on
/// both.
fn publish_panels(
    d: &Desktop,
    program: &str,
) -> (
    Arc<opcp_desktop::Instance>,
    Arc<opcp_desktop::UnlistedEndpoint>,
    Arc<Panels>,
) {
    let inst = Arc::new(d.publish(&id(program)).unwrap());
    let unlisted = Arc::new(inst.unlisted().unwrap());
    let panels = Arc::new(Panels::default());
    let (i, p) = (inst.clone(), panels.clone());
    tokio::spawn(async move { i.serve(p, Limits::default()).await });
    let (u, p) = (unlisted.clone(), panels.clone());
    tokio::spawn(async move { u.serve(p, Limits::default()).await });
    (inst, unlisted, panels)
}

fn ids(targets: &[Target]) -> Vec<&str> {
    targets.iter().map(|t| t.id.as_str()).collect()
}

#[tokio::test]
async fn targets_through_each_endpoint() {
    let w = World::new("targets");
    let d = w.desktop();
    let (inst, unlisted, panels) = publish_panels(&d, APP);
    let key = unlisted.key().to_owned();
    assert_eq!(
        unlisted.path(),
        w.program_dir(APP).join(format!("{}.{key}", inst.id()))
    );
    // Discovery does not find the unlisted endpoint.
    let found: Vec<_> = d.instances(&id(APP)).into_iter().map(|e| e.id).collect();
    assert_eq!(found, [inst.id()]);

    let (reached, list) = d
        .targets(&Destination::program(id(APP)), false)
        .await
        .unwrap();
    assert_eq!(reached.endpoint, None);
    assert_eq!(ids(&list), ["shared"]);
    let through = Destination::instance(id(APP), inst.id()).through(&key);
    let (reached, list) = d.targets(&through, false).await.unwrap();
    assert_eq!(reached.destination(id(APP)), through);
    assert_eq!(ids(&list), ["shared", "private"]);

    // A target is delivered through the endpoint that lists it.
    let private = TargetId::new("private").unwrap();
    let r = delivered(
        d.deliver(
            &through.clone().with_target(private.clone()),
            text("x"),
            false,
        )
        .await,
    );
    assert_eq!(r.endpoint.as_deref(), Some(key.as_str()));
    let published = Destination::instance(id(APP), inst.id()).with_target(private);
    let r = d.deliver(&published, text("x"), false).await;
    assert!(
        matches!(&r, Err(SendError::Rejected(e)) if e.code == opcp_desktop::core::ErrorCode::NotFound),
        "{r:?}"
    );
    let shared =
        Destination::instance(id(APP), inst.id()).with_target(TargetId::new("shared").unwrap());
    delivered(d.deliver(&shared, text("x"), false).await);
    assert_eq!(
        *panels.got.lock().unwrap(),
        [
            (Some("private".into()), Via::Unlisted(key.clone())),
            (Some("shared".into()), Via::Published)
        ]
    );

    // A program without targets: `unsupported` is no targets.
    let (_other, _) = publish(&d, "org.example.Plain");
    let (_, list) = d
        .targets(&Destination::program(id("org.example.Plain")), false)
        .await
        .unwrap();
    assert!(list.is_empty());

    // Once the endpoint is gone, the instance is unreachable through it,
    // without falling back to its published endpoint.
    std::fs::remove_file(unlisted.path()).unwrap();
    assert!(unreachable(d.deliver(&through, text("x"), false).await));
    assert!(unreachable(d.targets(&through, false).await));
}

#[tokio::test]
async fn unlisted_entries_of_ended_endpoints_are_removed() {
    let w = World::new("unlisted-ended");
    let d = w.desktop();
    let (inst, _rec) = publish(&d, APP);
    let dir = w.program_dir(APP);
    // An unlisted endpoint of a live instance with nobody listening.
    let dead = dir.join(format!("{}.zzzzzzzz", inst.id()));
    dead_socket(&dead);
    let to = Destination::instance(id(APP), inst.id()).through("zzzzzzzz");
    let r = d.deliver(&to, text("x"), false).await;
    assert!(matches!(r, Err(SendError::Unreachable)), "{r:?}");
    assert!(!dead.exists());
    // Entries of an instance that does not exist go when discovering.
    let orphan = dir.join("aaaaaaaa.bbbbbbbb");
    std::fs::write(&orphan, "").unwrap();
    let kept = dir.join(format!("{}.cccccccc", inst.id()));
    std::fs::write(&kept, "").unwrap();
    assert_eq!(d.instances(&id(APP)).len(), 1);
    assert!(!orphan.exists());
    assert!(kept.exists());
}

#[tokio::test]
async fn opcp_parent_is_tried_first() {
    let w = World::new("parent");
    let d = w.desktop();
    let (first, _rec) = publish(&d, APP);
    tokio::time::sleep(Duration::from_millis(10)).await;
    let (second, unlisted, panels) = publish_panels(&d, APP);
    let key = unlisted.key().to_owned();
    let with_parent = |v: &Path| {
        let mut env = w.env.clone();
        env.parent = Some(v.as_os_str().to_owned());
        let mut d = Desktop::new(env);
        d.launch_wait = Duration::from_millis(200);
        d
    };

    let child = with_parent(unlisted.path());
    let parent = child.parent().unwrap();
    assert_eq!(
        parent.destination(),
        Destination::instance(id(APP), second.id()).through(&key)
    );
    // Naming only the program reaches the parent, through its endpoint.
    let r = delivered(
        child
            .deliver(&Destination::program(id(APP)), text("x"), false)
            .await,
    );
    assert_eq!(
        (r.instance.as_str(), r.endpoint.as_deref()),
        (second.id(), Some(key.as_str()))
    );
    let (r, list) = child
        .targets(&Destination::program(id(APP)), false)
        .await
        .unwrap();
    assert_eq!(r.endpoint.as_deref(), Some(key.as_str()));
    assert_eq!(ids(&list), ["shared", "private"]);
    // A named instance is not replaced by the parent.
    let named = Destination::instance(id(APP), first.id());
    assert_eq!(
        delivered(child.deliver(&named, text("x"), false).await).instance,
        first.id()
    );
    // Another program is not affected.
    let (_other, other_rec) = publish(&d, "org.example.Other");
    delivered(
        child
            .deliver(
                &Destination::program(id("org.example.Other")),
                text("x"),
                false,
            )
            .await,
    );
    assert_eq!(other_rec.got.lock().unwrap().len(), 1);
    assert_eq!(panels.got.lock().unwrap().len(), 1);

    // A value that is not exactly an unlisted endpoint is ignored.
    for bad in [
        second.path().to_owned(),
        PathBuf::from(format!("{}/", unlisted.path().display())),
        w.root
            .join("rt/./opcp")
            .join(APP)
            .join(format!("{}.{key}", second.id())),
    ] {
        let child = with_parent(&bad);
        assert_eq!(child.parent(), None, "{}", bad.display());
        let r = delivered(
            child
                .deliver(&Destination::program(id(APP)), text("x"), false)
                .await,
        );
        assert_eq!(r.instance, first.id(), "{}", bad.display());
    }

    // When the parent does not answer, resolution goes on with step 2.
    std::fs::remove_file(unlisted.path()).unwrap();
    let child = with_parent(unlisted.path());
    let r = delivered(
        child
            .deliver(&Destination::program(id(APP)), text("x"), false)
            .await,
    );
    assert_eq!((r.instance.as_str(), r.endpoint), (first.id(), None));
}

/// The names of the entries of a directory, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut n: Vec<String> = std::fs::read_dir(dir)
        .map(|r| {
            r.map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect()
        })
        .unwrap_or_default();
    n.sort();
    n
}

fn png(bytes: &'static [u8], filename: Option<&str>) -> Content<Bytes, OwnedFd> {
    let c = Content::data(MediaType::parse("image/png").unwrap(), Bytes::from(bytes)).unwrap();
    match filename {
        Some(f) => c.with_filename(opcp_desktop::core::Filename::new(f).unwrap()),
        None => c,
    }
}

/// A local file with its handle, as `opcp send file:PATH` gives it.
fn local_file(path: &Path, mt: &str) -> Content<Bytes, OwnedFd> {
    let uri = opcp_desktop::file_uri(path).unwrap();
    let fd = OwnedFd::from(std::fs::File::open(path).unwrap());
    Content::new(
        MediaType::parse(mt).unwrap(),
        Some(Location::new(uri).unwrap()),
        Some(opcp_desktop::core::Bytes::Handle(fd)),
    )
    .unwrap()
}

#[tokio::test]
async fn saves_content_to_launch_through_the_registry() {
    let w = World::new("save");
    let d = w.desktop();
    let script = w.script("viewer");
    w.entry(
        APP,
        &format!(
            "Exec=/bin/sh {} %U\nMimeType=image/png;text/plain;x-scheme-handler/https;\n",
            script.display()
        ),
    );
    let downloads = w.root.join("user/Descargas");
    std::fs::create_dir(&downloads).unwrap();
    std::fs::set_permissions(&downloads, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(
        w.root.join("user/.config/user-dirs.dirs"),
        "XDG_DOWNLOAD_DIR=\"$HOME/Descargas\"\n",
    )
    .unwrap();
    let to = Destination::program(id(APP));
    let request = || {
        Deliver::new(vec![
            png(b"\x89PNG one", Some(".evil")),
            Content::text(MediaType::parse("text/plain").unwrap(), "hello").unwrap(),
            Content::text(
                MediaType::parse("text/uri-list").unwrap(),
                "https://example.org/",
            )
            .unwrap(),
        ])
        .unwrap()
    };

    // Never by default.
    assert!(unreachable(d.deliver(&to, request(), true).await));
    assert!(names(&downloads).is_empty());

    let outcome = d.deliver(&to, request(), Activation::saving()).await;
    assert_eq!(outcome.unwrap(), Outcome::Launched);
    let (img, txt) = (downloads.join("evil.png"), downloads.join("content.txt"));
    assert_eq!(
        w.log("viewer", 1),
        [format!(
            "{}|{}|https://example.org/|",
            img.display(),
            txt.display()
        )]
    );
    assert_eq!(std::fs::read(&img).unwrap(), b"\x89PNG one");
    assert_eq!(std::fs::read_to_string(&txt).unwrap(), "hello");
    use std::os::unix::fs::MetadataExt;
    assert_eq!(std::fs::metadata(&img).unwrap().mode() & 0o111, 0);

    // Existing files are kept; the next name is used, and nothing is
    // removed after launching.
    let outcome = d.deliver(&to, request(), Activation::saving()).await;
    assert_eq!(outcome.unwrap(), Outcome::Launched);
    w.log("viewer", 2);
    assert_eq!(
        names(&downloads),
        ["content (1).txt", "content.txt", "evil (1).png", "evil.png"]
    );

    // Larger than the limit: nothing is saved nor launched.
    let mut small = w.desktop();
    small.save_limit = 4;
    let r = small.deliver(&to, request(), Activation::saving()).await;
    assert!(unreachable(r));
    assert_eq!(names(&downloads).len(), 4);

    // The user chooses the download directory: it is not checked.
    std::fs::set_permissions(&downloads, std::fs::Permissions::from_mode(0o770)).unwrap();
    let r = d.deliver(&to, request(), Activation::saving()).await;
    assert_eq!(r.unwrap(), Outcome::Launched);
    assert_eq!(names(&downloads).len(), 6);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(w.log("viewer", 3).len(), 3);
}

#[tokio::test]
async fn a_file_with_its_handle_goes_by_path() {
    let w = World::new("by-path");
    let d = w.desktop();
    let script = w.script("viewer");
    w.entry(
        APP,
        &format!(
            "Exec=/bin/sh {} %F\nMimeType=image/png;\n",
            script.display()
        ),
    );
    let file = w.root.join("a cat.png");
    std::fs::write(&file, b"\x89PNG").unwrap();
    let to = Destination::program(id(APP));
    let request = Deliver::new(vec![local_file(&file, "image/png")]).unwrap();
    assert_eq!(
        d.deliver(&to, request, true).await.unwrap(),
        Outcome::Launched
    );
    let real = std::fs::canonicalize(&file).unwrap();
    assert_eq!(w.log("viewer", 1), [format!("{}|", real.display())]);
    assert!(names(&w.root.join("user")).iter().all(|n| n == ".config"));
}

#[tokio::test]
async fn offers_receivers_for_the_content() {
    let w = World::new("offer");
    let d = w.desktop();
    let exec = |mime: &str| format!("Exec=/bin/true %U\nMimeType={mime};\n");
    w.entry("org.example.Viewer", &exec("image/png"));
    w.entry(
        "org.example.Hidden",
        &format!("{}NoDisplay=true\n", exec("image/*")),
    );
    w.entry(
        "org.example.Gone",
        &format!("{}TryExec=/no/such/opcp\n", exec("image/*")),
    );
    w.entry(
        "org.example.NoCode",
        "Exec=/bin/true\nMimeType=image/png;\n",
    );
    w.entry("org.example.Links", &exec("x-scheme-handler/https"));
    w.entry("org.example.Texts", &exec("text/plain"));
    w.manifest(
        "org.example.Notes",
        r#"{"id":"org.example.Notes","name":"Notes","accepts":["image/*","text/*"]}"#,
    );
    std::fs::write(
        w.root.join("sys/applications/org.example.Notes.desktop"),
        "[Desktop Entry]\nType=Application\nName=Notes\nNoDisplay=true\nExec=/bin/true\n",
    )
    .unwrap();
    w.manifest(
        "org.example.Mute",
        r#"{"id":"org.example.Mute","name":"Mute","accepts":["image/*"]}"#,
    );
    // A manifest replaces the ranges of the registry.
    w.manifest(
        "org.example.Texts",
        r#"{"id":"org.example.Texts","accepts":["image/*"]}"#,
    );
    // Live, without manifest: the ranges of its entry, through OPCP.
    w.entry("org.example.Live", "Exec=/bin/true\nMimeType=image/png;\n");
    let (_live, _) = publish(&d, "org.example.Live");
    // Listed, but not live.
    std::fs::create_dir_all(w.program_dir("org.example.Stale")).unwrap();
    dead_socket(&w.program_dir("org.example.Stale").join("aaaaaaaa"));
    w.entry("org.example.Stale", &exec("image/png"));

    let offered = |o: Vec<opcp_desktop::Offer>| -> Vec<(String, Route)> {
        o.into_iter()
            .map(|o| {
                assert_eq!(o.kind, ReceiverKind::Program);
                (o.destination.program.as_str().to_owned(), o.route)
            })
            .collect()
    };
    let file = w.root.join("cat.png");
    std::fs::write(&file, b"\x89PNG").unwrap();
    let opts = OfferOptions::default();
    let got = offered(d.receivers(&[local_file(&file, "image/png")], opts).await);
    assert_eq!(
        got,
        // By name: each entry is named as its identifier.
        [
            ("org.example.Notes".into(), Route::Opcp),
            ("org.example.Hidden".into(), Route::Launch),
            ("org.example.Live".into(), Route::Opcp),
            ("org.example.Stale".into(), Route::Launch),
            ("org.example.Texts".into(), Route::Opcp),
            ("org.example.Viewer".into(), Route::Launch),
        ]
    );

    // Bytes without a file: only with saving, for programs that have not
    // adopted OPCP.
    let bytes = || [png(b"x", None)];
    let got = offered(d.receivers(&bytes(), opts).await);
    let ids: Vec<&str> = got.iter().map(|(i, _)| i.as_str()).collect();
    assert_eq!(
        ids,
        ["org.example.Notes", "org.example.Live", "org.example.Texts"]
    );
    let save = OfferOptions { save: true, ..opts };
    let got = offered(d.receivers(&bytes(), save).await);
    assert!(got.contains(&("org.example.Viewer".into(), Route::LaunchAfterSaving)));
    assert!(got.contains(&("org.example.Live".into(), Route::Opcp)));

    // Every item must match.
    let mixed = [
        local_file(&file, "image/png"),
        Content::text(MediaType::parse("text/plain").unwrap(), "x").unwrap(),
    ];
    let got = offered(d.receivers(&mixed, save).await);
    let ids: Vec<&str> = got.iter().map(|(i, _)| i.as_str()).collect();
    assert_eq!(ids, ["org.example.Notes"]);

    // Links: through `x-scheme-handler`.
    let link = [Content::text(
        MediaType::parse("text/uri-list").unwrap(),
        "https://example.org/",
    )
    .unwrap()];
    let got = offered(d.receivers(&link, opts).await);
    // Notes takes `text/*` over OPCP.
    assert_eq!(
        got,
        [
            ("org.example.Notes".into(), Route::Opcp),
            ("org.example.Links".into(), Route::Launch)
        ]
    );
    let other = [Content::text(MediaType::parse("text/uri-list").unwrap(), "ftp://x/").unwrap()];
    let got = offered(d.receivers(&other, opts).await);
    assert_eq!(got, [("org.example.Notes".into(), Route::Opcp)]);

    // A manifest that cannot be launched, once live.
    let (_mute, _) = publish(&d, "org.example.Mute");
    let got = offered(d.receivers(&bytes(), opts).await);
    assert!(got.contains(&("org.example.Mute".into(), Route::Opcp)));
}

#[tokio::test]
async fn terminal_entries_take_no_content() {
    let w = World::new("terminal");
    let d = w.desktop();
    let script = w.script("vim");
    w.entry(
        APP,
        &format!(
            "Exec=/bin/sh {} %F\nMimeType=text/plain;\nTerminal=true\n",
            script.display()
        ),
    );
    let file = w.root.join("notes.txt");
    std::fs::write(&file, "x").unwrap();
    let to = Destination::program(id(APP));
    let request = Deliver::new(vec![local_file(&file, "text/plain")]).unwrap();
    assert!(unreachable(d.deliver(&to, request, true).await));
    let offered = d
        .receivers(&[local_file(&file, "text/plain")], OfferOptions::default())
        .await;
    assert!(offered.is_empty(), "{offered:?}");
    // A manifest without `exec` cannot be launched through it either.
    w.manifest(APP, r#"{"id":"org.example.App","accepts":["text/*"]}"#);
    let request = Deliver::new(vec![local_file(&file, "text/plain")]).unwrap();
    assert!(unreachable(d.deliver(&to, request, true).await));
    let offered = d
        .receivers(&[local_file(&file, "text/plain")], OfferOptions::default())
        .await;
    assert!(offered.is_empty(), "{offered:?}");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(w.log("vim", 0).is_empty());
}

/// Duplicates as packages install them: Chrome with two entries, one of
/// them `NoDisplay`; Okular with one per type, all `NoDisplay` but the
/// main one, which does not take images.
#[tokio::test]
async fn duplicates_are_offered_as_one() {
    let w = World::new("duplicates");
    let d = w.desktop();
    let put = |file: &str, body: &str| {
        std::fs::write(
            w.root.join("sys/applications").join(file),
            format!("[Desktop Entry]\nType=Application\n{body}"),
        )
        .unwrap();
    };
    let chrome = "Name=Google Chrome\nExec=/bin/true %U\nMimeType=image/png;text/html;\n";
    put("google-chrome.desktop", chrome);
    put(
        "com.google.Chrome.desktop",
        &format!("{chrome}NoDisplay=true\n"),
    );
    let okular = "Name=Okular\nExec=/bin/true %U\nNoDisplay=true\n";
    put(
        "okularApplication_kimgio.desktop",
        &format!("{okular}MimeType=image/png;\n"),
    );
    put(
        "okularApplication_png.desktop",
        &format!("{okular}MimeType=image/png;\n"),
    );
    // `DBusActivatable=false` is the same as absent.
    put(
        "okularApplication_x.desktop",
        &format!("{okular}DBusActivatable=false\nMimeType=image/png;\n"),
    );
    put(
        "okularApplication_pdf.desktop",
        &format!("{okular}MimeType=application/pdf;\n"),
    );
    put(
        "org.kde.okular.desktop",
        "Name=Okular\nExec=/bin/true %U\nMimeType=application/pdf;\n",
    );
    // Same name, another `Exec` or `DBusActivatable`: not the same.
    put(
        "org.example.Other.desktop",
        "Name=Okular\nExec=/bin/true --other %U\nMimeType=image/png;\n",
    );
    put(
        "org.example.Bus.desktop",
        "Name=Okular\nExec=/bin/true %U\nDBusActivatable=true\nMimeType=image/png;\n",
    );
    let ids = |o: Vec<opcp_desktop::Offer>| -> Vec<String> {
        o.into_iter()
            .map(|o| o.destination.program.as_str().to_owned())
            .collect()
    };
    let file = w.root.join("cat.png");
    std::fs::write(&file, b"\x89PNG").unwrap();
    let got = ids(d
        .receivers(&[local_file(&file, "image/png")], OfferOptions::default())
        .await);
    assert_eq!(
        got,
        [
            "google-chrome",
            "okularApplication_kimgio",
            "org.example.Bus",
            "org.example.Other"
        ]
    );
    // Grouped after filtering by type: for a PDF, the main entry.
    let pdf = w.root.join("a.pdf");
    std::fs::write(&pdf, b"%PDF").unwrap();
    let got = ids(d
        .receivers(
            &[local_file(&pdf, "application/pdf")],
            OfferOptions::default(),
        )
        .await);
    assert_eq!(got, ["org.kde.okular"]);
    // A live program is not grouped with entries launched through the
    // registry.
    let (_live, _) = publish(&d, "com.google.Chrome");
    let got = ids(d
        .receivers(&[local_file(&file, "image/png")], OfferOptions::default())
        .await);
    assert!(got.contains(&"com.google.Chrome".to_owned()));
    assert!(got.contains(&"google-chrome".to_owned()));
}

/// A receiver whose `targets` takes longer than any sender waits.
struct Slow;
impl Receiver<Caller, Bytes, OwnedFd> for Slow {
    fn implements(&self, _: &Caller, op: &opcp_desktop::core::Op<'_>) -> bool {
        matches!(
            op,
            opcp_desktop::core::Op::Deliver | opcp_desktop::core::Op::Targets
        )
    }
    async fn deliver(&self, _: &Caller, _: Deliver<Bytes, OwnedFd>) -> Result<(), Error> {
        Ok(())
    }
    async fn targets(&self, _: &Caller) -> Result<Vec<Target>, Error> {
        tokio::time::sleep(Duration::from_secs(30)).await;
        Ok(vec![target("late")])
    }
}

/// Offering asks every live instance for its targets at once, and waits
/// for each at most `targets_wait`: a slow one neither delays the others
/// nor is offered its targets.
#[tokio::test(flavor = "multi_thread")]
async fn slow_targets_do_not_delay_the_others() {
    let w = World::new("slow-targets");
    let mut d = w.desktop();
    d.targets_wait = Duration::from_millis(400);
    let mut slow = Vec::new();
    for p in [
        "org.example.Slow1",
        "org.example.Slow2",
        "org.example.Slow3",
    ] {
        let inst = Arc::new(d.publish(&id(p)).unwrap());
        let i = inst.clone();
        tokio::spawn(async move { i.serve(Arc::new(Slow), Limits::default()).await });
        slow.push(inst);
    }
    let (_inst, _unlisted, _panels) = publish_panels(&d, APP);
    let start = Instant::now();
    let offers = d
        .receivers(
            &[Content::text(MediaType::parse("text/plain").unwrap(), "x").unwrap()],
            OfferOptions {
                targets: true,
                ..Default::default()
            },
        )
        .await;
    let elapsed = start.elapsed();
    assert!(elapsed < Duration::from_millis(1000), "{elapsed:?}");
    let targets: Vec<&str> = offers
        .iter()
        .filter(|o| o.kind == ReceiverKind::Target)
        .map(|o| o.destination.target.as_ref().unwrap().as_str())
        .collect();
    assert_eq!(targets, ["shared"]);
}

// ---- describe, call and permissions ----

/// A receiver with a manifest and one program operation, `echo`, which
/// answers its arguments. `deny` makes it deny `echo` itself; `answer` is
/// what the user answers when asked.
#[derive(Default)]
struct Tools {
    id: Option<&'static str>,
    deny: bool,
    answer: bool,
    asked: Mutex<u32>,
    calls: Mutex<u32>,
}

impl Receiver<Caller, Bytes, OwnedFd> for Tools {
    fn implements(&self, _: &Caller, op: &opcp_desktop::core::Op<'_>) -> bool {
        use opcp_desktop::core::Op;
        match op {
            Op::Call(n) => n.as_str() == "echo",
            _ => true,
        }
    }
    fn permission(
        &self,
        _: &Caller,
        op: &opcp_desktop::core::Op<'_>,
    ) -> opcp_desktop::core::Decision {
        if self.deny && matches!(op, opcp_desktop::core::Op::Call(_)) {
            opcp_desktop::core::Decision::Deny
        } else {
            opcp_desktop::core::Decision::Allow
        }
    }
    async fn ask(&self, _: &Caller, _: &opcp_desktop::core::Op<'_>) -> bool {
        *self.asked.lock().unwrap() += 1;
        self.answer
    }
    async fn describe(&self, _: &Caller) -> Result<opcp_desktop::core::Manifest, Error> {
        let mut m = opcp_desktop::core::Manifest::new(id(self.id.unwrap_or(APP)));
        let echo = opcp_desktop::core::Name::new("echo").unwrap();
        m.operations
            .push(opcp_desktop::core::Operation::new(echo).unwrap());
        Ok(m)
    }
    async fn targets(&self, _: &Caller) -> Result<Vec<Target>, Error> {
        Ok(vec![])
    }
    async fn deliver(&self, _: &Caller, _: Deliver<Bytes, OwnedFd>) -> Result<(), Error> {
        Ok(())
    }
    async fn call(
        &self,
        _: &Caller,
        request: opcp_desktop::IncomingCall,
    ) -> Result<opcp_desktop::core::Object, Error> {
        *self.calls.lock().unwrap() += 1;
        Ok(request.arguments().clone())
    }
}

fn serve_tools(d: &Desktop, tools: Tools) -> (Arc<opcp_desktop::Instance>, Arc<Tools>) {
    serve_tools_as(d, APP, tools)
}

fn serve_tools_as(
    d: &Desktop,
    program: &str,
    tools: Tools,
) -> (Arc<opcp_desktop::Instance>, Arc<Tools>) {
    let inst = Arc::new(d.publish(&id(program)).unwrap());
    let t = Arc::new(tools);
    let (i, t2) = (inst.clone(), t.clone());
    tokio::spawn(async move { i.serve(t2, Limits::default()).await });
    (inst, t)
}

fn echo(n: i64) -> opcp_desktop::OutgoingCall {
    let mut args = opcp_desktop::core::Object::new();
    args.insert("n".into(), n.into());
    opcp_desktop::core::Call::new(opcp_desktop::core::Name::new("echo").unwrap(), args).unwrap()
}

fn code<T: std::fmt::Debug>(r: Result<T, SendError<opcp_desktop::ClientError>>) -> String {
    match r {
        Err(SendError::Rejected(e)) => e.code.as_str().to_owned(),
        other => panic!("not rejected: {other:?}"),
    }
}

#[tokio::test]
async fn describe_and_call() {
    let w = World::new("describe-call");
    let d = w.desktop();
    let (inst, tools) = serve_tools(&d, Tools::default());
    let to = Destination::program(id(APP));
    let (reached, described) = d.describe(&to, false).await.unwrap();
    assert_eq!(reached.instance, inst.id());
    match described {
        opcp_desktop::core::Described::Instance(m) => {
            assert_eq!(m.id, id(APP));
            assert!(m.operation("echo").is_some());
        }
        other => panic!("{other:?}"),
    }
    if sender_without_pidfd() {
        // The sender cannot be determined to be not confined: asked, and
        // denied without an answer.
        assert_eq!(code(d.call(&to, echo(1), false).await), "denied");
        return;
    }
    // Same user and not confined: allowed without asking.
    let (_, result) = d.call(&to, echo(7), false).await.unwrap();
    assert_eq!(result.get("n"), Some(&7.into()));
    assert_eq!(*tools.asked.lock().unwrap(), 0);
    let mut other = echo(1);
    other = opcp_desktop::core::Call::new(
        opcp_desktop::core::Name::new("other").unwrap(),
        other.arguments().clone(),
    )
    .unwrap();
    assert_eq!(code(d.call(&to, other, false).await), "unsupported");
}

/// A receiver can only make the defaults stricter, and gives the manifest
/// of its own program.
#[tokio::test]
async fn receivers_only_harden() {
    let w = World::new("harden");
    let d = w.desktop();
    let (_inst, tools) = serve_tools(
        &d,
        Tools {
            deny: true,
            id: Some("org.example.Other"),
            answer: true,
            ..Default::default()
        },
    );
    let to = Destination::program(id(APP));
    assert_eq!(code(d.call(&to, echo(1), false).await), "denied");
    assert_eq!(code(d.describe(&to, false).await), "failed");
    assert!(d.targets(&to, false).await.is_ok());
    assert_eq!(*tools.calls.lock().unwrap(), 0);
    assert_eq!(*tools.asked.lock().unwrap(), 0);
}

/// To a sender in Flatpak, `describe`, `targets` and `deliver` are allowed
/// and program operations ask the user, once for each sender and
/// operation, or are denied when the receiver cannot ask.
#[tokio::test]
async fn confined_senders_are_asked() {
    if sender_without_pidfd() {
        eprintln!("skipped: no SO_PEERPIDFD");
        return;
    }
    let w = World::new("confined");
    let sender = w.desktop();
    // The receiver reads a fake /proc in which the sender (this process) is
    // in Flatpak.
    let proc = w.root.join("proc");
    let root = proc.join(std::process::id().to_string()).join("root");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join(".flatpak-info"),
        "[Application]\nname=org.example.Sandboxed\n",
    )
    .unwrap();
    let mut env = w.env.clone();
    env.proc = proc;
    let receiver = Desktop::new(env);
    let (_inst, tools) = serve_tools(
        &receiver,
        Tools {
            answer: true,
            ..Default::default()
        },
    );
    let to = Destination::program(id(APP));
    assert!(sender.describe(&to, false).await.is_ok());
    assert!(sender.targets(&to, false).await.is_ok());
    delivered(sender.deliver(&to, text("x"), false).await);
    assert_eq!(*tools.asked.lock().unwrap(), 0);
    for n in 0..3 {
        let (_, r) = sender.call(&to, echo(n), false).await.unwrap();
        assert_eq!(r.get("n"), Some(&n.into()));
    }
    assert_eq!(*tools.asked.lock().unwrap(), 1, "the answer is kept");
    assert_eq!(*tools.calls.lock().unwrap(), 3);

    // A receiver that cannot ask denies.
    const MUTE: &str = "org.example.Mute";
    let (_mute, tools) = serve_tools_as(
        &receiver,
        MUTE,
        Tools {
            id: Some(MUTE),
            ..Default::default()
        },
    );
    let to = Destination::program(id(MUTE));
    assert_eq!(code(sender.call(&to, echo(1), false).await), "denied");
    assert_eq!(code(sender.call(&to, echo(1), false).await), "denied");
    assert_eq!(*tools.asked.lock().unwrap(), 1);
    assert_eq!(*tools.calls.lock().unwrap(), 0);
}

/// An instance that does not implement `describe`: the manifest of the
/// program applies. `call` does not launch a program without a manifest.
#[tokio::test]
async fn describe_falls_back_and_call_does_not_launch_without_manifest() {
    let w = World::new("describe-fallback");
    let d = w.desktop();
    let (_inst, _rec) = publish(&d, APP);
    let to = Destination::program(id(APP));
    let (_, described) = d.describe(&to, false).await.unwrap();
    assert_eq!(described, opcp_desktop::core::Described::Program(None));
    w.manifest(
        APP,
        r#"{"id":"org.example.App","operations":[{"name":"open"},{"name":"open"},{"name":"zoom"}]}"#,
    );
    let (_, described) = d.describe(&to, false).await.unwrap();
    match described {
        opcp_desktop::core::Described::Program(Some(m)) => {
            let names: Vec<&str> = m.operations.iter().map(|o| o.name.as_str()).collect();
            assert_eq!(names, ["zoom"]);
        }
        other => panic!("{other:?}"),
    }

    let script = w.script("viewer");
    w.entry(
        "org.example.Viewer",
        &format!("Exec={} %F\nMimeType=text/plain;\n", script.display()),
    );
    let viewer = Destination::program(id("org.example.Viewer"));
    assert!(unreachable(d.call(&viewer, echo(1), true).await));
    assert!(unreachable(d.describe(&viewer, true).await));
}
