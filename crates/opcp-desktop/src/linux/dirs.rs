//! The OPCP directory and the directory of each program, and their checks.

use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};

use opcp_core::ProgramId;

use super::env::Env;

/// Most bytes in a path in the OPCP directory (`sun_path` without its NUL).
pub const MAX_PATH: usize = 107;

fn refuse(path: &Path, why: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("{}: {why}", path.display()),
    )
}

fn euid() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// A path written with one separator between elements and none at the end.
pub fn written(path: &Path) -> PathBuf {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let mut out = Vec::new();
    for &b in path.as_os_str().as_bytes() {
        if !(b == b'/' && out.last() == Some(&b'/')) {
            out.push(b);
        }
    }
    if out.len() > 1 && out.last() == Some(&b'/') {
        out.pop();
    }
    PathBuf::from(std::ffi::OsString::from_vec(out))
}

/// `<opcp>` as the profile writes it, unchecked: `$XDG_RUNTIME_DIR/opcp`.
pub fn opcp_path(env: &Env) -> Option<PathBuf> {
    Some(written(env.runtime_dir.as_ref()?).join("opcp"))
}

/// The base directory: `$XDG_RUNTIME_DIR`, a directory owned by the user
/// with mode 0700, written with single separators.
pub fn base(env: &Env) -> io::Result<PathBuf> {
    let base = env.runtime_dir.as_deref().map(written).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "XDG_RUNTIME_DIR is not set to an absolute path",
        )
    })?;
    let m = std::fs::metadata(&base)?;
    if !m.is_dir() {
        return Err(refuse(&base, "not a directory"));
    }
    if m.uid() != euid() {
        return Err(refuse(&base, "not owned by the user"));
    }
    if m.mode() & 0o777 != 0o700 {
        return Err(refuse(&base, "mode is not 0700"));
    }
    Ok(base)
}

/// A directory, not a symbolic link, owned by the user, with no write
/// permission for group or others.
fn check(path: &Path) -> io::Result<()> {
    let m = std::fs::symlink_metadata(path)?;
    if m.file_type().is_symlink() {
        return Err(refuse(path, "is a symbolic link"));
    }
    if !m.is_dir() {
        return Err(refuse(path, "not a directory"));
    }
    if m.uid() != euid() {
        return Err(refuse(path, "not owned by the user"));
    }
    if m.mode() & 0o022 != 0 {
        return Err(refuse(path, "writable by group or others"));
    }
    Ok(())
}

/// Checks a directory, creating it first, accessible only to the user, when
/// `create` and it does not exist.
fn ensure(path: &Path, create: bool) -> io::Result<()> {
    if create {
        match std::fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    check(path)
}

/// `<base>/opcp`.
pub fn opcp(env: &Env, create: bool) -> io::Result<PathBuf> {
    let dir = base(env)?.join("opcp");
    ensure(&dir, create)?;
    Ok(dir)
}

/// `<base>/opcp/<id>`.
pub fn program(env: &Env, id: &ProgramId, create: bool) -> io::Result<PathBuf> {
    let dir = opcp(env, create)?.join(id.as_str());
    ensure(&dir, create)?;
    Ok(dir)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A fresh runtime directory with mode 0700.
    pub fn runtime(name: &str) -> Env {
        let dir = std::env::temp_dir().join(format!("opcp-rt-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        Env {
            runtime_dir: Some(dir),
            ..Env::from_process()
        }
    }

    fn id() -> ProgramId {
        ProgramId::new("org.example.App").unwrap()
    }

    fn chmod(p: &Path, mode: u32) {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn paths_have_single_separators() {
        let w = |s: &str| {
            written(Path::new(s))
                .into_os_string()
                .into_string()
                .unwrap()
        };
        assert_eq!(w("/run/user/1000/"), "/run/user/1000");
        assert_eq!(w("//run///user//1000//"), "/run/user/1000");
        assert_eq!(w("/run/./user"), "/run/./user");
        assert_eq!(w("/"), "/");
        let env = runtime("separators");
        let rt = env.runtime_dir.clone().unwrap();
        let slashed = Env {
            runtime_dir: Some(PathBuf::from(format!("{}//", rt.display()))),
            ..env
        };
        assert_eq!(opcp(&slashed, true).unwrap(), rt.join("opcp"));
        assert_eq!(opcp_path(&slashed).unwrap(), rt.join("opcp"));
    }

    #[test]
    fn base_must_be_set_and_private() {
        let env = Env {
            runtime_dir: None,
            ..runtime("unset")
        };
        assert!(base(&env).is_err());
        let env = runtime("mode");
        let rt = env.runtime_dir.clone().unwrap();
        assert!(base(&env).is_ok());
        chmod(&rt, 0o750);
        assert!(base(&env).is_err());
        chmod(&rt, 0o700);
    }

    #[test]
    fn creates_private_directories() {
        let env = runtime("create");
        assert!(program(&env, &id(), false).is_err());
        let dir = program(&env, &id(), true).unwrap();
        for d in [dir.parent().unwrap(), &dir] {
            assert_eq!(std::fs::metadata(d).unwrap().mode() & 0o777, 0o700);
        }
        assert!(program(&env, &id(), false).is_ok());
    }

    #[test]
    fn refuses_unsafe_directories() {
        let env = runtime("unsafe");
        let opcp = opcp(&env, true).unwrap();
        // Read and execute for others is fine (Flatpak mounts it read-only).
        chmod(&opcp, 0o755);
        assert!(super::opcp(&env, false).is_ok());
        chmod(&opcp, 0o775);
        assert!(super::opcp(&env, false).is_err());
        chmod(&opcp, 0o757);
        assert!(super::opcp(&env, false).is_err());
        chmod(&opcp, 0o700);

        let real = opcp.join("real");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, opcp.join("org.example.App")).unwrap();
        assert!(program(&env, &id(), true).is_err());

        std::fs::write(opcp.join("org.example.File"), "").unwrap();
        let file = ProgramId::new("org.example.File").unwrap();
        assert!(program(&env, &file, true).is_err());
    }
}
