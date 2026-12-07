//! `opcp`: a thin command line over the desktop profile.

mod item;

use std::io::Read;
use std::os::fd::OwnedFd;
use std::process::ExitCode;
use std::sync::Arc;

use bytes::Bytes;
use clap::{Parser, Subcommand};
use opcp_desktop::core::{
    Activation, Admission, Bytes as B, DELIVER, Deliver, Destination, Error, MediaRange, Outcome,
    Program, ProgramId, Reached, Receiver, Route, SendError, TARGETS, Target, TargetId,
};
use opcp_desktop::{Caller, Desktop, Limits, OfferOptions, ReceiverKind, SharedMimeInfo, Via};
use tokio::sync::Notify;

/// Most bytes read from a handle by `listen`.
const MAX_HANDLE_READ: u64 = 64 * 1024 * 1024;

#[derive(Parser)]
#[command(
    name = "opcp",
    version,
    about = "Open Program Communication Protocol",
    after_help = "Destinations: PROGRAM, PROGRAM/INSTANCE, or PROGRAM/INSTANCE.KEY to name an \
                  instance through one of its unlisted endpoints. When OPCP_PARENT names an \
                  instance of PROGRAM, a destination that names only PROGRAM reaches it first.\n\n\
                  Items: text:STRING, data:PATH, handle:PATH (`-` is stdin), file:PATH (a local \
                  file or directory, with its media type from shared-mime-info) or location:URI. \
                  A media type goes after the kind: `handle;application/pdf:a.pdf`.\n\n\
                  Exit status of send and targets: 0 delivered or listed, 1 rejected by the \
                  receiver, 2 unreachable, 3 not sent or outcome unknown, 4 launched with the \
                  content without confirmation, 64 usage error."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Publish an instance of a program and print what is delivered to it.
    Listen {
        /// Identifier of the program: its desktop file ID without `.desktop`, or a
        /// reverse-domain identifier for a program without one.
        program: String,
        /// Only accept senders with this user id (repeatable). Default: own user.
        #[arg(long = "allow-uid", value_name = "UID")]
        allow_uid: Vec<u32>,
        /// Reject, before reading, bodies whose declared size is larger.
        #[arg(long, value_name = "BYTES")]
        max_size: Option<u64>,
        /// Media ranges accepted (repeatable). Default: */*.
        #[arg(long = "accept", value_name = "RANGE")]
        accept: Vec<String>,
        /// Exit after the first delivery taken.
        #[arg(long)]
        once: bool,
        /// Expose a target through every endpoint (repeatable).
        #[arg(long = "target", value_name = "ID=NAME")]
        targets: Vec<String>,
        /// Expose a target only through unlisted endpoints (repeatable).
        #[arg(long = "private-target", value_name = "ID=NAME")]
        private_targets: Vec<String>,
        /// Run a command as a part of this instance, with OPCP_PARENT set to
        /// an unlisted endpoint of it.
        #[arg(last = true, value_name = "COMMAND")]
        part: Vec<String>,
    },
    /// Deliver content to a program, launching it if needed.
    Send {
        /// PROGRAM, PROGRAM/INSTANCE or PROGRAM/INSTANCE.KEY.
        destination: String,
        /// Deliver to this target of the instance. The destination must name
        /// the instance, and the instance must list the target.
        #[arg(long, value_name = "ID")]
        target: Option<String>,
        /// Items: text:STRING, data:PATH, handle:PATH (`-` is stdin),
        /// file:PATH or location:URI. A media type goes after the kind:
        /// `handle;application/pdf:a.pdf`.
        #[arg(required = true, value_name = "ITEM")]
        items: Vec<String>,
        /// Do not launch the program when it has no live instance.
        #[arg(long)]
        no_launch: bool,
        /// To launch a program that has not adopted OPCP, save content that
        /// is not in a file to a new file in the download directory, which
        /// stays there.
        #[arg(long, conflicts_with = "no_launch")]
        save: bool,
    },
    /// List the receivers that may be offered for some content: one line
    /// per receiver with the destination, the name, `program` or `target`,
    /// and how the content would reach it (`opcp`, `launch`, or `save` to
    /// launch it after saving content to a file), separated by tabs. A
    /// target adds its identifier, for `send --target`.
    Programs {
        /// Also list the targets of live instances.
        #[arg(long)]
        targets: bool,
        /// Offer programs that need the content saved to a file, as
        /// `send --save` would do.
        #[arg(long)]
        save: bool,
        /// Items, as in `send`.
        #[arg(required = true, value_name = "ITEM")]
        items: Vec<String>,
    },
    /// List the live instances of a program, first started first.
    Instances { program: String },
    /// List the targets of an instance: one line per target with the
    /// destination reached, the identifier, the name and the media ranges
    /// accepted, separated by tabs.
    Targets {
        /// PROGRAM, PROGRAM/INSTANCE or PROGRAM/INSTANCE.KEY.
        destination: String,
        /// Do not launch the program when it has no live instance.
        #[arg(long)]
        no_launch: bool,
    },
    /// Print the instance that OPCP_PARENT names, as PROGRAM/INSTANCE.KEY.
    Parent,
}

#[tokio::main]
async fn main() -> ExitCode {
    // Usage errors exit with 64, as documented; clap's own status, 2, is
    // that of `unreachable`.
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            let _ = e.print();
            return if e.use_stderr() {
                ExitCode::from(64)
            } else {
                ExitCode::SUCCESS
            };
        }
    };
    let desktop = Desktop::default();
    match cli.command {
        Command::Listen {
            program,
            allow_uid,
            max_size,
            accept,
            once,
            targets,
            private_targets,
            part,
        } => {
            let options = ListenOptions {
                allow_uid,
                max_size,
                accept,
                once,
                targets,
                private_targets,
                part,
            };
            listen(&desktop, &program, options).await
        }
        Command::Send {
            destination,
            target,
            items,
            no_launch,
            save,
        } => {
            let activation = Activation {
                launch: !no_launch,
                save,
            };
            send(&desktop, &destination, target, items, activation).await
        }
        Command::Programs {
            targets,
            save,
            items,
        } => programs(&desktop, items, OfferOptions { targets, save }).await,
        Command::Instances { program } => instances(&desktop, &program),
        Command::Targets {
            destination,
            no_launch,
        } => targets(&desktop, &destination, !no_launch).await,
        Command::Parent => parent(&desktop),
    }
}

fn usage(e: impl std::fmt::Display) -> ExitCode {
    eprintln!("opcp: {e}");
    ExitCode::from(64)
}

fn program_id(s: &str) -> Result<ProgramId, String> {
    if opcp_desktop::is_valid_program_id(s) {
        Ok(ProgramId::new(s).expect("valid"))
    } else {
        Err(format!("{s:?} is not a program identifier"))
    }
}

fn destination(s: &str) -> Result<Destination, String> {
    let Some((p, rest)) = s.split_once('/') else {
        return Ok(Destination::program(program_id(s)?));
    };
    let (i, key) = match rest.split_once('.') {
        Some((i, k)) => (i, Some(k)),
        None => (rest, None),
    };
    if !opcp_desktop::is_instance_id(i) {
        return Err(format!("{i:?} is not an instance identifier"));
    }
    let to = Destination::instance(program_id(p)?, i);
    match key {
        Some(k) if opcp_desktop::is_instance_id(k) => Ok(to.through(k)),
        Some(k) => Err(format!("{k:?} is not the key of an unlisted endpoint")),
        None => Ok(to),
    }
}

/// `PROGRAM/INSTANCE[.KEY]`.
fn show(program: &ProgramId, reached: &Reached) -> String {
    match &reached.endpoint {
        Some(k) => format!("{}/{}.{k}", program.as_str(), reached.instance),
        None => format!("{}/{}", program.as_str(), reached.instance),
    }
}

/// The exit status and message of a failed `send` or `targets`.
fn failure<T: std::fmt::Display>(to: &Destination, e: SendError<T>) -> ExitCode {
    let (status, message) = match e {
        SendError::Rejected(e) => (1, e.to_string()),
        SendError::Unreachable => (2, format!("unreachable: {}", to.program.as_str())),
        SendError::Unsendable(e) => (3, format!("not sent: {e}")),
        SendError::Interrupted(e) => (3, format!("outcome unknown: {e}")),
        SendError::TargetWithoutInstance => (
            64,
            "--target needs a destination that names an instance".into(),
        ),
    };
    eprintln!("opcp: {}", neutral(&message));
    ExitCode::from(status)
}

async fn targets(desktop: &Desktop, to: &str, launch: bool) -> ExitCode {
    let to = match destination(to) {
        Ok(d) => d,
        Err(e) => return usage(e),
    };
    match desktop.targets(&to, launch).await {
        Ok((reached, list)) => {
            let at = show(&to.program, &reached);
            for t in list {
                let accepts: Vec<String> = t.accepts.iter().map(|r| r.to_string()).collect();
                println!(
                    "{at}\t{}\t{}\t{}",
                    neutral(t.id.as_str()),
                    neutral(&t.name),
                    accepts.join(",")
                );
            }
            ExitCode::SUCCESS
        }
        Err(e) => failure(&to, e),
    }
}

fn parent(desktop: &Desktop) -> ExitCode {
    match desktop.parent() {
        Some(p) => {
            println!("{}/{}.{}", p.program.as_str(), p.instance, p.key);
            ExitCode::SUCCESS
        }
        None => {
            eprintln!("opcp: OPCP_PARENT does not name an instance");
            ExitCode::from(1)
        }
    }
}

fn instances(desktop: &Desktop, program: &str) -> ExitCode {
    let id = match program_id(program) {
        Ok(id) => id,
        Err(e) => return usage(e),
    };
    for i in desktop.instances(&id) {
        println!("{}", i.id);
    }
    ExitCode::SUCCESS
}

/// The items of the command line.
fn parse_items(desktop: &Desktop, items: &[String]) -> Result<Vec<item::Item>, String> {
    items
        .iter()
        .map(|i| item::parse(i, desktop.hierarchy()))
        .collect()
}

async fn programs(desktop: &Desktop, items: Vec<String>, options: OfferOptions) -> ExitCode {
    let content = match parse_items(desktop, &items) {
        Ok(c) => c,
        Err(e) => return usage(e),
    };
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    for o in desktop.receivers(&content, options).await {
        let how = match o.route {
            Route::Opcp => "opcp",
            Route::Launch => "launch",
            Route::LaunchAfterSaving => "save",
        };
        let to = &o.destination;
        let line = match (o.kind, &to.target) {
            (ReceiverKind::Target, Some(t)) => {
                // An identifier that does not survive a line of text is not
                // offered: it could not be named back.
                if t.as_str().chars().any(char::is_control) {
                    continue;
                }
                let at = show(
                    &to.program,
                    &Reached {
                        instance: to.instance.clone().unwrap_or_default(),
                        endpoint: to.endpoint.clone(),
                    },
                );
                format!("{at}\t{}\ttarget\t{how}\t{}", neutral(&o.name), t.as_str())
            }
            _ => format!(
                "{}\t{}\tprogram\t{how}",
                to.program.as_str(),
                neutral(&o.name)
            ),
        };
        let _ = writeln!(out, "{line}");
    }
    ExitCode::SUCCESS
}

async fn send(
    desktop: &Desktop,
    to: &str,
    target: Option<String>,
    items: Vec<String>,
    activation: Activation,
) -> ExitCode {
    let mut to = match destination(to) {
        Ok(d) => d,
        Err(e) => return usage(e),
    };
    if let Some(t) = target {
        if to.instance.is_none() {
            return usage("--target needs a destination that names an instance");
        }
        match TargetId::new(t) {
            Ok(t) => to = to.with_target(t),
            Err(e) => return usage(format!("--target: {e}")),
        }
    }
    let content = match parse_items(desktop, &items) {
        Ok(c) => c,
        Err(e) => return usage(e),
    };
    let request = Deliver::new(content).expect("clap requires one item");
    match desktop.deliver(&to, request, activation).await {
        Ok(Outcome::Delivered(_)) => ExitCode::SUCCESS,
        Ok(Outcome::Launched) => {
            eprintln!(
                "opcp: launched {} with the content, without confirmation",
                to.program.as_str()
            );
            ExitCode::from(4)
        }
        Err(e) => failure(&to, e),
    }
}

struct ListenOptions {
    allow_uid: Vec<u32>,
    max_size: Option<u64>,
    accept: Vec<String>,
    once: bool,
    targets: Vec<String>,
    private_targets: Vec<String>,
    part: Vec<String>,
}

/// `ID=NAME` as a target that accepts `accepts`.
fn target_arg(s: &str, accepts: &[MediaRange]) -> Result<Target, String> {
    let (id, name) = s
        .split_once('=')
        .ok_or_else(|| format!("{s:?}: expected ID=NAME"))?;
    let id = TargetId::new(id).map_err(|e| format!("{s:?}: {e}"))?;
    Ok(Target::new(id, name, accepts.to_vec()))
}

async fn listen(desktop: &Desktop, program: &str, options: ListenOptions) -> ExitCode {
    let ListenOptions {
        mut allow_uid,
        max_size,
        accept,
        once,
        targets,
        private_targets,
        part,
    } = options;
    let id = match program_id(program) {
        Ok(id) => id,
        Err(e) => return usage(e),
    };
    if allow_uid.is_empty() {
        allow_uid.push(rustix::process::getuid().as_raw());
    }
    let accepts = match accept
        .iter()
        .map(|r| MediaRange::parse(r))
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(a) if a.is_empty() => vec![MediaRange::Any],
        Ok(a) => a,
        Err(e) => return usage(format!("--accept: {e}")),
    };
    let targets = match targets.iter().map(|t| target_arg(t, &accepts)).collect() {
        Ok(t) => t,
        Err(e) => return usage(format!("--target: {e}")),
    };
    let private = match private_targets
        .iter()
        .map(|t| target_arg(t, &accepts))
        .collect()
    {
        Ok(t) => t,
        Err(e) => return usage(format!("--private-target: {e}")),
    };
    let instance = match desktop.publish(&id) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("opcp: cannot publish {program}: {e}");
            return ExitCode::from(1);
        }
    };
    let taken = Arc::new(Notify::new());
    let printer = Arc::new(Printer {
        allow_uid,
        max_size,
        accepts,
        targets,
        private,
        hierarchy: desktop.hierarchy().clone(),
        taken: taken.clone(),
    });
    eprintln!(
        "opcp: listening as {program}/{} at {}",
        instance.id(),
        instance.path().display()
    );
    // A part: an unlisted endpoint, and the command with OPCP_PARENT set to
    // it.
    let unlisted = if part.is_empty() {
        None
    } else {
        let unlisted = match instance.unlisted() {
            Ok(u) => u,
            Err(e) => {
                eprintln!("opcp: cannot create an unlisted endpoint: {e}");
                return ExitCode::from(1);
            }
        };
        let mut command = std::process::Command::new(&part[0]);
        command.args(&part[1..]);
        unlisted.set_parent(&mut command);
        match command.spawn() {
            Ok(mut child) => {
                std::thread::spawn(move || child.wait());
            }
            Err(e) => {
                eprintln!("opcp: cannot run {}: {e}", part[0]);
                return ExitCode::from(1);
            }
        }
        Some(unlisted)
    };
    let serve_unlisted = async {
        match &unlisted {
            Some(u) => u.serve(printer.clone(), Limits::default()).await,
            None => std::future::pending().await,
        }
    };
    let served = tokio::select! {
        r = instance.serve(printer.clone(), Limits::default()) => r,
        r = serve_unlisted => r,
        _ = tokio::signal::ctrl_c() => Ok(()),
        _ = terminated() => Ok(()),
        _ = taken.notified(), if once => Ok(()),
    };
    // The sockets are removed before they are closed: the unlisted endpoint
    // first.
    drop(unlisted);
    drop(instance);
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("opcp: {e}");
            ExitCode::from(1)
        }
    }
}

async fn terminated() {
    match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        Ok(mut s) => {
            s.recv().await;
        }
        Err(_) => std::future::pending().await,
    }
}

/// A receiver that prints what it takes.
struct Printer {
    allow_uid: Vec<u32>,
    max_size: Option<u64>,
    accepts: Vec<MediaRange>,
    /// Listed through every endpoint.
    targets: Vec<Target>,
    /// Listed only through unlisted endpoints.
    private: Vec<Target>,
    hierarchy: SharedMimeInfo,
    taken: Arc<Notify>,
}

impl Printer {
    /// The targets exposed through the endpoint of the channel.
    fn exposed(&self, via: &Via) -> Vec<Target> {
        let mut out = self.targets.clone();
        if matches!(via, Via::Unlisted(_)) {
            out.extend(self.private.iter().cloned());
        }
        out
    }
}

impl Receiver<Caller, Bytes, OwnedFd> for Printer {
    fn implements(&self, operation: &str) -> bool {
        operation == DELIVER || operation == TARGETS
    }

    async fn targets(&self, caller: &Caller) -> Result<Vec<Target>, Error> {
        Ok(self.exposed(&caller.via))
    }

    fn admit(&self, caller: &Caller, req: &Admission<'_>) -> Result<(), Error> {
        let peer = &caller.peer;
        if !self.allow_uid.contains(&peer.uid) {
            notice(format_args!("{} denied: uid {}", req.operation, peer.uid));
            return Err(Error::denied("user not allowed"));
        }
        if let (Some(max), Some(n)) = (self.max_size, req.declared_size) {
            if n > max {
                notice(format_args!(
                    "{} too large: {n} bytes declared, {max} allowed",
                    req.operation
                ));
                return Err(Error::too_large(format!("at most {max} bytes")));
            }
        }
        Ok(())
    }

    async fn deliver(
        &self,
        caller: &Caller,
        request: Deliver<Bytes, OwnedFd>,
    ) -> Result<(), Error> {
        let exposed = self.exposed(&caller.via);
        request.target_in(&exposed)?;
        // All or nothing: check every item before taking any.
        if let Some(c) = request.content().iter().find(|c| {
            !self
                .accepts
                .iter()
                .any(|r| r.matches_in(c.media_type(), &self.hierarchy))
        }) {
            return Err(Error::not_accepted(format!(
                "{} is not accepted",
                c.media_type()
            )));
        }
        let mut lines = vec![describe(caller, request.target())];
        for (i, c) in request.into_content().into_iter().enumerate() {
            let mut line = format!("  [{i}] {}", c.media_type());
            if let Some(f) = c.filename() {
                line += &format!(" filename={:?}", neutral(f.as_str()));
            }
            if let Some(l) = c.location() {
                line += &format!(" location={}", l.as_str());
            }
            let text = c.media_type().type_() == "text";
            match c.into_bytes() {
                Some(B::Text(t)) => line += &format!(" text: {}", preview(t.as_bytes(), true)),
                Some(B::Data(d)) => {
                    line += &format!(" data ({} bytes): {}", d.len(), preview(&d, text))
                }
                Some(B::Handle(fd)) => {
                    let kind = item::file_kind(&fd);
                    // A handle may be a stream that never ends: read it apart
                    // from the other requests, and only so much of it.
                    let bytes = tokio::task::spawn_blocking(move || {
                        let mut bytes = Vec::new();
                        std::fs::File::from(fd)
                            .take(MAX_HANDLE_READ)
                            .read_to_end(&mut bytes)
                            .map(|_| bytes)
                    })
                    .await
                    .expect("reader panicked")
                    .map_err(|e| Error::failed(format!("reading handle: {e}")))?;
                    line += &format!(
                        " handle ({kind}, {} bytes): {}",
                        bytes.len(),
                        preview(&bytes, text)
                    );
                }
                None => {}
            }
            lines.push(line);
        }
        {
            use std::io::Write;
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{}", lines.join("\n"));
            let _ = out.flush();
        }
        self.taken.notify_one();
        Ok(())
    }
}

/// A notice of the listener on standard error. A closed standard error does
/// not stop the listener.
fn notice(args: std::fmt::Arguments<'_>) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "opcp: {args}");
}

fn describe(caller: &Caller, target: Option<&TargetId>) -> String {
    let peer = &caller.peer;
    let pid = peer.pid.map_or("?".into(), |p| p.to_string());
    let program = match &peer.program {
        Program::Known(id) => id.as_str().to_owned(),
        Program::Unknown => "unknown".into(),
    };
    let exe = peer
        .exe
        .as_ref()
        .map_or("?".into(), |p| p.display().to_string());
    let via = match &caller.via {
        Via::Published => "published".to_owned(),
        Via::Unlisted(key) => format!("unlisted {key}"),
    };
    let target = target.map_or(String::new(), |t| {
        format!(" target {:?}", neutral(t.as_str()))
    });
    format!(
        "deliver from uid {} pid {pid} program {program} exe {exe} via {via}{target}",
        peer.uid
    )
}

/// Untrusted text with control and bidirectional formatting characters
/// escaped.
fn neutral(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
                c.escape_unicode().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

fn preview(bytes: &[u8], text: bool) -> String {
    const MAX: usize = 60;
    if !text {
        return "…".into();
    }
    let s = String::from_utf8_lossy(&bytes[..bytes.len().min(MAX)]);
    let mut out: String = s.escape_debug().collect();
    if bytes.len() > MAX {
        out.push('…');
    }
    format!("\"{out}\"")
}
