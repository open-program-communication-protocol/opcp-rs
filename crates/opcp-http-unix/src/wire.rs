//! The JSON form of the arguments and errors, as this binding carries them.
//!
//! In a marked content item, `data` is the integer of a later multipart part
//! and `handle` is the position of a file descriptor in the `SCM_RIGHTS`
//! message.

use std::collections::BTreeSet;
use std::fmt;

use opcp_core::call::check_fields;
use opcp_core::target::check_distinct;
use opcp_core::{
    Bytes, Call, Content, Deliver, Error, ErrorCode, Filename, Location, Marked, MediaRange,
    MediaType, Name, Object, Pointer, Target, TargetId,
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
    /// For an operation of the core: a code that is not of the core is
    /// `failed`.
    fn from(e: WireError) -> Self {
        Error {
            code: ErrorCode::from_code(&e.code),
            message: e.message,
            versions: e.versions,
        }
    }
}

impl WireError {
    /// For a program operation: also the codes that a program can name.
    pub fn into_program_error(self) -> Error {
        Error {
            code: ErrorCode::from_program_code(&self.code),
            message: self.message,
            versions: self.versions,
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

/// Whether a JSON object has the members of a content item with bytes that
/// a request marks: `data` or `handle`, whatever their values.
fn has_marked_bytes(v: &Value) -> bool {
    v.as_object()
        .is_some_and(|o| o.contains_key("data") || o.contains_key("handle"))
}

/// The content items that a request marks: for each pointer of the
/// `content` part, the object it identifies in the arguments, which has
/// `data` or `handle`. Two pointers to the same value, a pointer that
/// identifies nothing or something else, and an item that is not a valid
/// content item make the request `invalid`, and so do two items with the
/// same `data` or the same handle.
pub fn marked(arguments: &Value, pointers: &[String]) -> Result<Vec<Marked<u64, u64>>, Error> {
    let mut seen = BTreeSet::new();
    let mut handles = BTreeSet::new();
    let mut data = BTreeSet::new();
    let mut out = Vec::with_capacity(pointers.len());
    for p in pointers {
        let pointer = Pointer::parse(p).map_err(|e| Error::invalid(e.to_string()))?;
        let value = pointer
            .get(arguments)
            .filter(|v| has_marked_bytes(v))
            .ok_or_else(|| {
                Error::invalid(format!(
                    "{p:?} does not identify an item with data or handle"
                ))
            })?;
        if !seen.insert(pointer.clone()) {
            return Err(Error::invalid(format!("{p:?} marks the same item twice")));
        }
        let content = serde_json::from_value::<WireContent>(value.clone())
            .map_err(|e| Error::invalid(format!("{p}: {e}")))?
            .into_core()
            .map_err(|e| Error::invalid(format!("{p}: {}", e.message.unwrap_or_default())))?;
        match content.bytes() {
            Some(Bytes::Handle(h)) if !handles.insert(*h) => {
                return Err(Error::invalid(
                    "two content items must not refer to the same handle",
                ));
            }
            Some(Bytes::Data(d)) if !data.insert(*d) => {
                return Err(Error::invalid(
                    "two marked content items must not have the same data",
                ));
            }
            Some(Bytes::Handle(_) | Bytes::Data(_)) => {}
            _ => {
                return Err(Error::invalid(format!(
                    "{p}: data or handle must be an integer"
                )));
            }
        }
        out.push(Marked { pointer, content });
    }
    Ok(out)
}

/// The arguments of `deliver`, with its marked items in place. An item of
/// `content` that has `data` or `handle` and that the request does not mark
/// makes it `invalid`. Marked items elsewhere are in fields that are
/// ignored, and are dropped.
pub fn deliver_from<D, H>(
    arguments: Value,
    marked: Vec<Marked<D, H>>,
) -> Result<Deliver<D, H>, Error> {
    let wire: WireDeliver = serde_json::from_value(arguments.clone())
        .map_err(|e| Error::invalid(format!("arguments: {e}")))?;
    let mut marked: Vec<Option<Marked<D, H>>> = marked.into_iter().map(Some).collect();
    let raw = arguments["content"].as_array().cloned().unwrap_or_default();
    let mut content = Vec::with_capacity(wire.content.len());
    for (i, item) in wire.content.into_iter().enumerate() {
        let at = Pointer::root().push("content").push(i.to_string());
        let slot = marked
            .iter_mut()
            .find(|m| m.as_ref().is_some_and(|m| m.pointer == at));
        match slot.and_then(Option::take) {
            Some(m) => content.push(m.content),
            None if has_marked_bytes(&raw[i]) => {
                return Err(Error::invalid(format!(
                    "{at}: an item with data or handle that the request does not mark"
                )));
            }
            None => content.push(item.into_core()?.try_map(
                |_| Err(Error::invalid("unmarked data")),
                |_| Err(Error::invalid("unmarked handle")),
            )?),
        }
    }
    let target = wire
        .target
        .map(TargetId::new)
        .transpose()
        .map_err(|e| Error::invalid(e.to_string()))?;
    Ok(Deliver::new(content)
        .map_err(|e| Error::invalid(e.to_string()))?
        .with_target(target))
}

/// The arguments of `call`: a JSON object whose top-level fields are names.
/// The fields that start with `_` are removed, and with them the marked
/// items inside them.
pub fn call_from<D, H>(
    operation: Name,
    arguments: Value,
    marked: Vec<Marked<D, H>>,
) -> Result<Call<D, H>, Error> {
    let Value::Object(mut arguments) = arguments else {
        return Err(Error::invalid("the arguments are a JSON object"));
    };
    check_fields(&arguments)
        .map_err(|k| Error::invalid(format!("the field {k:?} is not a name")))?;
    opcp_core::call::strip_reserved(&mut arguments);
    let marked = marked
        .into_iter()
        .filter(|m| {
            m.pointer
                .tokens()
                .first()
                .is_some_and(|k| arguments.contains_key(k))
        })
        .collect();
    Ok(Call::received(operation, arguments, marked))
}

/// Takes the bytes out of content items, replacing them by indices: the
/// arguments with each marked item in its place, the pointers to them, the
/// data and the handles.
#[derive(Debug)]
pub struct Outgoing<D, H> {
    pub arguments: Value,
    pub pointers: Vec<String>,
    pub data: Vec<D>,
    pub handles: Vec<H>,
}

impl<D, H> Outgoing<D, H> {
    fn index(&mut self, c: Content<D, H>) -> IndexedContent {
        let (data, handles) = (&mut self.data, &mut self.handles);
        c.try_map::<_, _, std::convert::Infallible>(
            |d| {
                data.push(d);
                Ok(data.len() as u64 - 1)
            },
            |h| {
                handles.push(h);
                Ok(handles.len() as u64 - 1)
            },
        )
        .unwrap_or_else(|e| match e {})
    }

    fn empty(arguments: Value) -> Self {
        Self {
            arguments,
            pointers: Vec::new(),
            data: Vec::new(),
            handles: Vec::new(),
        }
    }

    /// `deliver`: items with `data` or `handle` are marked as
    /// `/content/<i>`.
    pub fn deliver(request: Deliver<D, H>) -> Self {
        let target = request.target().map(|t| t.as_str().to_owned());
        let mut out = Self::empty(Value::Null);
        let mut content = Vec::new();
        for (i, c) in request.into_content().into_iter().enumerate() {
            if matches!(c.bytes(), Some(Bytes::Data(_) | Bytes::Handle(_))) {
                out.pointers.push(format!("/content/{i}"));
            }
            content.push(WireContent::from_core(&out.index(c)));
        }
        out.arguments =
            serde_json::to_value(WireDeliver { content, target }).expect("arguments serialize");
        out
    }

    /// `call`: each attached item is written at its pointer, and marked
    /// when it has `data` or `handle`.
    pub fn call(request: Call<D, H>) -> (Name, Self) {
        let (name, arguments, content) = request.into_parts();
        let mut out = Self::empty(Value::Object(arguments));
        for Marked { pointer, content } in content {
            if matches!(content.bytes(), Some(Bytes::Data(_) | Bytes::Handle(_))) {
                out.pointers.push(pointer.to_string());
            }
            let item = WireContent::from_core(&out.index(content));
            let item = serde_json::to_value(item).expect("content serializes");
            let placed = pointer.set(&mut out.arguments, item);
            debug_assert!(placed, "attach checked the place");
        }
        (name, out)
    }
}

/// The result of a program operation as the sender reads it: a JSON object
/// whose top-level fields are names, without those that start with `_`.
pub fn call_result(body: &[u8]) -> Result<Object, String> {
    let Value::Object(mut o) = ijson(body)? else {
        return Err("not a JSON object".into());
    };
    check_fields(&o).map_err(|k| format!("the field {k:?} is not a name"))?;
    opcp_core::call::strip_reserved(&mut o);
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> Result<Deliver<u64, u64>, Error> {
        parse_marked(json, &[])
    }

    fn parse_marked(json: &str, pointers: &[&str]) -> Result<Deliver<u64, u64>, Error> {
        let v = ijson(json.as_bytes()).map_err(Error::invalid)?;
        if !v.is_object() {
            return Err(Error::invalid("not an object"));
        }
        let pointers: Vec<String> = pointers.iter().map(|p| p.to_string()).collect();
        let m = marked(&v, &pointers)?;
        deliver_from(v, m)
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
        let json = r#"{"content":[{"media_type":"text/plain","text":"hi","future":1},{"media_type":"application/pdf","handle":0,"location":"file:///a.pdf","filename":"a.pdf"}],"x":true}"#;
        let d = parse_marked(json, &["/content/1"]).unwrap();
        assert_eq!(d.content().len(), 2);
        assert_eq!(d.content()[0].bytes(), Some(&Bytes::Text("hi".into())));
        assert_eq!(d.content()[1].bytes(), Some(&Bytes::Handle(0)));
        // Unmarked, the item with a handle makes the request invalid.
        assert_eq!(parse(json).unwrap_err().code, ErrorCode::Invalid);
    }

    #[test]
    fn marks() {
        let two = r#"{"content":[{"media_type":"text/plain","data":0},{"media_type":"text/plain","handle":0}],"x":{"media_type":"text/plain","data":1}}"#;
        let d = parse_marked(two, &["/content/0", "/content/1"]).unwrap();
        assert_eq!(d.content()[0].bytes(), Some(&Bytes::Data(0)));
        // Marks in ignored fields are dropped.
        let d = parse_marked(two, &["/x", "/content/1", "/content/0"]).unwrap();
        assert_eq!(d.content().len(), 2);
        for bad in [
            // One item left unmarked.
            &["/content/0"][..],
            // The same item twice.
            &["/content/0", "/content/1", "/content/0"],
            // Pointers to nothing, to something without data or handle, or
            // malformed.
            &["/content/0", "/content/1", "/content/2"],
            &["/content/0", "/content/1", "/content"],
            &["/content/0", "/content/1", ""],
            &["/content/0", "/content/01"],
            &["content/0", "/content/1"],
        ] {
            assert_eq!(
                parse_marked(two, bad).unwrap_err().code,
                ErrorCode::Invalid,
                "{bad:?}"
            );
        }
        for bad in [
            r#"{"content":[{"media_type":"text/plain","data":null,"location":"file:///a"}]}"#,
            r#"{"content":[{"media_type":"text/plain","data":"0"}]}"#,
            r#"{"content":[{"media_type":"text/plain","handle":0,"text":"x"}]}"#,
            r#"{"content":[{"media_type":"text/plain","handle":0},{"media_type":"text/plain","handle":0}]}"#,
            r#"{"content":[{"media_type":"text/plain","data":0},{"media_type":"text/plain","data":0}]}"#,
        ] {
            let all: Vec<String> = (0..2).map(|i| format!("/content/{i}")).collect();
            let n = ijson(bad.as_bytes()).unwrap()["content"]
                .as_array()
                .unwrap()
                .len();
            let ptrs: Vec<&str> = all[..n].iter().map(String::as_str).collect();
            assert_eq!(
                parse_marked(bad, &ptrs).unwrap_err().code,
                ErrorCode::Invalid,
                "{bad}"
            );
        }
    }

    #[test]
    fn call_arguments() {
        let name = Name::new("export").unwrap();
        let v = ijson(br#"{"file":{"media_type":"application/pdf","handle":0},"_meta":{"media_type":"text/plain","data":0},"n":1}"#).unwrap();
        let m = marked(&v, &["/file".into(), "/_meta".into()]).unwrap();
        let c = call_from(name.clone(), v, m).unwrap();
        assert_eq!(c.arguments().len(), 2);
        assert!(!c.arguments().contains_key("_meta"));
        assert_eq!(c.content().len(), 1);
        assert_eq!(
            c.content_at("/file").unwrap().bytes(),
            Some(&Bytes::Handle(0))
        );
        // Not marked: just data of the program.
        let v = ijson(br#"{"x":{"data":0}}"#).unwrap();
        assert!(call_from::<u64, u64>(name.clone(), v, vec![]).is_ok());
        let v = ijson(br#"{"a b":1}"#).unwrap();
        assert_eq!(
            call_from::<u64, u64>(name.clone(), v, vec![])
                .unwrap_err()
                .code,
            ErrorCode::Invalid
        );
        assert!(call_from::<u64, u64>(name, Value::Array(vec![]), vec![]).is_err());
    }

    #[test]
    fn outgoing() {
        let mt = || MediaType::parse("text/plain").unwrap();
        let d = Deliver::new(vec![
            Content::text(mt(), "a").unwrap(),
            Content::<&str, i32>::handle(mt(), 7).unwrap(),
            Content::data(mt(), "bytes").unwrap(),
        ])
        .unwrap();
        let out = Outgoing::deliver(d);
        assert_eq!(out.pointers, ["/content/1", "/content/2"]);
        assert_eq!((out.data, out.handles), (vec!["bytes"], vec![7]));
        assert_eq!(out.arguments["content"][1]["handle"], 0);
        assert_eq!(out.arguments["content"][2]["data"], 0);

        let args = ijson(br#"{"files":[null,null],"n":1}"#)
            .unwrap()
            .as_object()
            .unwrap()
            .clone();
        let p = |s: &str| Pointer::parse(s).unwrap();
        let c = Call::new(Name::new("merge").unwrap(), args)
            .unwrap()
            .attach(
                p("/files/1"),
                Content::<&str, i32>::handle(mt(), 3).unwrap(),
            )
            .unwrap()
            .attach(p("/files/0"), Content::text(mt(), "inline").unwrap())
            .unwrap();
        let (name, out) = Outgoing::call(c);
        assert_eq!(name.as_str(), "merge");
        assert_eq!(out.pointers, ["/files/1"]);
        assert_eq!(out.arguments["files"][1]["handle"], 0);
        assert_eq!(out.arguments["files"][0]["text"], "inline");
    }

    #[test]
    fn results() {
        let r = call_result(br#"{"ok":true,"_meta":1}"#).unwrap();
        assert_eq!(Value::Object(r), serde_json::json!({"ok": true}));
        for bad in [&br#"[]"#[..], br#"{"a b":1}"#, br#"{"a":1,"a":1}"#, b""] {
            assert!(call_result(bad).is_err());
        }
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
