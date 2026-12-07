//! The JSON form of the arguments and errors, as this binding carries them.
//!
//! In the arguments, `data` is the integer of a later multipart part and
//! `handle` is the position of a file descriptor in the `SCM_RIGHTS` message.

use std::collections::BTreeSet;
use std::fmt;

use opcp_core::target::check_distinct;
use opcp_core::{
    Bytes, Content, Deliver, Error, ErrorCode, Filename, Location, MediaRange, MediaType, Target,
    TargetId,
};
use serde::de::{self, DeserializeOwned, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Number, Value};

/// Largest integer that I-JSON (RFC 7493) can carry exactly.
pub const IJSON_MAX_INT: u64 = (1 << 53) - 1;

/// A content item as JSON. Unknown fields are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireContent {
    pub media_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<u64>,
}

/// Arguments of `deliver` as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireDeliver {
    pub content: Vec<WireContent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

/// A target as JSON. Unknown fields are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireTarget {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepts: Option<Vec<String>>,
}

/// The result of `targets` as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireTargets {
    pub targets: Vec<WireTarget>,
}

impl WireTargets {
    pub fn from_core(targets: &[Target]) -> Self {
        Self {
            targets: targets
                .iter()
                .map(|t| WireTarget {
                    id: t.id.as_str().to_owned(),
                    name: t.name.clone(),
                    accepts: (!t.accepts.is_empty())
                        .then(|| t.accepts.iter().map(|r| r.to_string()).collect()),
                })
                .collect(),
        }
    }

    /// The targets, when every one is valid and their identifiers are
    /// distinct.
    pub fn into_core(self) -> Result<Vec<Target>, String> {
        let targets = self
            .targets
            .into_iter()
            .map(|t| {
                let id = TargetId::new(t.id).map_err(|e| e.to_string())?;
                let accepts = t
                    .accepts
                    .unwrap_or_default()
                    .iter()
                    .map(|r| MediaRange::parse(r).map_err(|e| format!("accepts: {e}")))
                    .collect::<Result<_, _>>()?;
                Ok(Target::new(id, t.name, accepts))
            })
            .collect::<Result<Vec<_>, String>>()?;
        check_distinct(&targets).map_err(|e| e.to_string())?;
        Ok(targets)
    }
}

/// Reads a JSON text that follows I-JSON (RFC 7493): UTF-8, no duplicate
/// member names, and no surrogate or noncharacter code points in strings.
/// Numbers are read as JSON numbers.
pub fn ijson(bytes: &[u8]) -> Result<Value, String> {
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let IJson(v) = IJson::deserialize(&mut de).map_err(|e| e.to_string())?;
    de.end().map_err(|e| e.to_string())?;
    Ok(v)
}

/// Reads a JSON object that follows I-JSON into `T`.
pub fn ijson_object<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
    let v = ijson(bytes)?;
    if !v.is_object() {
        return Err("not a JSON object".into());
    }
    serde_json::from_value(v).map_err(|e| e.to_string())
}

struct IJson(Value);

impl<'de> Deserialize<'de> for IJson {
    fn deserialize<De: Deserializer<'de>>(d: De) -> Result<Self, De::Error> {
        d.deserialize_any(IJsonVisitor).map(IJson)
    }
}

/// A noncharacter: U+FDD0 to U+FDEF, and the last two code points of each
/// plane. Surrogates cannot be in a Rust string.
fn is_noncharacter(c: char) -> bool {
    let c = u32::from(c);
    (0xFDD0..=0xFDEF).contains(&c) || c & 0xFFFE == 0xFFFE
}

fn check_text<E: de::Error>(s: &str) -> Result<(), E> {
    match s.chars().find(|c| is_noncharacter(*c)) {
        Some(c) => Err(E::custom(format!("noncharacter U+{:04X}", u32::from(c)))),
        None => Ok(()),
    }
}

struct IJsonVisitor;

impl<'de> Visitor<'de> for IJsonVisitor {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an I-JSON value")
    }
    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }
    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(Value::from(v))
    }
    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(Value::from(v))
    }
    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Value, E> {
        Number::from_f64(v)
            .map(Value::Number)
            .ok_or_else(|| E::custom("number out of range"))
    }
    fn visit_str<E: de::Error>(self, v: &str) -> Result<Value, E> {
        check_text(v)?;
        Ok(Value::String(v.to_owned()))
    }
    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut out = Vec::new();
        while let Some(IJson(v)) = seq.next_element()? {
            out.push(v);
        }
        Ok(Value::Array(out))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut out = Map::new();
        let mut seen = BTreeSet::new();
        while let Some(key) = map.next_key::<String>()? {
            check_text(&key)?;
            if !seen.insert(key.clone()) {
                return Err(de::Error::custom(format!("duplicate member {key:?}")));
            }
            let IJson(v) = map.next_value()?;
            out.insert(key, v);
        }
        Ok(Value::Object(out))
    }
}

/// An error as JSON. Read leniently: a known field with an unexpected type
/// is left out, so that the code is still taken from the body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WireError {
    pub code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub versions: Vec<u64>,
}

impl WireError {
    /// Reads an error body; `None` when it does not contain an error, which
    /// is encoded as the arguments are: a JSON object that follows I-JSON.
    pub fn parse(body: &[u8]) -> Option<Self> {
        let v = ijson(body).ok()?;
        let o = v.as_object()?;
        Some(Self {
            code: o.get("code")?.as_str()?.to_owned(),
            message: o.get("message").and_then(|m| m.as_str()).map(String::from),
            versions: o
                .get("versions")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|n| n.as_u64()).collect())
                .unwrap_or_default(),
        })
    }
}

impl From<&Error> for WireError {
    fn from(e: &Error) -> Self {
        Self {
            code: e.code.as_str().to_owned(),
            message: e.message.clone(),
            versions: e.versions.clone(),
        }
    }
}

impl From<WireError> for Error {
    fn from(e: WireError) -> Self {
        Error {
            code: ErrorCode::from_code(&e.code),
            message: e.message,
            versions: e.versions,
        }
    }
}

/// Content whose `data` and `handle` are still wire indices.
pub type IndexedContent = Content<u64, u64>;

impl WireContent {
    /// Builds the core content item, with indices for `data` and `handle`.
    pub fn into_core(self) -> Result<IndexedContent, Error> {
        let media_type = MediaType::parse(&self.media_type)
            .map_err(|e| Error::invalid(format!("media_type: {e}")))?;
        let n = [
            self.text.is_some(),
            self.data.is_some(),
            self.handle.is_some(),
        ]
        .iter()
        .filter(|b| **b)
        .count();
        if n > 1 {
            return Err(Error::invalid(
                "a content item must not contain more than one of text, data and handle",
            ));
        }
        for idx in [self.data, self.handle].into_iter().flatten() {
            if idx > IJSON_MAX_INT {
                return Err(Error::invalid("index out of the I-JSON range"));
            }
        }
        let bytes = match (self.text, self.data, self.handle) {
            (Some(t), _, _) => Some(Bytes::Text(t)),
            (_, Some(d), _) => Some(Bytes::Data(d)),
            (_, _, Some(h)) => Some(Bytes::Handle(h)),
            _ => None,
        };
        let location = self
            .location
            .map(Location::new)
            .transpose()
            .map_err(|e| Error::invalid(e.to_string()))?;
        let mut c =
            Content::new(media_type, location, bytes).map_err(|e| Error::invalid(e.to_string()))?;
        if let Some(f) = self.filename {
            c = c.with_filename(Filename::new(f).map_err(|e| Error::invalid(e.to_string()))?);
        }
        Ok(c)
    }

    /// The JSON form of a content item whose indices have been assigned.
    pub fn from_core(c: &IndexedContent) -> Self {
        let (mut text, mut data, mut handle) = (None, None, None);
        match c.bytes() {
            Some(Bytes::Text(t)) => text = Some(t.clone()),
            Some(Bytes::Data(d)) => data = Some(*d),
            Some(Bytes::Handle(h)) => handle = Some(*h),
            None => {}
        }
        Self {
            media_type: c.media_type().as_str().to_owned(),
            filename: c.filename().map(|f| f.as_str().to_owned()),
            location: c.location().map(|l| l.as_str().to_owned()),
            text,
            data,
            handle,
        }
    }
}

impl WireDeliver {
    pub fn into_core(self) -> Result<Deliver<u64, u64>, Error> {
        let content = self
            .content
            .into_iter()
            .map(WireContent::into_core)
            .collect::<Result<Vec<_>, _>>()?;
        let target = self
            .target
            .map(TargetId::new)
            .transpose()
            .map_err(|e| Error::invalid(e.to_string()))?;
        let d = Deliver::new(content)
            .map_err(|e| Error::invalid(e.to_string()))?
            .with_target(target);
        d.check_handles()
            .map_err(|e| Error::invalid(e.to_string()))?;
        Ok(d)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> Result<Deliver<u64, u64>, Error> {
        ijson_object::<WireDeliver>(json.as_bytes())
            .map_err(Error::invalid)?
            .into_core()
    }

    #[test]
    fn error_bodies() {
        let e = WireError::parse(br#"{"code":"denied","message":"no"}"#).unwrap();
        assert_eq!(
            (e.code.as_str(), e.message.as_deref()),
            ("denied", Some("no"))
        );
        for bad in [
            r#"{"code":"denied","code":"failed"}"#,
            r#"{"code":"denied","message":"\udc00"}"#,
            r#"["denied"]"#,
            r#"{"code":1}"#,
            "",
        ] {
            assert!(WireError::parse(bad.as_bytes()).is_none(), "{bad}");
        }
    }

    #[test]
    fn target_argument() {
        let d = parse(r#"{"content":[{"media_type":"text/plain","text":"hi"}],"target":"p 1"}"#)
            .unwrap();
        assert_eq!(d.target().unwrap().as_str(), "p 1");
        let d = parse(r#"{"content":[{"media_type":"text/plain","text":"hi"}]}"#).unwrap();
        assert_eq!(d.target(), None);
        for bad in [
            r#"{"content":[{"media_type":"text/plain","text":"hi"}],"target":""}"#,
            r#"{"content":[{"media_type":"text/plain","text":"hi"}],"target":1}"#,
        ] {
            assert_eq!(parse(bad).unwrap_err().code, ErrorCode::Invalid, "{bad}");
        }
    }

    #[test]
    fn i_json() {
        assert!(ijson(br#"{"a":[1,2.5,null,true,"x"],"b":{"c":"d"}}"#).is_ok());
        for bad in [
            &br#"{"a":1,"a":2}"#[..],
            br#"{"a":{"b":1,"b":1}}"#,
            br#"[{"x":1,"x":1}]"#,
            br#"{"a":"\ud800"}"#,
            br#"{"a":"\udc00x"}"#,
            "{\"a\":\"\u{fdd0}\"}".as_bytes(),
            br#"{"a":"\uffff"}"#,
            br#"{"\ufffe":1}"#,
            "{\"a\":\"\u{1fffe}\"}".as_bytes(),
            b"{\"a\":\"\xff\"}",
            br#"{"a":1} x"#,
        ] {
            assert!(ijson(bad).is_err(), "{}", String::from_utf8_lossy(bad));
        }
        assert!(ijson_object::<WireDeliver>(b"[]").is_err());
        // A known field repeated and an unknown field repeated.
        assert!(
            parse(r#"{"content":[{"media_type":"text/plain","text":"a"}],"x":1,"x":2}"#).is_err()
        );
    }

    #[test]
    fn targets_result() {
        let r: WireTargets = ijson_object(
            br#"{"targets":[{"id":"a","name":"A","accepts":["text/*"],"future":1},{"id":"b","name":"B"}],"x":0}"#,
        )
        .unwrap();
        let t = r.into_core().unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].accepts, vec![MediaRange::parse("text/*").unwrap()]);
        assert!(t[1].accepts.is_empty());
        let back = serde_json::to_string(&WireTargets::from_core(&t)).unwrap();
        assert_eq!(
            back,
            r#"{"targets":[{"id":"a","name":"A","accepts":["text/*"]},{"id":"b","name":"B"}]}"#
        );
        for bad in [
            r#"{"targets":[{"id":"","name":"A"}]}"#,
            r#"{"targets":[{"id":"a","name":"A"},{"id":"a","name":"B"}]}"#,
            r#"{"targets":[{"id":"a","name":"A","accepts":["*/x"]}]}"#,
        ] {
            let r: WireTargets = ijson_object(bad.as_bytes()).unwrap();
            assert!(r.into_core().is_err(), "{bad}");
        }
        for bad in [r#"{}"#, r#"{"targets":[{"id":"a"}]}"#, r#"{"targets":{}}"#] {
            assert!(
                ijson_object::<WireTargets>(bad.as_bytes()).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn reads_items_and_ignores_unknown_fields() {
        let d = parse(r#"{"content":[{"media_type":"text/plain","text":"hi","future":1},{"media_type":"application/pdf","handle":0,"location":"file:///a.pdf","filename":"a.pdf"}],"x":true}"#).unwrap();
        assert_eq!(d.content().len(), 2);
        assert_eq!(d.content()[0].bytes(), Some(&Bytes::Text("hi".into())));
        assert_eq!(d.content()[1].bytes(), Some(&Bytes::Handle(0)));
    }

    #[test]
    fn invalid_arguments() {
        for bad in [
            r#"{"content":[]}"#,
            r#"{"content":[{"media_type":"text/plain"}]}"#,
            r#"{"content":[{"media_type":"text/plain","text":"a","data":0}]}"#,
            r#"{"content":[{"media_type":"text/*","text":"a"}]}"#,
            r#"{"content":[{"media_type":"text/plain","data":-1}]}"#,
            r#"{"content":[{"media_type":"text/plain","data":1.5}]}"#,
            r#"{"content":[{"media_type":"text/plain","data":9007199254740992}]}"#,
            r#"{"content":[{"media_type":"text/plain","text":"a","filename":"../x"}]}"#,
            r#"{"content":[{"media_type":"text/plain","text":"a","text":"b"}]}"#,
            r#"{"content":[{"media_type":"text/plain","handle":0},{"media_type":"text/plain","handle":0}]}"#,
        ] {
            let e = parse(bad).expect_err(bad);
            assert_eq!(e.code, ErrorCode::Invalid, "{bad}");
        }
    }

    #[test]
    fn errors_are_read_leniently() {
        let e = WireError::parse(
            br#"{"code":"unsupported_version","versions":[0,2,"x",-1],"message":5}"#,
        )
        .unwrap();
        assert_eq!(e.code, "unsupported_version");
        assert_eq!(e.versions, vec![0, 2]);
        assert_eq!(e.message, None);
        assert!(WireError::parse(br#"{"message":"no code"}"#).is_none());
        assert!(WireError::parse(b"oops").is_none());
        let out =
            serde_json::to_string(&WireError::from(&Error::unsupported_version("v"))).unwrap();
        assert_eq!(
            out,
            r#"{"code":"unsupported_version","message":"v","versions":[0]}"#
        );
        let out = serde_json::to_string(&WireError::from(&Error::new(ErrorCode::Denied))).unwrap();
        assert_eq!(out, r#"{"code":"denied"}"#);
    }

    #[test]
    fn round_trip() {
        let w = WireContent {
            media_type: "image/png".into(),
            filename: Some("a.png".into()),
            location: None,
            text: None,
            data: Some(3),
            handle: None,
        };
        assert_eq!(WireContent::from_core(&w.clone().into_core().unwrap()), w);
    }
}
