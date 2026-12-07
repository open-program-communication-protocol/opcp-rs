//! Desktop entries: the native registry on Linux.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use opcp_core::MediaRange;

use super::env::Env;
use super::exec::{Exec, Fields};
use super::keyfile::{self, KeyFile};

const GROUP: &str = "Desktop Entry";

/// A desktop entry of type `Application` that is not `Hidden`; when it is
/// located, entries whose `TryExec` names no executable file are skipped.
#[derive(Debug, Clone)]
pub struct DesktopEntry {
    /// The desktop file ID without `.desktop`.
    pub id: String,
    pub path: PathBuf,
    kf: KeyFile,
}

/// The paths, relative to an `applications` directory, that have this
/// desktop file ID: each `-` may stand for a `/`.
fn relative_paths(id: &str) -> Vec<PathBuf> {
    let hyphens: Vec<usize> = id.match_indices('-').map(|(i, _)| i).collect();
    let n = hyphens.len().min(8);
    (0..1u32 << n)
        .map(|mask| {
            let mut s = id.as_bytes().to_vec();
            for (bit, &i) in hyphens.iter().take(n).enumerate() {
                if mask & (1 << bit) != 0 {
                    s[i] = b'/';
                }
            }
            PathBuf::from(format!("{}.desktop", String::from_utf8(s).expect("ascii")))
        })
        .collect()
}

impl DesktopEntry {
    /// The entry of program `id` in the native registry: the first desktop
    /// file with that ID in the data directories, when it is of type
    /// `Application` and not `Hidden`, skipping those whose `TryExec` names
    /// no executable file.
    pub fn locate(env: &Env, id: &str) -> Option<Self> {
        // A desktop file ID without the syntax of a program identifier is
        // not in the native registry.
        if !super::program::is_valid(id) {
            return None;
        }
        for dir in env.data_search() {
            let apps = dir.join("applications");
            for rel in relative_paths(id) {
                let path = apps.join(rel);
                let Ok(text) = std::fs::read_to_string(&path) else {
                    continue;
                };
                let entry = Self::parse(id, path, &text)?;
                // A `TryExec` that names no executable file skips the entry:
                // the next one with this ID is considered.
                if entry.try_exec().is_some_and(|t| !env.is_executable(&t)) {
                    continue;
                }
                return Some(entry);
            }
        }
        None
    }

    /// The desktop file IDs, without `.desktop`, of the desktop files in the
    /// `applications` directory of every data directory, sorted. Whether
    /// each is in the native registry is decided by [`DesktopEntry::locate`].
    pub fn ids(env: &Env) -> BTreeSet<String> {
        fn walk(dir: &Path, prefix: &str, out: &mut BTreeSet<String>, depth: usize) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for e in entries.filter_map(Result::ok) {
                let Ok(name) = e.file_name().into_string() else {
                    continue;
                };
                let Ok(t) = e.file_type() else { continue };
                let path = e.path();
                let is_dir = t.is_dir() || (t.is_symlink() && path.is_dir());
                if is_dir && depth < 8 {
                    walk(&path, &format!("{prefix}{name}-"), out, depth + 1);
                } else if let Some(stem) = name.strip_suffix(".desktop") {
                    out.insert(format!("{prefix}{stem}"));
                }
            }
        }
        let mut out = BTreeSet::new();
        for dir in env.data_search() {
            walk(&dir.join("applications"), "", &mut out, 0);
        }
        out
    }

    fn try_exec(&self) -> Option<String> {
        self.string("TryExec")
    }

    pub fn parse(id: &str, path: PathBuf, text: &str) -> Option<Self> {
        let kf = KeyFile::parse(text)?;
        if kf.first_group() != Some(GROUP) {
            return None;
        }
        let e = Self {
            id: id.to_owned(),
            path,
            kf,
        };
        (e.string("Type").as_deref() == Some("Application") && !e.boolean("Hidden")).then_some(e)
    }

    fn raw(&self, key: &str) -> Option<&str> {
        self.kf.get(GROUP, key)
    }
    fn string(&self, key: &str) -> Option<String> {
        self.raw(key).map(keyfile::unescape)
    }
    fn boolean(&self, key: &str) -> bool {
        self.raw(key) == Some("true")
    }

    /// The localized value of `key` for `locale`
    /// (`lang_COUNTRY.ENCODING@MODIFIER`).
    pub fn localized(&self, key: &str, locale: Option<&str>) -> Option<String> {
        let candidates = locale.map(locale_candidates).unwrap_or_default();
        candidates
            .iter()
            .find_map(|l| self.string(&format!("{key}[{l}]")))
            .or_else(|| self.string(key))
    }

    /// The localized `Name`.
    pub fn name(&self, locale: Option<&str>) -> Option<String> {
        self.localized("Name", locale)
    }

    pub fn exec(&self) -> Option<Exec> {
        Exec::parse(&self.string("Exec")?)
    }

    pub fn mime_types(&self) -> Vec<MediaRange> {
        self.raw("MimeType")
            .map(keyfile::list)
            .unwrap_or_default()
            .iter()
            .filter_map(|m| MediaRange::parse(m).ok())
            .collect()
    }

    /// The media ranges that the entry declares: the entries of `MimeType`,
    /// and `text/uri-list` when one of them is `x-scheme-handler/<scheme>`.
    pub fn ranges(&self) -> Vec<MediaRange> {
        let mut out = self.mime_types();
        let schemes = out
            .iter()
            .any(|r| matches!(r, MediaRange::Exact(t, _) if t == "x-scheme-handler"));
        let uri_list = MediaRange::parse("text/uri-list").expect("valid");
        if schemes && !out.contains(&uri_list) {
            out.push(uri_list);
        }
        out
    }

    /// Whether `Terminal` is `true`: its `Exec` is not expanded.
    pub fn terminal(&self) -> bool {
        self.boolean("Terminal")
    }

    /// Whether `NoDisplay` is `true`.
    pub fn no_display(&self) -> bool {
        self.boolean("NoDisplay")
    }

    /// The value of a key of the `Desktop Entry` group, as written.
    pub fn raw_value(&self, key: &str) -> Option<&str> {
        self.raw(key)
    }

    pub fn dbus_activatable(&self) -> bool {
        self.boolean("DBusActivatable")
    }

    /// What `%i`, `%c` and `%k` expand to.
    pub fn fields(&self, locale: Option<&str>) -> Fields {
        Fields {
            icon: self.string("Icon"),
            name: self.name(locale),
            location: Some(self.path.to_string_lossy().into_owned()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// `lang_COUNTRY@MODIFIER`, `lang_COUNTRY`, `lang@MODIFIER`, `lang`, in
/// that order, from a locale with its encoding removed.
fn locale_candidates(locale: &str) -> Vec<String> {
    if locale == "C" || locale == "POSIX" || locale.starts_with("C.") {
        return Vec::new();
    }
    let (rest, modifier) = match locale.split_once('@') {
        Some((r, m)) => (r, Some(m)),
        None => (locale, None),
    };
    let rest = rest.split_once('.').map_or(rest, |(r, _)| r);
    let (lang, country) = match rest.split_once('_') {
        Some((l, c)) => (l, Some(c)),
        None => (rest, None),
    };
    let mut out = Vec::new();
    if let (Some(c), Some(m)) = (country, modifier) {
        out.push(format!("{lang}_{c}@{m}"));
    }
    if let Some(c) = country {
        out.push(format!("{lang}_{c}"));
    }
    if let Some(m) = modifier {
        out.push(format!("{lang}@{m}"));
    }
    out.push(lang.to_owned());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(text: &str) -> Option<DesktopEntry> {
        DesktopEntry::parse("org.example.App", "/x.desktop".into(), text)
    }

    #[test]
    fn registry_rules() {
        let ok = "[Desktop Entry]\nType=Application\nName=App\nExec=app %U\n";
        assert!(entry(ok).is_some());
        assert!(entry("[Desktop Entry]\nType=Link\nName=L\nURL=x\n").is_none());
        assert!(entry(&format!("{ok}Hidden=true\n")).is_none());
        assert!(entry(&format!("{ok}Hidden=false\n")).is_some());
        assert!(entry("[Other]\nX=1\n[Desktop Entry]\nType=Application\n").is_none());
        let e = entry(&format!(
            "{ok}MimeType=text/plain;image/*;bad;\nDBusActivatable=true\n"
        ))
        .unwrap();
        assert_eq!(e.mime_types().len(), 2);
        assert_eq!(e.ranges().len(), 2);
        let links = entry(&format!(
            "{ok}MimeType=text/html;x-scheme-handler/https;x-scheme-handler/http;\n"
        ))
        .unwrap();
        let r: Vec<String> = links.ranges().iter().map(|r| r.to_string()).collect();
        assert_eq!(
            r,
            [
                "text/html",
                "x-scheme-handler/https",
                "x-scheme-handler/http",
                "text/uri-list"
            ]
        );
        assert!(e.dbus_activatable());
        assert!(!e.terminal() && !e.no_display());
        let t = entry(&format!("{ok}Terminal=true\nNoDisplay=true\n")).unwrap();
        assert!(t.terminal() && t.no_display());
        assert_eq!(e.exec().unwrap().file_code(), Some('U'));
    }

    #[test]
    fn localized_names() {
        let e = entry(
            "[Desktop Entry]\nType=Application\nName=Files\nName[es]=Archivos\nName[es_AR]=Archivos AR\nName[sr@latin]=Datoteke\n",
        )
        .unwrap();
        assert_eq!(e.name(None).unwrap(), "Files");
        assert_eq!(e.name(Some("C")).unwrap(), "Files");
        assert_eq!(e.name(Some("es_ES.UTF-8")).unwrap(), "Archivos");
        assert_eq!(e.name(Some("es_AR.UTF-8")).unwrap(), "Archivos AR");
        assert_eq!(e.name(Some("sr_RS@latin")).unwrap(), "Datoteke");
        assert_eq!(e.name(Some("de_DE")).unwrap(), "Files");
        assert_eq!(
            locale_candidates("sr_RS.UTF-8@latin"),
            ["sr_RS@latin", "sr_RS", "sr@latin", "sr"]
        );
    }

    #[test]
    fn located_by_precedence_and_id() {
        let root = std::env::temp_dir().join(format!("opcp-entry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (home, sys) = (root.join("home"), root.join("sys"));
        std::fs::create_dir_all(home.join("applications")).unwrap();
        std::fs::create_dir_all(sys.join("applications/kde4")).unwrap();
        let env = Env {
            data_home: Some(home.clone()),
            data_dirs: vec![sys.clone()],
            ..Env::from_process()
        };
        let app = |name: &str| format!("[Desktop Entry]\nType=Application\nName={name}\nExec=x\n");
        std::fs::write(sys.join("applications/kde4/kate.desktop"), app("Kate")).unwrap();
        std::fs::write(
            sys.join("applications/org.example.App.desktop"),
            app("System"),
        )
        .unwrap();
        assert_eq!(
            DesktopEntry::locate(&env, "kde4-kate")
                .unwrap()
                .name(None)
                .unwrap(),
            "Kate"
        );
        assert_eq!(
            DesktopEntry::locate(&env, "org.example.App")
                .unwrap()
                .name(None)
                .unwrap(),
            "System"
        );
        // The user's entry wins, also when it hides the program.
        std::fs::write(
            home.join("applications/org.example.App.desktop"),
            app("User"),
        )
        .unwrap();
        assert_eq!(
            DesktopEntry::locate(&env, "org.example.App")
                .unwrap()
                .name(None)
                .unwrap(),
            "User"
        );
        std::fs::write(
            home.join("applications/org.example.App.desktop"),
            "[Desktop Entry]\nType=Application\nHidden=true\n",
        )
        .unwrap();
        assert!(DesktopEntry::locate(&env, "org.example.App").is_none());
        assert!(DesktopEntry::locate(&env, "org.example.None").is_none());

        // `TryExec` that names no executable file skips the entry, and the
        // next one with that ID is considered.
        std::fs::write(
            home.join("applications/org.example.Try.desktop"),
            format!("{}TryExec=/no/such/opcp-program\n", app("Try")),
        )
        .unwrap();
        assert!(DesktopEntry::locate(&env, "org.example.Try").is_none());
        std::fs::write(
            sys.join("applications/org.example.Try.desktop"),
            app("System Try"),
        )
        .unwrap();
        assert_eq!(
            DesktopEntry::locate(&env, "org.example.Try")
                .unwrap()
                .name(None)
                .unwrap(),
            "System Try"
        );
        std::fs::write(
            home.join("applications/org.example.Try.desktop"),
            format!("{}TryExec=/bin/sh\n", app("Try")),
        )
        .unwrap();
        assert!(DesktopEntry::locate(&env, "org.example.Try").is_some());
        // A name without `/` is looked up in `$PATH`.
        std::fs::write(
            home.join("applications/org.example.Try.desktop"),
            format!("{}TryExec=sh\n", app("Try")),
        )
        .unwrap();
        assert_eq!(
            DesktopEntry::locate(&env, "org.example.Try")
                .unwrap()
                .name(None)
                .unwrap(),
            "Try"
        );
        std::fs::write(
            home.join("applications/org.example.Try.desktop"),
            format!("{}TryExec=no-such-opcp-program\n", app("Try")),
        )
        .unwrap();
        assert_eq!(
            DesktopEntry::locate(&env, "org.example.Try")
                .unwrap()
                .name(None)
                .unwrap(),
            "System Try"
        );

        // A desktop file ID without the syntax of a program identifier is
        // not in the native registry.
        for bad in ["org.example.A+B", "org..example", "org.example.É"] {
            std::fs::write(home.join(format!("applications/{bad}.desktop")), app(bad)).unwrap();
            assert!(DesktopEntry::locate(&env, bad).is_none(), "{bad}");
            std::fs::remove_file(home.join(format!("applications/{bad}.desktop"))).unwrap();
        }

        let ids: Vec<String> = DesktopEntry::ids(&env).into_iter().collect();
        assert_eq!(ids, ["kde4-kate", "org.example.App", "org.example.Try"]);
    }
}
