//! Launching programs: with `exec`, and through the native registry with
//! and without content.

use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

use std::os::fd::OwnedFd;
use std::path::PathBuf;

use bytes::Bytes as Bytes_;

use opcp_core::save::{Passing, passing};
use opcp_core::{Bytes, Content, Location, MediaType, Passable, TypeHierarchy};

use super::dbus;
use super::entry::DesktopEntry;
use super::env::Env;
use super::mime::SharedMimeInfo;
use super::save::{self, SaveDir};

/// Stands for the location of a file not saved yet.
const UNSAVED: &str = "file:///unsaved";

/// Runs `argv` without a shell, detached from this process's input and
/// output and in its own process group, without `OPCP_PARENT`: the program
/// launched is not a part of this process. The child is reaped by a thread.
pub fn spawn(env: &Env, argv: &[OsString]) -> io::Result<()> {
    let first = argv
        .first()
        .and_then(|a| a.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no program"))?;
    let program = env
        .find_executable(first)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("{first}: not found")))?;
    let mut command = Command::new(program);
    super::instance::clear_parent(&mut command);
    let mut child = command
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Launches a program that has a manifest, through its desktop entry
/// without content.
pub async fn with_manifest(env: &Env, entry: &DesktopEntry) -> bool {
    if entry.dbus_activatable() {
        return dbus::activate(env, &entry.id).await;
    }
    if entry.terminal() {
        return false;
    }
    let Some(exec) = entry.exec() else {
        return false;
    };
    let argv = exec.expand(&[], &entry.fields(env.locale.as_deref()));
    spawn(env, &argv).is_ok()
}

/// What a content item is passed as.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Arg {
    /// A local file: its path, and its URI for `Open`.
    File(OsString, String),
    Uri(String),
}

/// The path of a `file` URI without host or with `localhost`.
pub(crate) fn file_path(uri: &str) -> Option<OsString> {
    let rest = uri.split_once(':')?.1;
    let rest = rest.split(['?', '#']).next()?;
    let path = match rest.strip_prefix("//") {
        Some(r) => {
            let (host, path) = r.split_at(r.find('/')?);
            if !(host.is_empty() || host.eq_ignore_ascii_case("localhost")) {
                return None;
            }
            path
        }
        None => rest,
    };
    if !path.starts_with('/') {
        return None;
    }
    let b = path.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    if out.contains(&0) {
        return None;
    }
    Some(OsString::from_vec(out))
}

/// The URIs of a `text/uri-list`: lines that are not comments.
fn uri_list(text: &str) -> Vec<&str> {
    text.split('\n')
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect()
}

/// How each content item would be passed to the program of `entry`, or
/// `None` when some item cannot be passed through its desktop entry.
fn args<D, H>(
    entry: &DesktopEntry,
    content: &[Content<D, H>],
    hierarchy: &dyn TypeHierarchy,
) -> Option<Vec<Arg>> {
    let mimes = entry.mime_types();
    let handles = |mt: &MediaType| mimes.iter().any(|r| r.matches_in(mt, hierarchy));
    let schemes: Vec<String> = mimes
        .iter()
        .filter_map(|r| match r {
            opcp_core::MediaRange::Exact(t, s) if t == "x-scheme-handler" => Some(s.clone()),
            _ => None,
        })
        .collect();
    let mut out = Vec::new();
    for c in content {
        let mt = c.media_type();
        if mt.essence() == "text/uri-list" {
            let Some(Bytes::Text(text)) = c.bytes() else {
                return None;
            };
            let uris = uri_list(text);
            if uris.is_empty() {
                return None;
            }
            for u in uris {
                let loc = Location::new(u).ok()?;
                if !schemes.contains(&loc.scheme()) {
                    return None;
                }
                out.push(Arg::Uri(u.to_owned()));
            }
            continue;
        }
        let loc = c.location()?;
        if c.bytes().is_some() || !handles(mt) {
            return None;
        }
        if loc.scheme() == "file" {
            out.push(Arg::File(file_path(loc.as_str())?, loc.as_str().to_owned()));
        } else {
            out.push(Arg::Uri(loc.as_str().to_owned()));
        }
    }
    Some(out)
}

/// A view of a content item without its bytes' holders, to decide how it
/// is passed.
fn view<D, H>(c: &Content<D, H>) -> Content<(), ()> {
    let bytes = c.bytes().map(|b| match b {
        Bytes::Text(t) => Bytes::Text(t.clone()),
        Bytes::Data(_) => Bytes::Data(()),
        Bytes::Handle(_) => Bytes::Handle(()),
    });
    let v = Content::new(c.media_type().clone(), c.location().cloned(), bytes)
        .expect("a valid item stays valid");
    match c.filename() {
        Some(f) => v.with_filename(f.clone()),
        None => v,
    }
}

/// How each item is passed, with `save` or not, and whether the items can
/// all be passed through `entry` that way: the items as they would be
/// passed, with [`UNSAVED`] standing for the files not saved yet.
fn plan(
    entry: &DesktopEntry,
    content: &[Content<Bytes_, OwnedFd>],
    hierarchy: &dyn TypeHierarchy,
    save: bool,
) -> Option<Vec<Passing>> {
    let how: Vec<Passing> = content
        .iter()
        .map(|c| passing(c, save::bytes_at_location(c), save))
        .collect();
    let views: Vec<Content<(), ()>> = content
        .iter()
        .zip(&how)
        .map(|(c, p)| match p {
            Passing::AsIs => view(c),
            Passing::WithoutBytes => view(c).without_bytes(),
            Passing::Saved => view(c).saved_at(Location::new(UNSAVED).expect("valid")),
        })
        .collect();
    args(entry, &views, hierarchy)?;
    Some(how)
}

/// Whether the content can be passed to the program of `entry` through the
/// native registry: directly, or only after saving some item to a file in
/// the download directory, when `save`.
pub fn passable(
    env: &Env,
    entry: &DesktopEntry,
    content: &[Content<Bytes_, OwnedFd>],
    hierarchy: &dyn TypeHierarchy,
    save: bool,
) -> Passable {
    if launchable(entry) && plan(entry, content, hierarchy, false).is_some() {
        return Passable::Directly;
    }
    if save
        && launchable(entry)
        && plan(entry, content, hierarchy, true).is_some()
        && SaveDir::open(env).is_ok()
    {
        return Passable::AfterSaving;
    }
    Passable::No
}

/// Whether the entry can be launched with content at all: with `Open`, or
/// with a field code for files or URLs in `Exec`.
fn launchable(entry: &DesktopEntry) -> bool {
    entry.dbus_activatable()
        || (!entry.terminal() && entry.exec().and_then(|e| e.file_code()).is_some())
}

/// Whether a program that has a manifest without `exec` can be launched
/// through `entry`, without content: with `Activate`, or with its `Exec`
/// when it is not `Terminal`.
pub fn launchable_without_content(entry: &DesktopEntry) -> bool {
    entry.dbus_activatable() || (!entry.terminal() && entry.exec().is_some())
}

/// Launches a program without a manifest with the content, through its
/// desktop entry: with `Open` when it is `DBusActivatable`, whether or not
/// it has `Exec`, and otherwise through the field code of `Exec`. The bytes
/// of an item that are the content at its `location` are dropped; with
/// `save`, other bytes are saved first to files in the download directory,
/// of at most `limit` bytes each, which are not removed once the program is
/// launched with them. `false` when some item cannot be passed that way, or
/// the launch fails, even after launching with part of the content.
pub async fn with_content(
    env: &Env,
    entry: &DesktopEntry,
    content: &[Content<Bytes_, OwnedFd>],
    mime: &SharedMimeInfo,
    save: Option<u64>,
) -> bool {
    let Some(how) = plan(entry, content, mime, save.is_some()) else {
        return false;
    };
    let mut items: Vec<Content<(), ()>> = Vec::with_capacity(content.len());
    let mut saved: Vec<PathBuf> = Vec::new();
    let mut dir = None;
    for (c, p) in content.iter().zip(&how) {
        let item = match p {
            Passing::AsIs => view(c),
            Passing::WithoutBytes => view(c).without_bytes(),
            Passing::Saved => {
                let limit = save.expect("saved only with save");
                if dir.is_none() {
                    dir = SaveDir::open(env).ok();
                }
                let location = dir
                    .as_ref()
                    .and_then(|d| save::save_item(d, c, mime, limit).ok())
                    .inspect(|p| saved.push(p.clone()))
                    .and_then(|p| save::file_uri(&p))
                    .and_then(|u| Location::new(u).ok());
                let Some(location) = location else {
                    // Nothing was launched with them yet.
                    for p in &saved {
                        let _ = std::fs::remove_file(p);
                    }
                    return false;
                };
                view(c).saved_at(location)
            }
        };
        items.push(item);
    }
    launch_items(env, entry, &items, mime).await
}

async fn launch_items(
    env: &Env,
    entry: &DesktopEntry,
    content: &[Content<(), ()>],
    hierarchy: &(dyn TypeHierarchy + Sync),
) -> bool {
    let Some(args) = args(entry, content, hierarchy) else {
        return false;
    };
    if entry.dbus_activatable() {
        let uris: Vec<String> = args
            .into_iter()
            .map(|a| match a {
                Arg::File(_, uri) | Arg::Uri(uri) => uri,
            })
            .collect();
        return dbus::open(env, &entry.id, &uris).await;
    }
    // The `Exec` of a `Terminal` entry is not expanded.
    if entry.terminal() {
        return false;
    }
    let Some(exec) = entry.exec() else {
        return false;
    };
    let Some(code) = exec.file_code() else {
        return false;
    };
    // %f and %F take only files.
    if (code == 'f' || code == 'F') && args.iter().any(|a| matches!(a, Arg::Uri(_))) {
        return false;
    }
    let values: Vec<OsString> = args
        .into_iter()
        .map(|a| match a {
            Arg::File(path, _) => path,
            Arg::Uri(uri) => uri.into(),
        })
        .collect();
    let fields = entry.fields(env.locale.as_deref());
    if code == 'F' || code == 'U' {
        return spawn(env, &exec.expand(&values, &fields)).is_ok();
    }
    // One launch per path or URI for %f and %u; stops at the first that
    // fails, which leaves the content passed so far with the program.
    values
        .iter()
        .all(|v| spawn(env, &exec.expand(std::slice::from_ref(v), &fields)).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use opcp_core::NoHierarchy;

    #[test]
    fn terminal_entries_are_not_expanded() {
        let e = |body: &str| {
            DesktopEntry::parse(
                "org.example.App",
                "/x.desktop".into(),
                &format!("[Desktop Entry]\nType=Application\nExec=vim %F\n{body}"),
            )
            .unwrap()
        };
        assert!(launchable(&e("")));
        assert!(launchable_without_content(&e("")));
        assert!(!launchable(&e("Terminal=true\n")));
        assert!(!launchable_without_content(&e("Terminal=true\n")));
        // Through D-Bus, no terminal is needed.
        let dbus = e("Terminal=true\nDBusActivatable=true\n");
        assert!(launchable(&dbus) && launchable_without_content(&dbus));
    }

    #[test]
    fn file_uris() {
        let p = |s| file_path(s).map(|o| o.into_string().unwrap());
        assert_eq!(p("file:///tmp/a%20b.txt").as_deref(), Some("/tmp/a b.txt"));
        assert_eq!(p("file://localhost/tmp/a").as_deref(), Some("/tmp/a"));
        assert_eq!(p("file:/tmp/a").as_deref(), Some("/tmp/a"));
        assert_eq!(p("file:///a.pdf#page=3").as_deref(), Some("/a.pdf"));
        assert_eq!(p("file://host/tmp/a"), None);
        assert_eq!(p("file:///a%00b"), None);
        assert_eq!(p("file:///a%2"), None);
        assert_eq!(
            file_path("file:///%C3%A9%FF").unwrap().into_vec(),
            b"/\xc3\xa9\xff".to_vec()
        );
    }

    #[test]
    fn uri_lists() {
        assert_eq!(
            uri_list("# comment\r\nhttps://a/\r\n\r\nmailto:b@c\n"),
            ["https://a/", "mailto:b@c"]
        );
    }

    fn entry(mime: &str) -> DesktopEntry {
        DesktopEntry::parse(
            "org.example.App",
            "/x.desktop".into(),
            &format!("[Desktop Entry]\nType=Application\nExec=app %U\nMimeType={mime}\n"),
        )
        .unwrap()
    }

    type C = Content<(), ()>;

    fn at(mt: &str, uri: &str) -> C {
        C::new(
            MediaType::parse(mt).unwrap(),
            Some(Location::new(uri).unwrap()),
            None,
        )
        .unwrap()
    }

    #[test]
    fn which_items_can_be_passed() {
        let e = entry("image/png;inode/directory;x-scheme-handler/https;");
        let ok = |c: &[C]| args(&e, c, &NoHierarchy);
        assert_eq!(
            ok(&[
                at("image/png", "file:///a.png"),
                at("image/png", "https://x/b.png")
            ]),
            Some(vec![
                Arg::File("/a.png".into(), "file:///a.png".into()),
                Arg::Uri("https://x/b.png".into())
            ])
        );
        assert!(ok(&[at("inode/directory", "file:///home")]).is_some());
        let links = C::text(
            MediaType::parse("text/uri-list").unwrap(),
            "https://a/\nhttps://b/",
        )
        .unwrap();
        assert_eq!(
            ok(&[links]),
            Some(vec![
                Arg::Uri("https://a/".into()),
                Arg::Uri("https://b/".into())
            ])
        );
        // Not in MimeType, with bytes, without location, or another scheme.
        assert!(ok(&[at("image/jpeg", "file:///a.jpg")]).is_none());
        let with_bytes = C::new(
            MediaType::parse("image/png").unwrap(),
            Some(Location::new("file:///a.png").unwrap()),
            Some(Bytes::Text("x".into())),
        )
        .unwrap();
        assert!(ok(&[with_bytes]).is_none());
        assert!(ok(&[C::text(MediaType::parse("image/png").unwrap(), "x").unwrap()]).is_none());
        let mailto = C::text(MediaType::parse("text/uri-list").unwrap(), "mailto:a@b").unwrap();
        assert!(ok(&[mailto]).is_none());
        assert!(ok(&[at("image/png", "file://host/a.png")]).is_none());
    }
}
