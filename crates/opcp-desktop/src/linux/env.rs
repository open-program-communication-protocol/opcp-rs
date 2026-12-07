//! What the profile takes from the environment.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The environment of the profile on Linux. [`Env::from_process`] reads it
/// from the process; tests and embedders may build their own.
#[derive(Debug, Clone)]
pub struct Env {
    /// `$XDG_RUNTIME_DIR`, when it is an absolute path.
    pub runtime_dir: Option<PathBuf>,
    /// `$XDG_DATA_HOME`, or `$HOME/.local/share`.
    pub data_home: Option<PathBuf>,
    /// `$HOME`, when it is an absolute path.
    pub home: Option<PathBuf>,
    /// `$XDG_CONFIG_HOME`, when it is an absolute path.
    pub config_home: Option<PathBuf>,
    /// `$XDG_DATA_DIRS`, or `/usr/local/share:/usr/share`.
    pub data_dirs: Vec<PathBuf>,
    /// The executable search path, `$PATH`.
    pub path: Vec<PathBuf>,
    /// The locale of messages: `$LC_ALL`, `$LC_MESSAGES` or `$LANG`.
    pub locale: Option<String>,
    /// `$DBUS_SESSION_BUS_ADDRESS`; `None` uses the default session bus.
    pub session_bus: Option<String>,
    /// Where `procfs` is mounted.
    pub proc: PathBuf,
    /// The Flatpak information of this process.
    pub flatpak_info: PathBuf,
    /// `$OPCP_PARENT`, unchecked.
    pub parent: Option<OsString>,
}

fn var(name: &str) -> Option<OsString> {
    std::env::var_os(name).filter(|v| !v.is_empty())
}

fn absolute(v: impl Into<PathBuf>) -> Option<PathBuf> {
    let p = v.into();
    p.is_absolute().then_some(p)
}

impl Env {
    /// The environment of this process. Relative paths in XDG variables are
    /// ignored, as the XDG Base Directory Specification requires.
    pub fn from_process() -> Self {
        let data_dirs: Vec<PathBuf> = var("XDG_DATA_DIRS")
            .map(|v| std::env::split_paths(&v).filter_map(absolute).collect())
            .unwrap_or_default();
        Self {
            runtime_dir: var("XDG_RUNTIME_DIR").and_then(absolute),
            home: var("HOME").and_then(absolute),
            config_home: var("XDG_CONFIG_HOME").and_then(absolute),
            data_home: var("XDG_DATA_HOME").and_then(absolute).or_else(|| {
                var("HOME")
                    .and_then(absolute)
                    .map(|h| h.join(".local/share"))
            }),
            data_dirs: if data_dirs.is_empty() {
                vec!["/usr/local/share".into(), "/usr/share".into()]
            } else {
                data_dirs
            },
            path: var("PATH")
                .map(|v| std::env::split_paths(&v).filter_map(absolute).collect())
                .unwrap_or_default(),
            locale: ["LC_ALL", "LC_MESSAGES", "LANG"]
                .into_iter()
                .find_map(|k| var(k).and_then(|v| v.into_string().ok())),
            session_bus: var("DBUS_SESSION_BUS_ADDRESS").and_then(|v| v.into_string().ok()),
            proc: "/proc".into(),
            flatpak_info: "/.flatpak-info".into(),
            parent: var(super::instance::PARENT_VAR),
        }
    }

    /// The data directories in order of precedence: `data_home`, then
    /// `data_dirs`.
    pub fn data_search(&self) -> impl Iterator<Item = &Path> {
        self.data_home
            .as_deref()
            .into_iter()
            .chain(self.data_dirs.iter().map(PathBuf::as_path))
    }

    /// Whether `name`, as `TryExec` gives it, names an executable file: a
    /// name without `/` is looked up in `path`, and any other names a file
    /// by its path, relative to the current directory when not absolute.
    pub fn is_executable(&self, name: &str) -> bool {
        let p = if name.contains('/') {
            PathBuf::from(name)
        } else {
            match self.find_executable(name) {
                Some(p) => p,
                None => return false,
            }
        };
        rustix::fs::access(&p, rustix::fs::Access::EXEC_OK).is_ok() && p.is_file()
    }

    /// An absolute path is taken as it is; a name without `/` is looked up
    /// in `path`. A relative path with `/` is not accepted.
    pub fn find_executable(&self, name: &str) -> Option<PathBuf> {
        if name.starts_with('/') {
            return Some(name.into());
        }
        if name.is_empty() || name.contains('/') {
            return None;
        }
        self.path
            .iter()
            .map(|d| d.join(name))
            .find(|p| rustix::fs::access(p, rustix::fs::Access::EXEC_OK).is_ok() && p.is_file())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executables() {
        let env = Env {
            path: vec!["/nonexistent".into(), "/bin".into(), "/usr/bin".into()],
            ..Env::from_process()
        };
        assert!(env.find_executable("sh").is_some());
        assert_eq!(env.find_executable("/x/y"), Some("/x/y".into()));
        assert_eq!(env.find_executable("bin/sh"), None);
        assert_eq!(env.find_executable(""), None);
        assert_eq!(env.find_executable("no-such-program-opcp"), None);
        assert!(env.is_executable("sh"));
        assert!(env.is_executable("/bin/sh"));
        assert!(!env.is_executable("/etc/hostname"));
        assert!(!env.is_executable("/bin"));
        assert!(!env.is_executable("no-such-program-opcp"));
        assert!(!env.is_executable(""));
        // A relative path with `/` names a file from the current directory.
        let cwd = std::env::current_dir().unwrap();
        let rel = pathdiff(&cwd);
        assert!(env.is_executable(&format!("{rel}/bin/sh")), "{rel}");
        assert!(!env.is_executable("bin/no-such-program-opcp"));
    }

    /// `../..` up to the root from `dir`.
    fn pathdiff(dir: &std::path::Path) -> String {
        let n = dir.components().count() - 1;
        vec![".."; n].join("/")
    }
}
