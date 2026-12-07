//! Media types, media ranges and media type matching (core, "Media type matching").

use std::fmt;
use std::str::FromStr;

/// Why a string is not a valid media type or media range.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MediaError {
    #[error("not a media type: {0}")]
    Syntax(&'static str),
    #[error("the type or the subtype of a media type must not be `*`")]
    Wildcard,
    #[error("a media range must not have parameters")]
    RangeParameters,
}

/// A media type as defined by RFC 9110, section 8.3.1, with neither the type
/// nor the subtype being `*`.
///
/// The original text is kept as written so that it can be passed on unchanged;
/// comparisons use the lowercased type and subtype.
#[derive(Debug, Clone)]
pub struct MediaType {
    raw: String,
    type_: String,
    subtype: String,
    params: Vec<(String, String)>,
}

impl MediaType {
    /// Parses and validates a media type.
    pub fn parse(s: &str) -> Result<Self, MediaError> {
        let mut p = Parser {
            s: s.as_bytes(),
            i: 0,
        };
        let type_ = p.token().ok_or(MediaError::Syntax("missing type"))?;
        if !p.eat(b'/') {
            return Err(MediaError::Syntax("missing `/`"));
        }
        let subtype = p.token().ok_or(MediaError::Syntax("missing subtype"))?;
        if type_ == "*" || subtype == "*" {
            return Err(MediaError::Wildcard);
        }
        let mut params = Vec::new();
        // parameters = *( OWS ";" OWS [ parameter ] )
        loop {
            p.ows();
            if p.at_end() {
                break;
            }
            if !p.eat(b';') {
                return Err(MediaError::Syntax("expected `;`"));
            }
            p.ows();
            if p.at_end() || p.peek() == Some(b';') {
                continue;
            }
            let name = p.token().ok_or(MediaError::Syntax("bad parameter name"))?;
            if !p.eat(b'=') {
                return Err(MediaError::Syntax("missing `=` in parameter"));
            }
            let value = if p.peek() == Some(b'"') {
                p.quoted_string()
                    .ok_or(MediaError::Syntax("bad quoted string"))?
            } else {
                p.token().ok_or(MediaError::Syntax("bad parameter value"))?
            };
            params.push((name.to_ascii_lowercase(), value));
        }
        Ok(Self {
            raw: s.to_owned(),
            type_: type_.to_ascii_lowercase(),
            subtype: subtype.to_ascii_lowercase(),
            params,
        })
    }

    /// The media type as it was written.
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// The type, lowercased.
    pub fn type_(&self) -> &str {
        &self.type_
    }

    /// The subtype, lowercased.
    pub fn subtype(&self) -> &str {
        &self.subtype
    }

    /// Whether the media type has a parameter with this name (case-insensitive).
    pub fn has_param(&self, name: &str) -> bool {
        self.params
            .iter()
            .any(|(n, _)| n.eq_ignore_ascii_case(name))
    }

    /// `type/subtype` without parameters, lowercased.
    pub fn essence(&self) -> String {
        format!("{}/{}", self.type_, self.subtype)
    }

    /// Whether this is `inode/directory`.
    pub fn is_directory(&self) -> bool {
        self.type_ == "inode" && self.subtype == "directory"
    }
}

impl PartialEq for MediaType {
    /// Equality ignores case in the type and subtype and compares the
    /// parameters as written, in order.
    fn eq(&self, other: &Self) -> bool {
        self.type_ == other.type_ && self.subtype == other.subtype && self.params == other.params
    }
}
impl Eq for MediaType {}

impl fmt::Display for MediaType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

impl FromStr for MediaType {
    type Err = MediaError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// A media range in a manifest's `accepts`: `type/subtype`, `type/*` or `*/*`,
/// without parameters.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum MediaRange {
    /// `*/*`.
    Any,
    /// `type/*`, with the type lowercased.
    Type(String),
    /// `type/subtype`, lowercased.
    Exact(String, String),
}

impl MediaRange {
    /// Parses a media range.
    pub fn parse(s: &str) -> Result<Self, MediaError> {
        let mut p = Parser {
            s: s.as_bytes(),
            i: 0,
        };
        let type_ = p.token().ok_or(MediaError::Syntax("missing type"))?;
        if !p.eat(b'/') {
            return Err(MediaError::Syntax("missing `/`"));
        }
        let subtype = p.token().ok_or(MediaError::Syntax("missing subtype"))?;
        if !p.at_end() {
            return Err(MediaError::RangeParameters);
        }
        let (t, st) = (type_.to_ascii_lowercase(), subtype.to_ascii_lowercase());
        match (t.as_str(), st.as_str()) {
            ("*", "*") => Ok(Self::Any),
            ("*", _) => Err(MediaError::Syntax("`*/subtype` is not a media range")),
            (_, "*") => Ok(Self::Type(t)),
            _ => Ok(Self::Exact(t, st)),
        }
    }

    /// Core matching, rules 1 to 3, ignoring the parameters of `media_type`.
    pub fn matches(&self, media_type: &MediaType) -> bool {
        match self {
            Self::Exact(t, st) => media_type.type_() == t && media_type.subtype() == st,
            Self::Type(t) => media_type.type_() == t,
            Self::Any => !media_type.is_directory(),
        }
    }

    /// Matching extended with the type hierarchy of a platform. An extension
    /// only adds matches.
    pub fn matches_in(&self, media_type: &MediaType, hierarchy: &dyn TypeHierarchy) -> bool {
        self.matches(media_type) || hierarchy.declares_supertype(media_type, self)
    }
}

/// Whether some range of `ranges` matches `media_type`, with the hierarchy.
/// The `accepts` of a manifest and of a target follow this rule.
pub fn any_matches(
    ranges: &[MediaRange],
    media_type: &MediaType,
    hierarchy: &dyn TypeHierarchy,
) -> bool {
    ranges.iter().any(|r| r.matches_in(media_type, hierarchy))
}

impl fmt::Display for MediaRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Any => f.write_str("*/*"),
            Self::Type(t) => write!(f, "{t}/*"),
            Self::Exact(t, st) => write!(f, "{t}/{st}"),
        }
    }
}

impl FromStr for MediaRange {
    type Err = MediaError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// The type hierarchy of a platform, by which a profile MAY extend matching:
/// a media type also matches a range that the platform declares as one of its
/// supertypes.
pub trait TypeHierarchy {
    /// Whether the platform declares `range` as a supertype of `media_type`.
    fn declares_supertype(&self, media_type: &MediaType, range: &MediaRange) -> bool;
}

/// No hierarchy: only the core rules apply.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoHierarchy;

impl TypeHierarchy for NoHierarchy {
    fn declares_supertype(&self, _: &MediaType, _: &MediaRange) -> bool {
        false
    }
}

/// Minimal recursive-descent parser over RFC 9110 tokens.
struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn at_end(&self) -> bool {
        self.i >= self.s.len()
    }
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }
    fn eat(&mut self, b: u8) -> bool {
        if self.peek() == Some(b) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn ows(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.i += 1;
        }
    }
    /// token = 1*tchar
    fn token(&mut self) -> Option<String> {
        let start = self.i;
        while self.peek().is_some_and(is_tchar) {
            self.i += 1;
        }
        (self.i > start).then(|| String::from_utf8_lossy(&self.s[start..self.i]).into_owned())
    }
    /// quoted-string = DQUOTE *( qdtext / quoted-pair ) DQUOTE
    fn quoted_string(&mut self) -> Option<String> {
        if !self.eat(b'"') {
            return None;
        }
        let mut out = Vec::new();
        loop {
            let b = self.peek()?;
            self.i += 1;
            match b {
                b'"' => return String::from_utf8(out).ok(),
                b'\\' => {
                    let q = self.peek()?;
                    if !(q == b'\t' || q == b' ' || (0x21..=0x7e).contains(&q) || q >= 0x80) {
                        return None;
                    }
                    out.push(q);
                    self.i += 1;
                }
                b'\t' | b' ' | 0x21 | 0x23..=0x5b | 0x5d..=0x7e | 0x80..=0xff => out.push(b),
                _ => return None,
            }
        }
    }
}

fn is_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mt(s: &str) -> MediaType {
        MediaType::parse(s).unwrap()
    }
    fn mr(s: &str) -> MediaRange {
        MediaRange::parse(s).unwrap()
    }

    #[test]
    fn parses_media_types() {
        let m = mt("Text/HTML ; Charset=\"utf-8\";q=1");
        assert_eq!(m.type_(), "text");
        assert_eq!(m.subtype(), "html");
        assert!(m.has_param("charset"));
        assert_eq!(m.as_str(), "Text/HTML ; Charset=\"utf-8\";q=1");
        assert_eq!(
            mt("application/vnd.oasis.opendocument.text").essence(),
            "application/vnd.oasis.opendocument.text"
        );
        assert!(mt("text/plain;;").params.is_empty());
        assert_eq!(
            mt(r#"a/b;x="q\"d""#).params,
            vec![("x".into(), "q\"d".into())]
        );
    }

    #[test]
    fn rejects_bad_media_types() {
        for s in [
            "",
            "text",
            "text/",
            "/plain",
            "text/plain; x",
            "text/pl ain",
            "text/plain;x=\"open",
            "té/x",
        ] {
            assert!(MediaType::parse(s).is_err(), "{s:?} should be rejected");
        }
        // An empty parameter is valid in RFC 9110.
        assert!(MediaType::parse("text/plain;").is_ok());
        assert_eq!(MediaType::parse("*/*"), Err(MediaError::Wildcard));
        assert_eq!(MediaType::parse("text/*"), Err(MediaError::Wildcard));
        assert_eq!(MediaType::parse("*/plain"), Err(MediaError::Wildcard));
    }

    #[test]
    fn parses_ranges() {
        assert_eq!(mr("*/*"), MediaRange::Any);
        assert_eq!(mr("Image/*"), MediaRange::Type("image".into()));
        assert_eq!(
            mr("text/Plain"),
            MediaRange::Exact("text".into(), "plain".into())
        );
        assert_eq!(
            MediaRange::parse("text/plain;charset=utf-8"),
            Err(MediaError::RangeParameters)
        );
        assert!(MediaRange::parse("*/plain").is_err());
        assert!(MediaRange::parse("text").is_err());
    }

    #[test]
    fn matching_rules() {
        // Rule 1: equal, case-insensitive, parameters removed.
        assert!(mr("text/plain").matches(&mt("TEXT/Plain; charset=x")));
        assert!(!mr("text/plain").matches(&mt("text/html")));
        // Rule 2: type/*.
        assert!(mr("image/*").matches(&mt("image/png")));
        assert!(!mr("image/*").matches(&mt("video/mp4")));
        // Rule 3: */* except directories.
        assert!(mr("*/*").matches(&mt("application/pdf")));
        assert!(!mr("*/*").matches(&mt("inode/directory")));
        assert!(mr("inode/*").matches(&mt("inode/directory")));
        assert!(mr("inode/directory").matches(&mt("inode/directory")));
        // No implicit hierarchy in the core.
        assert!(!mr("application/octet-stream").matches(&mt("application/pdf")));
        assert!(!mr("text/plain").matches(&mt("text/markdown")));
    }

    #[test]
    fn hierarchy_only_adds_matches() {
        struct TextIsPlain;
        impl TypeHierarchy for TextIsPlain {
            fn declares_supertype(&self, m: &MediaType, r: &MediaRange) -> bool {
                m.type_() == "text" && *r == MediaRange::Exact("text".into(), "plain".into())
            }
        }
        assert!(mr("text/plain").matches_in(&mt("text/markdown"), &TextIsPlain));
        assert!(mr("image/*").matches_in(&mt("image/png"), &TextIsPlain));
        assert!(!mr("text/plain").matches_in(&mt("text/markdown"), &NoHierarchy));
    }
}
