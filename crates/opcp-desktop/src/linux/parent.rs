//! `OPCP_PARENT`: the unlisted endpoint of the instance that launched this
//! process as a part of itself.

use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use opcp_core::{Destination, ProgramId};

use super::dirs;
use super::env::Env;
use super::instance::unlisted_name;
use super::program;

/// The instance that `OPCP_PARENT` designates, named through that endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parent {
    pub program: ProgramId,
    pub instance: String,
    /// The key of the unlisted endpoint.
    pub key: String,
    /// The transport address: the value of `OPCP_PARENT`.
    pub path: PathBuf,
}

impl Parent {
    /// The destination that names that instance through that endpoint.
    pub fn destination(&self) -> Destination {
        Destination::instance(self.program.clone(), self.instance.clone()).through(self.key.clone())
    }
}

/// `OPCP_PARENT`, when its value is exactly `<opcp>/<id>/<instance>.<key>`,
/// with `<opcp>` the OPCP directory of `env`, `<id>` with the syntax of a
/// program identifier and `<instance>` and `<key>` with the syntax of an
/// instance identifier, and when `<opcp>/<id>` passes the checks of the
/// directories. The check is on the value alone; any other value is ignored.
pub fn parse(env: &Env) -> Option<Parent> {
    let value = env.parent.as_ref()?;
    let opcp = dirs::opcp_path(env)?;
    let rest = value
        .as_bytes()
        .strip_prefix(opcp.as_os_str().as_bytes())?
        .strip_prefix(b"/")?;
    let (id, name) = std::str::from_utf8(rest).ok()?.split_once('/')?;
    let (instance, key) = unlisted_name(name)?;
    let program = program::parse(id)?;
    dirs::program(env, &program, false).ok()?;
    Some(Parent {
        program,
        instance: instance.to_owned(),
        key: key.to_owned(),
        path: PathBuf::from(value),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linux::dirs::tests::runtime;

    #[test]
    fn only_an_exact_value_is_used() {
        let env = runtime("parent");
        let base = env.runtime_dir.clone().unwrap();
        let id = ProgramId::new("org.example.App").unwrap();
        dirs::program(&env, &id, true).unwrap();
        let with = |v: String| Env {
            parent: Some(v.into()),
            ..env.clone()
        };
        let b = base.display();

        let p = parse(&with(format!("{b}/opcp/org.example.App/aaaaaaaa.bbbbbbbb"))).unwrap();
        assert_eq!(
            (p.instance.as_str(), p.key.as_str()),
            ("aaaaaaaa", "bbbbbbbb")
        );
        assert_eq!(p.program, id);
        assert_eq!(
            p.destination(),
            Destination::instance(id.clone(), "aaaaaaaa").through("bbbbbbbb")
        );

        for bad in [
            // Not an unlisted endpoint.
            format!("{b}/opcp/org.example.App/aaaaaaaa"),
            format!("{b}/opcp/org.example.App/.aaaaaaaa.bbbbbbbb"),
            format!("{b}/opcp/org.example.App/aaaaaaaa.bbbbbbb"),
            format!("{b}/opcp/org.example.App/aaaaaaaa.bbbbbbbb.cccccccc"),
            format!("{b}/opcp/org.example.App/AAAAAAAA.bbbbbbbb"),
            // Not exactly the OPCP directory.
            format!("{b}/opcp//org.example.App/aaaaaaaa.bbbbbbbb"),
            format!("{b}/./opcp/org.example.App/aaaaaaaa.bbbbbbbb"),
            format!("{b}/opcp/x/../org.example.App/aaaaaaaa.bbbbbbbb"),
            format!("{b}/opcp/org.example.App/aaaaaaaa.bbbbbbbb/"),
            "/tmp/opcp/org.example.App/aaaaaaaa.bbbbbbbb".to_string(),
            "opcp/org.example.App/aaaaaaaa.bbbbbbbb".to_string(),
            // Not a program identifier.
            format!("{b}/opcp/.org/aaaaaaaa.bbbbbbbb"),
            format!("{b}/opcp/org example/aaaaaaaa.bbbbbbbb"),
            // A directory that does not exist or fails its checks.
            format!("{b}/opcp/org.example.Missing/aaaaaaaa.bbbbbbbb"),
            String::new(),
        ] {
            assert_eq!(parse(&with(bad.clone())), None, "{bad}");
        }

        std::os::unix::fs::symlink(
            base.join("opcp/org.example.App"),
            base.join("opcp/org.example.Link"),
        )
        .unwrap();
        assert_eq!(
            parse(&with(format!(
                "{b}/opcp/org.example.Link/aaaaaaaa.bbbbbbbb"
            ))),
            None
        );
        // `$XDG_RUNTIME_DIR` with a final separator: `<opcp>` has none.
        let slashed = Env {
            runtime_dir: Some(PathBuf::from(format!("{b}/"))),
            ..with(format!("{b}/opcp/org.example.App/aaaaaaaa.bbbbbbbb"))
        };
        assert!(parse(&slashed).is_some());
        let slashed = Env {
            parent: Some(format!("{b}//opcp/org.example.App/aaaaaaaa.bbbbbbbb").into()),
            ..slashed
        };
        assert_eq!(parse(&slashed), None);
        let unset = Env {
            parent: None,
            ..env.clone()
        };
        assert_eq!(parse(&unset), None);
    }
}
