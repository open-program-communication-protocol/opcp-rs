//! Terminal to terminal: `opcp listen`, `opcp send`, `opcp instances`,
//! `opcp targets` and `opcp parent` as separate processes, in their own
//! runtime and data directories.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Output, Stdio};
use std::time::{Duration, Instant};

const OPCP: &str = env!("CARGO_BIN_EXE_opcp");

/// Runtime and data directories for one test.
struct World {
    root: PathBuf,
}

impl World {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("opcp-cli-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in [
            "rt",
            "data/opcp/manifests",
            "data/applications",
            "sys/mime",
            "home",
        ] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::set_permissions(root.join("rt"), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(root.join("home"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        std::fs::write(root.join("sys/mime/globs2"), "50:image/png:*.png\n").unwrap();
        Self { root }
    }

    fn opcp(&self) -> Command {
        self.opcp_under(&[])
    }

    /// `opcp` run by `wrapper`, a command and its arguments that take the
    /// command to run last.
    fn opcp_under(&self, wrapper: &[&str]) -> Command {
        let mut c = match wrapper {
            [] => Command::new(OPCP),
            [w, rest @ ..] => {
                let mut c = Command::new(w);
                c.args(rest).arg(OPCP);
                c
            }
        };
        c.env("XDG_RUNTIME_DIR", self.root.join("rt"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_DATA_DIRS", self.root.join("sys"))
            .env("HOME", self.root.join("home"))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("OPCP_PARENT");
        c
    }

    fn listen(&self, program: &str, args: &[&str]) -> Listener {
        self.listen_under(&[], program, args)
    }

    fn listen_under(&self, wrapper: &[&str], program: &str, args: &[&str]) -> Listener {
        let mut child = self
            .opcp_under(wrapper)
            .arg("listen")
            .arg(program)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        let mut err = BufReader::new(child.stderr.take().unwrap());
        err.read_line(&mut line).unwrap();
        let rest = line
            .strip_prefix(&format!("opcp: listening as {program}/"))
            .unwrap_or_else(|| panic!("{line:?}"));
        let instance = rest[..8].to_owned();
        let out = BufReader::new(child.stdout.take().unwrap());
        Listener {
            child,
            out,
            _err: err,
            instance,
        }
    }

    fn send(&self, to: &str, items: &[&str]) -> Output {
        self.opcp()
            .arg("send")
            .arg(to)
            .args(items)
            .output()
            .unwrap()
    }

    fn instances(&self, program: &str) -> Vec<String> {
        let o = self.opcp().args(["instances", program]).output().unwrap();
        ok(&o);
        String::from_utf8(o.stdout)
            .unwrap()
            .lines()
            .map(String::from)
            .collect()
    }
}

struct Listener {
    child: Child,
    out: BufReader<ChildStdout>,
    /// Kept open: the listener writes notices to it.
    _err: BufReader<std::process::ChildStderr>,
    instance: String,
}

impl Listener {
    /// The next delivery printed: its header and `n` item lines.
    fn next(&mut self, n: usize) -> Vec<String> {
        (0..=n)
            .map(|_| {
                let mut l = String::new();
                self.out.read_line(&mut l).unwrap();
                l.trim_end().to_owned()
            })
            .collect()
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn ok(o: &Output) {
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

const APP: &str = "org.example.Listener";

#[test]
fn deliveries_from_terminal_to_terminal() {
    let w = World::new("deliveries");
    let mut l = w.listen(APP, &[]);

    ok(&w.send(APP, &["text:hello from a terminal"]));
    let got = l.next(1);
    assert!(
        got[0].starts_with("deliver from uid ")
            && got[0].contains(" program unknown exe ")
            && got[0].ends_with(&format!("{OPCP} via published")),
        "{got:?}"
    );
    assert_eq!(got[1], r#"  [0] text/plain text: "hello from a terminal""#);

    let pdf = w.root.join("doc.pdf");
    std::fs::write(&pdf, "%PDF-1.7").unwrap();
    ok(&w.send(APP, &[&format!("handle;application/pdf:{}", pdf.display())]));
    let got = l.next(1);
    assert!(
        got[1].starts_with(r#"  [0] application/pdf filename="doc.pdf" location=file:///"#),
        "{got:?}"
    );
    assert!(got[1].ends_with("handle (file, 8 bytes): …"), "{got:?}");

    let mut send = w
        .opcp()
        .arg("send")
        .arg(format!("{APP}/{}", l.instance))
        .arg("handle;text/plain:-")
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    send.stdin
        .take()
        .unwrap()
        .write_all(b"through a pipe")
        .unwrap();
    ok(&send.wait_with_output().unwrap());
    assert_eq!(
        l.next(1)[1],
        r#"  [0] text/plain handle (pipe, 14 bytes): "through a pipe""#
    );

    let png = w.root.join("img.png");
    std::fs::write(&png, vec![0x89u8; 50_000]).unwrap();
    ok(&w.send(
        APP,
        &[&format!("data;image/png:{}", png.display()), "text:caption"],
    ));
    let got = l.next(2);
    assert_eq!(
        got[1],
        r#"  [0] image/png filename="img.png" data (50000 bytes): …"#
    );
    assert_eq!(got[2], r#"  [1] text/plain text: "caption""#);
}

#[test]
fn instances_are_listed_and_removed() {
    let w = World::new("instances");
    assert!(w.instances(APP).is_empty());
    let a = w.listen(APP, &[]);
    std::thread::sleep(Duration::from_millis(20));
    let b = w.listen(APP, &[]);
    assert_eq!(w.instances(APP), [a.instance.clone(), b.instance.clone()]);
    // SIGTERM: the instance removes its socket.
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(a.child.id() as i32).unwrap(),
        rustix::process::Signal::TERM,
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while w.instances(APP).len() != 1 {
        assert!(Instant::now() < deadline, "socket not removed");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(w.instances(APP), std::slice::from_ref(&b.instance));
    let o = w.opcp().args(["instances", "not/valid"]).output().unwrap();
    assert_eq!(o.status.code(), Some(64));
}

#[test]
fn rejections() {
    let w = World::new("rejections");
    let big = w.root.join("big.bin");
    std::fs::write(&big, vec![0u8; 200_000]).unwrap();
    let data = format!("data:{}", big.display());

    let _l = w.listen("org.example.Small", &["--max-size", "100000"]);
    let o = w.send("org.example.Small", &[&data]);
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert!(stderr(&o).starts_with("opcp: too_large"), "{}", stderr(&o));

    let _l = w.listen("org.example.Deny", &["--allow-uid", "4242"]);
    let o = w.send("org.example.Deny", &[&data]);
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert!(stderr(&o).starts_with("opcp: denied"), "{}", stderr(&o));

    let _l = w.listen("org.example.Images", &["--accept", "image/*"]);
    let o = w.send("org.example.Images", &["text:not an image"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(
        stderr(&o).starts_with("opcp: not_accepted"),
        "{}",
        stderr(&o)
    );

    let o = w.send("org.example.Nobody", &["text:x"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(
        stderr(&o).starts_with("opcp: unreachable"),
        "{}",
        stderr(&o)
    );
    let o = w.send("org.example.Images/aaaaaaaa", &["text:x"]);
    assert_eq!(o.status.code(), Some(2));
    for bad in ["no/such/thing", "a b", "org.example.Images/AAAAAAAA"] {
        assert_eq!(w.send(bad, &["text:x"]).status.code(), Some(64), "{bad}");
    }
}

/// A program with a manifest is launched through its desktop entry without
/// content, and the request goes to the instance it publishes.
#[test]
fn launches_with_the_manifest() {
    let w = World::new("launch");
    let id = "org.example.Launched";
    std::fs::write(
        w.root.join(format!("data/opcp/manifests/{id}.json")),
        format!(r#"{{"id":"{id}"}}"#),
    )
    .unwrap();
    std::fs::write(
        w.root.join(format!("data/applications/{id}.desktop")),
        format!(
            "[Desktop Entry]\nType=Application\nName=Launched\nNoDisplay=true\nExec={OPCP} listen {id} --once\n"
        ),
    )
    .unwrap();
    let o = w
        .opcp()
        .args(["send", "--no-launch", id, "text:x"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    ok(&w.send(id, &["text:wake up"]));
    // The launched listener exits after one delivery and removes its socket.
    let deadline = Instant::now() + Duration::from_secs(5);
    while !w.instances(id).is_empty() {
        assert!(Instant::now() < deadline, "launched instance did not end");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A program without a manifest is launched with the content through its
/// desktop entry.
#[test]
fn launches_through_the_registry() {
    let w = World::new("registry");
    let log = w.root.join("viewer.log");
    let script = w.root.join("viewer.sh");
    std::fs::write(
        &script,
        format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n", log.display()),
    )
    .unwrap();
    std::fs::write(
        w.root.join("data/applications/org.example.Viewer.desktop"),
        format!(
            "[Desktop Entry]\nType=Application\nName=Viewer\nExec=/bin/sh {} %U\nMimeType=application/pdf;\n",
            script.display()
        ),
    )
    .unwrap();
    let o = w.send(
        "org.example.Viewer",
        &["location;application/pdf:file:///tmp/x.pdf"],
    );
    assert_eq!(o.status.code(), Some(4), "{}", stderr(&o));
    assert!(stderr(&o).starts_with("opcp: launched org.example.Viewer"));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !Path::new(&log).exists() {
        assert!(Instant::now() < deadline, "not launched");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "/tmp/x.pdf\n");
    // Bytes cannot be passed through the registry.
    assert_eq!(
        w.send("org.example.Viewer", &["text:x"]).status.code(),
        Some(2)
    );
}

/// A desktop entry that runs a script logging its arguments to
/// `<name>.log`.
fn viewer(w: &World, name: &str, mime: &str) -> PathBuf {
    let log = w.root.join(format!("{name}.log"));
    let script = w.root.join(format!("{name}.sh"));
    std::fs::write(
        &script,
        format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n", log.display()),
    )
    .unwrap();
    std::fs::write(
        w.root.join(format!("data/applications/{name}.desktop")),
        format!(
            "[Desktop Entry]\nType=Application\nName={name}\nExec=/bin/sh {} %U\nMimeType={mime};\n",
            script.display()
        ),
    )
    .unwrap();
    log
}

fn wait_for(log: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !log.exists() {
        assert!(Instant::now() < deadline, "not launched");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(50));
    std::fs::read_to_string(log).unwrap()
}

#[test]
fn programs_lists_receivers() {
    let w = World::new("programs");
    viewer(&w, "org.example.Viewer", "image/png");
    viewer(&w, "org.example.Texts", "text/plain");
    std::fs::write(
        w.root.join(format!("data/opcp/manifests/{APP}.json")),
        format!(r#"{{"id":"{APP}","name":"Listener","accepts":["image/*"]}}"#),
    )
    .unwrap();
    let l = w.listen(APP, &["--accept", "image/*", "--target", "board=Board"]);
    let cat = w.root.join("cat.png");
    std::fs::write(&cat, b"\x89PNG").unwrap();
    let file = format!("file:{}", cat.display());
    let programs = |args: &[&str]| {
        let o = w
            .opcp()
            .arg("programs")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        ok(&o);
        lines(&o)
    };
    let listener = format!("{APP}\tListener\tprogram\topcp");
    let viewer_launch = "org.example.Viewer\torg.example.Viewer\tprogram\tlaunch".to_owned();
    assert_eq!(programs(&[&file]), [listener.clone(), viewer_launch]);
    assert_eq!(
        programs(&["--targets", &file]),
        [
            listener.clone(),
            "org.example.Viewer\torg.example.Viewer\tprogram\tlaunch".into(),
            format!("{APP}/{}\tBoard\ttarget\topcp\tboard", l.instance),
        ]
    );
    // Bytes without a file reach the viewer only after saving them.
    assert_eq!(
        programs(&["handle;image/png:-"]),
        std::slice::from_ref(&listener)
    );
    assert_eq!(
        programs(&["--save", "handle;image/png:-"]),
        [
            listener,
            "org.example.Viewer\torg.example.Viewer\tprogram\tsave".into()
        ]
    );
    // Every item must match.
    assert!(programs(&[&file, "text:x"]).is_empty());
    let o = w.opcp().args(["programs", "bad"]).output().unwrap();
    assert_eq!(o.status.code(), Some(64));
}

#[test]
fn send_saves_only_when_asked() {
    let w = World::new("send-save");
    let log = viewer(&w, "org.example.Viewer", "image/png");
    let png = w.root.join("in.png");
    std::fs::write(&png, b"\x89PNG bytes").unwrap();
    let send = |args: &[&str]| {
        w.opcp()
            .arg("send")
            .args(args)
            .stdin(std::fs::File::open(&png).unwrap())
            .output()
            .unwrap()
    };
    let o = send(&["org.example.Viewer", "handle;image/png:-"]);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    let o = send(&["--save", "org.example.Viewer", "handle;image/png:-"]);
    assert_eq!(o.status.code(), Some(4), "{}", stderr(&o));
    // No user-dirs.dirs: the download directory is $HOME.
    let saved = w.root.join("home/content.png");
    assert_eq!(wait_for(&log), format!("{}\n", saved.display()));
    assert_eq!(std::fs::read(&saved).unwrap(), b"\x89PNG bytes");
    let o = send(&["--save", "--no-launch", "org.example.Viewer", "text:x"]);
    assert_eq!(o.status.code(), Some(64));

    // A local file goes by its path, without saving.
    std::fs::remove_file(&log).unwrap();
    let o = send(&["org.example.Viewer", &format!("file:{}", png.display())]);
    assert_eq!(o.status.code(), Some(4), "{}", stderr(&o));
    let real = std::fs::canonicalize(&png).unwrap();
    assert_eq!(wait_for(&log), format!("{}\n", real.display()));
    let home: Vec<_> = std::fs::read_dir(w.root.join("home")).unwrap().collect();
    assert_eq!(home.len(), 1);
}

fn lines(o: &Output) -> Vec<String> {
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .map(String::from)
        .collect()
}

#[test]
fn targets_are_listed_and_delivered_to() {
    let w = World::new("targets");
    let mut l = w.listen(
        APP,
        &[
            "--accept",
            "text/*",
            "--target",
            "shared=Shared panel",
            "--private-target",
            "secret=Secret",
        ],
    );
    let at = format!("{APP}/{}", l.instance);

    // Through the published endpoint, the private target is not listed.
    let o = w.opcp().args(["targets", APP]).output().unwrap();
    ok(&o);
    assert_eq!(lines(&o), [format!("{at}\tshared\tShared panel\ttext/*")]);

    ok(&w.send(&at, &["--target", "shared", "text:to the panel"]));
    let got = l.next(1);
    assert!(
        got[0].ends_with(r#" via published target "shared""#),
        "{got:?}"
    );
    assert_eq!(got[1], r#"  [0] text/plain text: "to the panel""#);

    // Not exposed through the published endpoint: `not_found`.
    let o = w.send(&at, &["--target", "secret", "text:x"]);
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert!(stderr(&o).starts_with("opcp: not_found"), "{}", stderr(&o));
    let o = w.send(APP, &["--target", "shared", "text:x"]);
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    for bad in [
        format!("{at}.x"),
        format!("{at}.ABCDEFGH"),
        format!("{APP}/x.y"),
    ] {
        let o = w.opcp().args(["targets", &bad]).output().unwrap();
        assert_eq!(o.status.code(), Some(64), "{bad}: {}", stderr(&o));
    }
    // Through an unlisted endpoint that does not exist: unreachable.
    let o = w
        .opcp()
        .args(["targets", &format!("{at}.aaaaaaaa")])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    let o = w
        .opcp()
        .args(["targets", "--no-launch", "org.example.Nobody"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
}

/// A part of an instance, launched with `OPCP_PARENT`, reaches that
/// instance through its unlisted endpoint, even when another instance of the
/// same program started first.
#[test]
fn parts_reach_their_instance() {
    let w = World::new("parts");
    let mut first = w.listen(APP, &[]);
    std::thread::sleep(Duration::from_millis(20));
    let script = format!(
        "'{OPCP}' parent > '{root}/parent.txt'; \
         '{OPCP}' targets {APP} > '{root}/targets.txt'; \
         '{OPCP}' send \"$('{OPCP}' parent)\" --target secret text:from-the-part; \
         '{OPCP}' send {APP} text:plain",
        root = w.root.display()
    );
    let mut second = w.listen(
        APP,
        &[
            "--private-target",
            "secret=Secret",
            "--",
            "/bin/sh",
            "-c",
            &script,
        ],
    );
    let got = second.next(1);
    let key_line = &got[0];
    assert!(
        key_line.contains(" via unlisted ") && key_line.ends_with(r#" target "secret""#),
        "{got:?}"
    );
    assert_eq!(got[1], r#"  [0] text/plain text: "from-the-part""#);
    let got = second.next(1);
    assert!(
        got[0].contains(" via unlisted ") && !got[0].contains(" target \""),
        "{got:?}"
    );
    assert_eq!(got[1], r#"  [0] text/plain text: "plain""#);

    let parent = std::fs::read_to_string(w.root.join("parent.txt")).unwrap();
    let prefix = format!("{APP}/{}.", second.instance);
    assert!(
        parent.starts_with(&prefix) && parent.len() == prefix.len() + 9,
        "{parent:?}"
    );
    let targets = std::fs::read_to_string(w.root.join("targets.txt")).unwrap();
    assert_eq!(
        targets,
        format!("{}\tsecret\tSecret\t*/*\n", parent.trim_end())
    );

    // Without `OPCP_PARENT`, the first started gets it.
    ok(&w.send(APP, &["text:outside"]));
    assert!(first.next(1)[0].ends_with(" via published"));
    let o = w.opcp().arg("parent").output().unwrap();
    assert_eq!(o.status.code(), Some(1));
    // A value that does not pass the checks is ignored.
    let o = w
        .opcp()
        .arg("parent")
        .env(
            "OPCP_PARENT",
            w.root.join("rt/opcp").join(APP).join(&first.instance),
        )
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
}

/// A program that `opcp send` launches is not a part of anything: it does
/// not get `OPCP_PARENT`.
#[test]
fn launched_programs_do_not_get_opcp_parent() {
    let w = World::new("no-parent");
    let log = w.root.join("env.log");
    let script = w.root.join("viewer.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '[%s] %s\\n' \"$OPCP_PARENT\" \"$*\" >> '{}'\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::write(
        w.root.join("data/applications/org.example.Viewer.desktop"),
        format!(
            "[Desktop Entry]\nType=Application\nName=Viewer\nExec=/bin/sh {} %U\nMimeType=application/pdf;\n",
            script.display()
        ),
    )
    .unwrap();
    let parent = w.root.join("rt/opcp/org.example.Mosaic/aaaaaaaa.bbbbbbbb");
    let o = w
        .opcp()
        .args([
            "send",
            "org.example.Viewer",
            "location;application/pdf:file:///x.pdf",
        ])
        .env("OPCP_PARENT", &parent)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(4), "{}", stderr(&o));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !log.exists() {
        assert!(Instant::now() < deadline, "not launched");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "[] /x.pdf\n");
}

#[test]
fn programs_offers_duplicates_as_one_and_no_terminal_entries() {
    let w = World::new("programs-dup");
    let apps = w.root.join("data/applications");
    let chrome = "[Desktop Entry]\nType=Application\nName=Google Chrome\nExec=/bin/true %U\nMimeType=image/png;\n";
    std::fs::write(apps.join("google-chrome.desktop"), chrome).unwrap();
    std::fs::write(
        apps.join("com.google.Chrome.desktop"),
        format!("{chrome}NoDisplay=true\n"),
    )
    .unwrap();
    std::fs::write(
        apps.join("vim.desktop"),
        "[Desktop Entry]\nType=Application\nName=Vim\nExec=vim %F\nTerminal=true\nMimeType=image/png;\n",
    )
    .unwrap();
    let cat = w.root.join("cat.png");
    std::fs::write(&cat, b"\x89PNG").unwrap();
    let o = w
        .opcp()
        .args(["programs", &format!("file:{}", cat.display())])
        .output()
        .unwrap();
    ok(&o);
    assert_eq!(lines(&o), ["google-chrome\tGoogle Chrome\tprogram\tlaunch"]);
}

fn manifest_file(w: &World, id: &str) -> PathBuf {
    let path = w.root.join(format!("{id}.manifest.json"));
    std::fs::write(
        &path,
        format!(r#"{{"id": "{id}", "accepts": ["*/*"], "operations": [{{"name": "echo"}}, {{"name": "busy"}}, {{"name": "gone"}}]}}"#),
    )
    .unwrap();
    path
}

/// `listen --fail` answers a program operation with a code of the program
/// or of the core, and `call` reports it.
#[test]
fn listen_answers_program_errors() {
    let w = World::new("fail");
    let m = manifest_file(&w, APP);
    let _l = w.listen(
        APP,
        &[
            "--manifest",
            m.to_str().unwrap(),
            "--reply",
            r#"echo={"ok":true}"#,
            "--fail",
            "busy=org.example.busy:try later",
            "--fail",
            "gone=not_found",
        ],
    );
    let call = |op: &str| {
        w.opcp()
            .args(["call", "--no-launch", APP, op])
            .output()
            .unwrap()
    };
    let o = call("echo");
    ok(&o);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&o.stdout).unwrap(),
        serde_json::json!({"ok": true})
    );
    let o = call("busy");
    assert_eq!(o.status.code(), Some(1));
    assert!(
        stderr(&o).contains("org.example.busy: try later"),
        "{}",
        stderr(&o)
    );
    let o = call("gone");
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("not_found"), "{}", stderr(&o));
    for bad in ["busy=_x", "busy=unsupported_version", "nosuch=failed"] {
        let o = w
            .opcp()
            .args([
                "listen",
                APP,
                "--manifest",
                m.to_str().unwrap(),
                "--fail",
                bad,
            ])
            .output()
            .unwrap();
        assert_eq!(o.status.code(), Some(64), "{bad}");
    }
}

/// A new user and PID namespace, where the peer outside has PID 0.
/// `--kill-child`, so that killing `unshare` ends the command too.
const OTHER_PID_NS: &[&str] = &[
    "unshare",
    "-U",
    "-r",
    "-p",
    "-f",
    "--kill-child",
    "--mount-proc",
];

fn can_unshare() -> bool {
    Command::new(OTHER_PID_NS[0])
        .args(&OTHER_PID_NS[1..])
        .arg("true")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Across PID namespaces each side sees the other with PID 0: the user
/// still comes from the socket and only the process cannot be read. The
/// receiver allows `describe`, `targets` and `deliver` and denies program
/// operations; the sender takes the program of the receiver from its
/// directory.
#[test]
fn peers_in_another_pid_namespace() {
    if !can_unshare() {
        eprintln!("skipped: cannot unshare a PID namespace");
        return;
    }
    let w = World::new("pidns");
    let m = manifest_file(&w, APP);
    let mut l = w.listen_under(
        OTHER_PID_NS,
        APP,
        &["--manifest", m.to_str().unwrap(), "--target", "t1=One"],
    );
    let o = w.send(&format!("{APP}/{}", l.instance), &["text:hi"]);
    ok(&o);
    assert!(l.next(1)[0].contains("pid ?"));
    for args in [&["describe", "--no-launch", APP][..], &["targets", APP]] {
        let o = w.opcp().args(args).output().unwrap();
        ok(&o);
    }
    let o = w
        .opcp()
        .args(["call", "--no-launch", APP, "echo"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("denied"), "{}", stderr(&o));
    drop(l);

    // The sender in the other namespace, the receiver here.
    let mut l = w.listen(APP, &[]);
    let o = w
        .opcp_under(OTHER_PID_NS)
        .args([
            "send",
            "--no-launch",
            &format!("{APP}/{}", l.instance),
            "text:hi",
        ])
        .output()
        .unwrap();
    ok(&o);
    assert_eq!(l.next(1)[1], "  [0] text/plain text: \"hi\"");
}
