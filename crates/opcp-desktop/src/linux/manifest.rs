//! Manifests: `<data>/opcp/manifests/<id>.json`.

use std::io;

use opcp_core::{Manifest, ProgramId};
use serde_json::Value;

use super::env::Env;

/// The manifest of `id`: the first one found in the data directories. When
/// it cannot be read, is not I-JSON, is invalid or its `id` differs from the
/// name of its file, the program has no manifest. An `id` without the syntax
/// of this profile has no manifest.
pub fn find(env: &Env, id: &ProgramId) -> Option<Manifest> {
    if !super::program::is_valid(id.as_str()) {
        return None;
    }
    let name = format!("{}.json", id.as_str());
    for dir in env.data_search() {
        match std::fs::read(dir.join("opcp/manifests").join(&name)) {
            Ok(bytes) => return parse(&bytes).filter(|m| m.id == *id),
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        }
    }
    None
}

/// The program identifiers of the manifests in the data directories, from
/// the names of their files, sorted. Which manifest applies to each, and
/// whether it is valid, is decided by [`find`].
pub fn ids(env: &Env) -> std::collections::BTreeSet<String> {
    env.data_search()
        .filter_map(|dir| std::fs::read_dir(dir.join("opcp/manifests")).ok())
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            Some(name.strip_suffix(".json")?.to_owned())
        })
        .filter(|id| super::program::is_valid(id))
        .collect()
}

/// Parses a manifest: a JSON object in UTF-8 that follows I-JSON, so that
/// repeated member names make it malformed. Unknown fields are ignored. A
/// known field of the wrong type or an `id` without the syntax of this
/// profile makes it invalid; invalid and repeated operations are ignored.
pub fn parse(bytes: &[u8]) -> Option<Manifest> {
    let v: Value = opcp_http_unix::wire::ijson(bytes).ok()?;
    Manifest::from_json(&v).ok().filter(follows_profile)
}

/// Whether a manifest meets what this profile requires of it: an `id` with
/// the syntax of a program identifier.
pub fn follows_profile(m: &Manifest) -> bool {
    super::program::is_valid(m.id.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn data(name: &str) -> (Env, PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("opcp-mf-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (home, sys) = (root.join("home"), root.join("sys"));
        for d in [&home, &sys] {
            std::fs::create_dir_all(d.join("opcp/manifests")).unwrap();
        }
        let env = Env {
            data_home: Some(home.clone()),
            data_dirs: vec![root.join("missing"), sys.clone()],
            ..Env::from_process()
        };
        (env, home, sys)
    }

    fn put(dir: &std::path::Path, id: &str, json: &str) {
        std::fs::write(dir.join("opcp/manifests").join(format!("{id}.json")), json).unwrap();
    }

    const ID: &str = "org.example.App";

    fn id() -> ProgramId {
        ProgramId::new(ID).unwrap()
    }

    #[test]
    fn fields() {
        // `exec` is no longer a field of the profile: ignored as unknown.
        let m = parse(br#"{"id":"org.example.App","name":"App","accepts":["text/*","*/*"],"exec":["app","--serve"],"future":{}}"#).unwrap();
        assert_eq!(m.name.as_deref(), Some("App"));
        assert_eq!(m.accepts.len(), 2);
        let m = parse(br#"{"id":"x"}"#).unwrap();
        assert!(m.accepts.is_empty());
        assert!(m.operations.is_empty());
        let m = parse(br#"{"id":"x","operations":[{"name":"open","read_only":true},{"name":"_x"},{"name":"b","input_schema":{"type":"array"}},{"name":"c"},{"name":"c"}]}"#).unwrap();
        let names: Vec<&str> = m.operations.iter().map(|o| o.name.as_str()).collect();
        assert_eq!(names, ["open"]);
        for bad in [
            r#"{}"#,
            r#"[]"#,
            r#"{"id":""}"#,
            r#"{"id":1}"#,
            r#"{"id":"x","name":1}"#,
            r#"{"id":"x","accepts":"text/plain"}"#,
            r#"{"id":"x","accepts":["text/plain;q=1"]}"#,
            r#"{"id":"x","accepts":["*/plain"]}"#,
            // `id` without the syntax of the profile.
            r#"{"id":"a..b"}"#,
            r#"{"id":".x"}"#,
            r#"{"id":"a b"}"#,
            // Not I-JSON.
            r#"{"id":"x","id":"x"}"#,
            r#"{"id":"x","name":"a","name":"b"}"#,
            r#"{"id":"x","future":{"a":1,"a":1}}"#,
            r#"{"id":"x","name":"\udc00"}"#,
            r#"{"id":"x","name":"﷐"}"#,
            r#"{"id":"x","operations":[{"name":"a"}],"operations":[]}"#,
            r#"{"id":"x","operations":"a"}"#,
        ] {
            assert!(parse(bad.as_bytes()).is_none(), "{bad}");
        }
    }

    #[test]
    fn first_found_applies() {
        let (env, home, sys) = data("order");
        assert!(find(&env, &id()).is_none());
        put(&sys, ID, r#"{"id":"org.example.App","name":"system"}"#);
        assert_eq!(find(&env, &id()).unwrap().name.as_deref(), Some("system"));
        put(&home, ID, r#"{"id":"org.example.App","name":"user"}"#);
        assert_eq!(find(&env, &id()).unwrap().name.as_deref(), Some("user"));
        // A malformed or mismatched first manifest leaves no manifest.
        put(&home, ID, r#"{"id":"org.example.App","name":"#);
        assert!(find(&env, &id()).is_none());
        put(&home, ID, r#"{"id":"org.example.Other"}"#);
        assert!(find(&env, &id()).is_none());
        // An invalid first manifest leaves no manifest either.
        put(
            &home,
            ID,
            r#"{"id":"org.example.App","accepts":["text/plain;a=b"]}"#,
        );
        assert!(find(&env, &id()).is_none());
        // No path is built from an identifier without the syntax.
        put(&sys, "a..b", r#"{"id":"a..b"}"#);
        assert!(find(&env, &ProgramId::new("a..b").unwrap()).is_none());
    }

    #[test]
    fn enumerated_in_every_directory() {
        let (env, home, sys) = data("ids");
        put(&home, ID, r#"{"id":"org.example.App"}"#);
        put(&sys, ID, r#"{"id":"org.example.App"}"#);
        put(&sys, "org.example.Sys", r#"{"id":"org.example.Sys"}"#);
        put(&sys, "bad..id", r#"{"id":"bad..id"}"#);
        std::fs::write(sys.join("opcp/manifests/notes.txt"), "x").unwrap();
        let ids: Vec<String> = ids(&env).into_iter().collect();
        assert_eq!(ids, [ID, "org.example.Sys"]);
    }
}
