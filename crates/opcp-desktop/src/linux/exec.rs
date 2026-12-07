//! The `Exec` key of the Desktop Entry Specification: quoting and field
//! codes.

use std::ffi::OsString;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Piece {
    Lit(String),
    Code(char),
}

/// A parsed `Exec` value: arguments made of literal text and field codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exec {
    args: Vec<Vec<Piece>>,
}

/// What the field codes other than the file ones expand to.
#[derive(Debug, Clone, Default)]
pub struct Fields {
    pub icon: Option<String>,
    pub name: Option<String>,
    pub location: Option<String>,
}

/// An argument with no pieces was `""`: keep it as an empty literal.
fn arg(pieces: Vec<Piece>) -> Vec<Piece> {
    if pieces.is_empty() {
        vec![Piece::Lit(String::new())]
    } else {
        pieces
    }
}

impl Exec {
    /// Parses a value already unescaped as a string. Arguments are separated
    /// by spaces; a double-quoted argument may contain spaces, and in it `"`,
    /// `` ` ``, `$` and `\` are escaped with `\`.
    pub fn parse(value: &str) -> Option<Self> {
        let mut args = Vec::new();
        let mut cur: Vec<Piece> = Vec::new();
        let mut lit = String::new();
        let mut in_arg = false;
        let mut quoted = false;
        let mut chars = value.chars().peekable();
        let flush = |lit: &mut String, cur: &mut Vec<Piece>| {
            if !lit.is_empty() {
                cur.push(Piece::Lit(std::mem::take(lit)));
            }
        };
        while let Some(c) = chars.next() {
            match c {
                '"' => {
                    quoted = !quoted;
                    in_arg = true;
                }
                '\\' if quoted => match chars.next() {
                    Some(e @ ('"' | '`' | '$' | '\\')) => lit.push(e),
                    _ => return None,
                },
                ' ' | '\t' | '\n' if !quoted => {
                    if in_arg {
                        flush(&mut lit, &mut cur);
                        args.push(arg(std::mem::take(&mut cur)));
                        in_arg = false;
                    }
                }
                '%' => {
                    in_arg = true;
                    match chars.next() {
                        Some('%') => lit.push('%'),
                        Some(code) => {
                            flush(&mut lit, &mut cur);
                            cur.push(Piece::Code(code));
                        }
                        None => return None,
                    }
                }
                c => {
                    in_arg = true;
                    lit.push(c);
                }
            }
        }
        if quoted {
            return None;
        }
        if in_arg {
            flush(&mut lit, &mut cur);
            args.push(arg(cur));
        }
        if args.is_empty() {
            return None;
        }
        let exec = Self { args };
        // At most one of %f, %u, %F and %U.
        (exec.codes().filter(|c| "fFuU".contains(*c)).count() <= 1).then_some(exec)
    }

    fn codes(&self) -> impl Iterator<Item = char> + '_ {
        self.args.iter().flatten().filter_map(|p| match p {
            Piece::Code(c) => Some(*c),
            Piece::Lit(_) => None,
        })
    }

    /// The field code that takes files or URLs, if any.
    pub fn file_code(&self) -> Option<char> {
        self.codes().find(|c| "fFuU".contains(*c))
    }

    /// The program: the first argument, when it has no field code.
    pub fn program(&self) -> Option<&str> {
        match self.args.first()?.as_slice() {
            [Piece::Lit(p)] => Some(p),
            _ => None,
        }
    }

    /// The command line with `files` in place of the file field code: all of
    /// them for `%F` and `%U`, at most one for `%f` and `%u`. An argument
    /// made only of field codes that expand to nothing is removed.
    pub fn expand(&self, files: &[OsString], fields: &Fields) -> Vec<OsString> {
        let mut out = Vec::new();
        for arg in &self.args {
            match arg.as_slice() {
                [Piece::Code('F' | 'U')] => {
                    out.extend(files.iter().cloned());
                    continue;
                }
                [Piece::Code('i')] => {
                    if let Some(icon) = &fields.icon {
                        out.push("--icon".into());
                        out.push(icon.into());
                    }
                    continue;
                }
                _ => {}
            }
            let mut s = OsString::new();
            let mut only_codes = true;
            for p in arg {
                match p {
                    Piece::Lit(l) => {
                        only_codes = false;
                        s.push(l);
                    }
                    Piece::Code('f' | 'u' | 'F' | 'U') => {
                        if let Some(f) = files.first() {
                            s.push(f);
                        }
                    }
                    Piece::Code('c') => s.push(fields.name.as_deref().unwrap_or_default()),
                    Piece::Code('k') => s.push(fields.location.as_deref().unwrap_or_default()),
                    // %i inside an argument, deprecated and unknown codes.
                    Piece::Code(_) => {}
                }
            }
            if !(only_codes && s.is_empty()) {
                out.push(s);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    #[test]
    fn quoting() {
        let e = Exec::parse(r#"app "a b" "q\"u\\o\$t\`e" plain  "" x"#).unwrap();
        assert_eq!(
            e.expand(&[], &Fields::default()),
            os(&["app", "a b", "q\"u\\o$t`e", "plain", "", "x"])
        );
        assert!(Exec::parse(r#"app "open"#).is_none());
        assert!(Exec::parse(r#"app "\n""#).is_none());
        assert!(Exec::parse("").is_none());
        assert!(Exec::parse("app %").is_none());
        assert!(Exec::parse("app %f %U").is_none());
        assert_eq!(
            Exec::parse("/usr/bin/app %U").unwrap().program(),
            Some("/usr/bin/app")
        );
    }

    #[test]
    fn field_codes() {
        let fields = Fields {
            icon: Some("app-icon".into()),
            name: Some("App".into()),
            location: Some("/usr/share/applications/app.desktop".into()),
        };
        let e = Exec::parse("app %i --name=%c %k 100%% %U --last").unwrap();
        assert_eq!(e.file_code(), Some('U'));
        assert_eq!(
            e.expand(&os(&["/a", "https://b/"]), &fields),
            os(&[
                "app",
                "--icon",
                "app-icon",
                "--name=App",
                "/usr/share/applications/app.desktop",
                "100%",
                "/a",
                "https://b/",
                "--last"
            ])
        );
        // Without files and fields, the codes go away.
        assert_eq!(
            e.expand(&[], &Fields::default()),
            os(&["app", "--name=", "100%", "--last"])
        );
        let e = Exec::parse("app --file=%f %d %n").unwrap();
        assert_eq!(e.expand(&os(&["/x"]), &fields), os(&["app", "--file=/x"]));
        assert_eq!(e.expand(&[], &fields), os(&["app", "--file="]));
        assert_eq!(Exec::parse("app").unwrap().file_code(), None);
    }
}
