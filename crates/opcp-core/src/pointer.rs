//! JSON Pointers (RFC 6901), with which a request marks its content items
//! that have `data` or `handle`.

use std::fmt;

use serde_json::Value;

/// A JSON Pointer: the reference tokens, unescaped.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Pointer(Vec<String>);

/// A string that is not a JSON Pointer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} is not a JSON Pointer")]
pub struct PointerError(pub String);

impl Pointer {
    /// The pointer to the whole document.
    pub fn root() -> Self {
        Self(Vec::new())
    }

    /// Parses `""` or `/`-separated reference tokens, in which `~1` is `/`
    /// and `~0` is `~`; any other `~` is an error.
    pub fn parse(s: &str) -> Result<Self, PointerError> {
        if s.is_empty() {
            return Ok(Self::root());
        }
        let Some(rest) = s.strip_prefix('/') else {
            return Err(PointerError(s.to_owned()));
        };
        rest.split('/')
            .map(|t| unescape(t).ok_or_else(|| PointerError(s.to_owned())))
            .collect::<Result<_, _>>()
            .map(Self)
    }

    /// The pointer to `token` below this one.
    pub fn push(mut self, token: impl Into<String>) -> Self {
        self.0.push(token.into());
        self
    }

    pub fn tokens(&self) -> &[String] {
        &self.0
    }

    /// The value it identifies in `doc`, if any.
    pub fn get<'a>(&self, doc: &'a Value) -> Option<&'a Value> {
        self.0.iter().try_fold(doc, |v, t| match v {
            Value::Object(o) => o.get(t),
            Value::Array(a) => a.get(index(t)?),
            _ => None,
        })
    }

    pub fn get_mut<'a>(&self, doc: &'a mut Value) -> Option<&'a mut Value> {
        self.0.iter().try_fold(doc, |v, t| match v {
            Value::Object(o) => o.get_mut(t),
            Value::Array(a) => a.get_mut(index(t)?),
            _ => None,
        })
    }

    /// Puts `value` where the pointer identifies: it replaces an existing
    /// value or adds a member to an existing object. `false` when the
    /// parent does not exist, is not a container, or is an array without
    /// that index.
    pub fn set(&self, doc: &mut Value, value: Value) -> bool {
        let Some((last, parent)) = self.0.split_last() else {
            *doc = value;
            return true;
        };
        match Self(parent.to_vec()).get_mut(doc) {
            Some(Value::Object(o)) => {
                o.insert(last.clone(), value);
                true
            }
            Some(Value::Array(a)) => match index(last).and_then(|i| a.get_mut(i)) {
                Some(slot) => {
                    *slot = value;
                    true
                }
                None => false,
            },
            _ => false,
        }
    }
}

/// An array index: `0`, or a digit from 1 to 9 followed by digits.
fn index(t: &str) -> Option<usize> {
    let b = t.as_bytes();
    let canonical = match b {
        [b'0'] => true,
        [b'1'..=b'9', rest @ ..] => rest.iter().all(u8::is_ascii_digit),
        _ => false,
    };
    if canonical { t.parse().ok() } else { None }
}

fn unescape(t: &str) -> Option<String> {
    let mut out = String::with_capacity(t.len());
    let mut chars = t.chars();
    while let Some(c) = chars.next() {
        if c == '~' {
            match chars.next() {
                Some('0') => out.push('~'),
                Some('1') => out.push('/'),
                _ => return None,
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}

impl fmt::Display for Pointer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for t in &self.0 {
            write!(f, "/{}", t.replace('~', "~0").replace('/', "~1"))?;
        }
        Ok(())
    }
}

impl std::str::FromStr for Pointer {
    type Err = PointerError;
    fn from_str(s: &str) -> Result<Self, PointerError> {
        Self::parse(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The examples of RFC 6901, section 5.
    #[test]
    fn rfc_examples() {
        let doc = json!({
            "foo": ["bar", "baz"], "": 0, "a/b": 1, "c%d": 2, "e^f": 3,
            "g|h": 4, "i\\j": 5, "k\"l": 6, " ": 7, "m~n": 8
        });
        let at = |p: &str| Pointer::parse(p).unwrap().get(&doc).cloned();
        assert_eq!(at(""), Some(doc.clone()));
        assert_eq!(at("/foo"), Some(json!(["bar", "baz"])));
        assert_eq!(at("/foo/0"), Some(json!("bar")));
        for (p, v) in [
            ("/", 0),
            ("/a~1b", 1),
            ("/c%d", 2),
            ("/e^f", 3),
            ("/g|h", 4),
            ("/i\\j", 5),
            ("/k\"l", 6),
            ("/ ", 7),
            ("/m~0n", 8),
        ] {
            assert_eq!(at(p), Some(json!(v)), "{p}");
        }
    }

    #[test]
    fn invalid_and_missing() {
        for bad in ["a", "/~", "/~2", "/a~"] {
            assert!(Pointer::parse(bad).is_err(), "{bad}");
        }
        let doc = json!({"a": [1, 2]});
        for missing in ["/b", "/a/2", "/a/01", "/a/-", "/a/0/x", "/a/+1"] {
            assert_eq!(
                Pointer::parse(missing).unwrap().get(&doc),
                None,
                "{missing}"
            );
        }
    }

    #[test]
    fn round_trip_and_set() {
        let p = Pointer::root().push("a/b").push("m~n").push("0");
        assert_eq!(p.to_string(), "/a~1b/m~0n/0");
        assert_eq!(Pointer::parse(&p.to_string()).unwrap(), p);

        let mut doc = json!({"a": [1, 2], "o": {}});
        assert!(Pointer::parse("/a/1").unwrap().set(&mut doc, json!("x")));
        assert!(Pointer::parse("/o/new").unwrap().set(&mut doc, json!(true)));
        assert!(!Pointer::parse("/a/2").unwrap().set(&mut doc, json!(0)));
        assert!(
            !Pointer::parse("/missing/x")
                .unwrap()
                .set(&mut doc, json!(0))
        );
        assert_eq!(doc, json!({"a": [1, "x"], "o": {"new": true}}));
    }
}
