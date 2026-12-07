//! shared-mime-info: its type hierarchy (explicit subclasses, every `text/*`
//! type as a subclass of `text/plain`, and aliases) and its glob patterns,
//! for the extensions of a media type and the media type of a file name.

use std::collections::HashMap;

use opcp_core::{MediaRange, MediaType, TypeHierarchy};

use super::env::Env;

#[derive(Debug, Clone, Default)]
pub struct SharedMimeInfo {
    /// Type to its parents, lowercased.
    parents: HashMap<String, Vec<String>>,
    /// Alias to canonical type, lowercased.
    aliases: HashMap<String, String>,
    /// Glob patterns, by order of precedence of their directories and then
    /// of their files.
    globs: Vec<Glob>,
}

/// A glob pattern of shared-mime-info.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Glob {
    weight: u32,
    /// The media type, lowercased.
    media_type: String,
    pattern: String,
    case_sensitive: bool,
}

impl SharedMimeInfo {
    /// Reads `mime/subclasses`, `mime/aliases` and `mime/globs2` (or, when
    /// absent, `mime/globs`) from every data directory. For an alias, the
    /// directory with the most precedence wins.
    pub fn load(env: &Env) -> Self {
        let mut info = Self::default();
        for dir in env.data_search() {
            match std::fs::read_to_string(dir.join("mime/globs2")) {
                Ok(text) => info.add_globs2(&text),
                Err(_) => {
                    if let Ok(text) = std::fs::read_to_string(dir.join("mime/globs")) {
                        info.add_globs(&text);
                    }
                }
            }
            if let Ok(text) = std::fs::read_to_string(dir.join("mime/aliases")) {
                info.add_aliases(&text);
            }
            if let Ok(text) = std::fs::read_to_string(dir.join("mime/subclasses")) {
                info.add_subclasses(&text);
            }
        }
        info
    }

    fn pairs(text: &str) -> impl Iterator<Item = (String, String)> + '_ {
        text.lines().filter_map(|l| {
            let mut w = l.split_whitespace();
            let (a, b) = (w.next()?, w.next()?);
            (!a.starts_with('#')).then(|| (a.to_ascii_lowercase(), b.to_ascii_lowercase()))
        })
    }

    pub fn add_aliases(&mut self, text: &str) {
        for (alias, canonical) in Self::pairs(text) {
            self.aliases.entry(alias).or_insert(canonical);
        }
    }

    pub fn add_subclasses(&mut self, text: &str) {
        for (child, parent) in Self::pairs(text) {
            let ps = self.parents.entry(child).or_default();
            if !ps.contains(&parent) {
                ps.push(parent);
            }
        }
    }

    /// Adds the patterns of a `globs2` file: `weight:type:pattern[:flags]`,
    /// from a directory with less precedence than those added before. A
    /// type with `__NOGLOBS__` in a directory with more precedence keeps
    /// none from this one.
    pub fn add_globs2(&mut self, text: &str) {
        let lines = text.lines().filter_map(|l| {
            if l.starts_with('#') {
                return None;
            }
            let mut f = l.splitn(4, ':');
            let weight = f.next()?.parse().ok()?;
            let media_type = f.next()?.to_ascii_lowercase();
            let pattern = f.next()?.to_owned();
            let flags = f.next().unwrap_or("");
            Some(Glob {
                weight,
                media_type,
                pattern,
                case_sensitive: flags.split(',').any(|f| f == "cs"),
            })
        });
        self.add_glob_lines(lines.collect());
    }

    /// Adds the patterns of a `globs` file: `type:pattern`, weight 50.
    pub fn add_globs(&mut self, text: &str) {
        let lines = text.lines().filter_map(|l| {
            if l.starts_with('#') {
                return None;
            }
            let (media_type, pattern) = l.split_once(':')?;
            Some(Glob {
                weight: 50,
                media_type: media_type.to_ascii_lowercase(),
                pattern: pattern.to_owned(),
                case_sensitive: false,
            })
        });
        self.add_glob_lines(lines.collect());
    }

    fn add_glob_lines(&mut self, new: Vec<Glob>) {
        let blocked: Vec<String> = self
            .globs
            .iter()
            .filter(|g| g.pattern == "__NOGLOBS__")
            .map(|g| g.media_type.clone())
            .collect();
        self.globs.extend(
            new.into_iter()
                .filter(|g| !g.pattern.is_empty() && !blocked.contains(&g.media_type)),
        );
    }

    /// The extensions associated with a media type: those of its glob
    /// patterns of the form `*.<extension>`, from the highest weight, in the
    /// order of their files.
    pub fn extensions(&self, media_type: &MediaType) -> Vec<String> {
        let essence = media_type.essence();
        let t = self.canonical(&essence);
        let mut found: Vec<&Glob> = self
            .globs
            .iter()
            .filter(|g| self.canonical(&g.media_type) == t)
            .filter(|g| {
                g.pattern
                    .strip_prefix("*.")
                    .is_some_and(|e| !e.is_empty() && !e.contains(['*', '?', '[', '/']))
            })
            .collect();
        found.sort_by_key(|g| std::cmp::Reverse(g.weight));
        let mut out: Vec<String> = Vec::new();
        for g in found {
            let e = g.pattern[2..].to_owned();
            if !out.iter().any(|o| o.eq_ignore_ascii_case(&e)) {
                out.push(e);
            }
        }
        out
    }

    /// The media type of a file name by its glob patterns: the one of the
    /// pattern with the highest weight and then the longest, if any.
    pub fn type_of_name(&self, name: &str) -> Option<MediaType> {
        let lower = name.to_lowercase();
        self.globs
            .iter()
            .filter(|g| g.pattern != "__NOGLOBS__")
            .filter(|g| {
                if g.case_sensitive {
                    glob_match(g.pattern.as_bytes(), name.as_bytes())
                } else {
                    glob_match(g.pattern.to_lowercase().as_bytes(), lower.as_bytes())
                }
            })
            // The first of the highest weight and the longest pattern.
            .fold(None::<&Glob>, |best, g| match best {
                Some(b) if (b.weight, b.pattern.len()) >= (g.weight, g.pattern.len()) => Some(b),
                _ => Some(g),
            })
            .and_then(|g| MediaType::parse(&g.media_type).ok())
    }

    fn canonical<'a>(&'a self, t: &'a str) -> &'a str {
        self.aliases.get(t).map_or(t, String::as_str)
    }

    /// The type, canonical, and all its supertypes.
    fn ancestors(&self, essence: &str) -> Vec<String> {
        let mut out = vec![self.canonical(essence).to_owned()];
        let mut i = 0;
        while i < out.len() {
            let t = out[i].clone();
            let mut next: Vec<String> = self.parents.get(&t).cloned().unwrap_or_default();
            if t.starts_with("text/") && t != "text/plain" {
                next.push("text/plain".into());
            }
            for p in next {
                let p = self.canonical(&p).to_owned();
                if !out.contains(&p) {
                    out.push(p);
                }
            }
            i += 1;
        }
        out
    }
}

impl TypeHierarchy for SharedMimeInfo {
    fn declares_supertype(&self, media_type: &MediaType, range: &MediaRange) -> bool {
        let range = match range {
            MediaRange::Exact(t, s) => {
                let c = self.canonical(&format!("{t}/{s}")).to_owned();
                match MediaRange::parse(&c) {
                    Ok(r) => r,
                    Err(_) => range.clone(),
                }
            }
            r => r.clone(),
        };
        self.ancestors(&media_type.essence())
            .iter()
            .filter_map(|a| MediaType::parse(a).ok())
            .any(|a| range.matches(&a))
    }
}

/// Whether `name` matches a glob pattern with `*`, `?` and `[...]`.
fn glob_match(pattern: &[u8], name: &[u8]) -> bool {
    match pattern.first() {
        None => name.is_empty(),
        Some(b'*') => (0..=name.len()).any(|i| glob_match(&pattern[1..], &name[i..])),
        Some(b'?') => !name.is_empty() && glob_match(&pattern[1..], &name[1..]),
        Some(b'[') => {
            let Some(&c) = name.first() else { return false };
            let mut i = 1;
            let negate = matches!(pattern.get(1), Some(b'!' | b'^'));
            if negate {
                i += 1;
            }
            let mut matched = false;
            let mut first = true;
            while i < pattern.len() && (first || pattern[i] != b']') {
                first = false;
                let lo = pattern[i];
                if pattern.get(i + 1) == Some(&b'-')
                    && pattern.get(i + 2).is_some_and(|&h| h != b']')
                {
                    matched |= (lo..=pattern[i + 2]).contains(&c);
                    i += 3;
                } else {
                    matched |= lo == c;
                    i += 1;
                }
            }
            if i >= pattern.len() {
                // No closing `]`: the `[` is literal.
                return c == b'[' && glob_match(&pattern[1..], &name[1..]);
            }
            matched != negate && glob_match(&pattern[i + 1..], &name[1..])
        }
        Some(&p) => name.first() == Some(&p) && glob_match(&pattern[1..], &name[1..]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs() {
        let mut i = SharedMimeInfo::default();
        i.add_aliases("image/x-png image/png\n");
        i.add_globs2(
            "# comment\n\
             50:image/png:*.png\n\
             50:image/jpeg:*.jpg\n\
             60:image/jpeg:*.jpeg\n\
             50:text/x-csrc:*.[ch]\n\
             50:text/plain:*.txt\n\
             10:text/plain:*,v\n\
             50:text/x-makefile:makefile\n\
             50:application/x-compressed-tar:*.tar.gz\n\
             40:application/gzip:*.gz\n\
             50:application/x-compress:*.Z:cs\n",
        );
        let mt = |s| MediaType::parse(s).unwrap();
        assert_eq!(i.extensions(&mt("image/jpeg")), ["jpeg", "jpg"]);
        assert_eq!(i.extensions(&mt("image/x-png; q=1")), ["png"]);
        assert_eq!(i.extensions(&mt("text/x-csrc")), Vec::<String>::new());
        assert!(i.extensions(&mt("x/unknown")).is_empty());
        let t = |n| i.type_of_name(n).map(|m| m.as_str().to_owned());
        assert_eq!(t("A.PNG").as_deref(), Some("image/png"));
        assert_eq!(t("a.h").as_deref(), Some("text/x-csrc"));
        assert_eq!(t("Makefile").as_deref(), Some("text/x-makefile"));
        assert_eq!(
            t("a.tar.gz").as_deref(),
            Some("application/x-compressed-tar")
        );
        assert_eq!(t("a.Z").as_deref(), Some("application/x-compress"));
        assert_eq!(t("a.z"), None);
        assert_eq!(t("noext"), None);

        // `__NOGLOBS__` in a directory with more precedence.
        let mut j = SharedMimeInfo::default();
        j.add_globs2("50:image/png:__NOGLOBS__\n50:image/png:*.pngx\n");
        j.add_globs2("50:image/png:*.png\n");
        assert_eq!(j.extensions(&mt("image/png")), ["pngx"]);
        j.add_globs("image/gif:*.gif\n");
        assert_eq!(j.extensions(&mt("image/gif")), ["gif"]);
    }

    #[test]
    fn glob_patterns() {
        let m = |p: &str, n: &str| glob_match(p.as_bytes(), n.as_bytes());
        assert!(m("*.png", "a.png"));
        assert!(m("*.png", ".png"));
        assert!(!m("*.png", "a.pngx"));
        assert!(m("?.c", "a.c"));
        assert!(m("*.[ch]", "x.h"));
        assert!(!m("*.[!ch]", "x.h"));
        assert!(m("*.[a-c]", "x.b"));
        assert!(m("[]x]", "]"));
        assert!(m("[]x]", "x"));
        assert!(m("a[", "a["));
        assert!(m("*~", "notes~"));
    }

    fn info() -> SharedMimeInfo {
        let mut i = SharedMimeInfo::default();
        i.add_subclasses(
            "application/x-shellscript application/x-executable\n\
             application/x-executable text/x-script\n\
             image/svg+xml application/xml\n\
             application/xml text/plain\n\
             application/vnd.ms-excel application/octet-stream\n",
        );
        i.add_aliases("application/acrobat application/pdf\ntext/xml application/xml\n");
        i
    }

    fn m(r: &str, t: &str) -> bool {
        MediaRange::parse(r)
            .unwrap()
            .matches_in(&MediaType::parse(t).unwrap(), &info())
    }

    #[test]
    fn hierarchy() {
        // Explicit subclasses, transitively.
        assert!(m("application/xml", "image/svg+xml"));
        assert!(m("text/plain", "image/svg+xml"));
        assert!(m("text/*", "application/x-shellscript"));
        // Every text/* type is a text/plain.
        assert!(m("text/plain", "text/markdown; charset=utf-8"));
        // Aliases, on either side.
        assert!(m("application/pdf", "application/acrobat"));
        assert!(m("application/acrobat", "application/pdf"));
        assert!(m("application/xml", "text/xml"));
        // Only explicit subclasses of application/octet-stream.
        assert!(m("application/octet-stream", "application/vnd.ms-excel"));
        assert!(!m("application/octet-stream", "application/pdf"));
        // Only adds matches.
        assert!(!m("image/*", "text/plain"));
        assert!(!m("text/markdown", "text/plain"));
        assert!(!m("*/*", "inode/directory"));
    }

    #[test]
    fn loads_from_data_directories() {
        let root = std::env::temp_dir().join(format!("opcp-mime-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (d, aliases) in [("a", "x/alias x/first\n"), ("b", "x/alias x/second\n")] {
            std::fs::create_dir_all(root.join(d).join("mime")).unwrap();
            std::fs::write(root.join(d).join("mime/aliases"), aliases).unwrap();
            std::fs::write(
                root.join(d).join("mime/subclasses"),
                format!("x/{d} x/parent\n"),
            )
            .unwrap();
        }
        let env = Env {
            data_home: Some(root.join("a")),
            data_dirs: vec![root.join("b")],
            ..Env::from_process()
        };
        let i = SharedMimeInfo::load(&env);
        let mt = |s| MediaType::parse(s).unwrap();
        let r = |s| MediaRange::parse(s).unwrap();
        assert!(r("x/first").matches_in(&mt("x/alias"), &i));
        assert!(!r("x/second").matches_in(&mt("x/alias"), &i));
        assert!(r("x/parent").matches_in(&mt("x/a"), &i));
        assert!(r("x/parent").matches_in(&mt("x/b"), &i));
    }
}
