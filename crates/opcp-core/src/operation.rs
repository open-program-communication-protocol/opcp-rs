//! Program operations (core, "Program operations") and their schemas.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use crate::name::Name;
use crate::pointer::Pointer;

/// The draft of JSON Schema that schemas follow.
pub const SCHEMA_DIALECT: &str = "https://json-schema.org/draft/2020-12/schema";

/// The definition of `Content` in the schema of this specification: the
/// only `$ref` of a schema that does not resolve within it.
pub const CONTENT_REF: &str =
    "https://open-program-communication-protocol.github.io/opcp/schema/v0.json#/$defs/Content";

/// How deep a party walks a schema written by another.
pub const MAX_SCHEMA_DEPTH: usize = 64;

/// A program operation as a manifest declares it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operation {
    /// Chosen by the program; never one that starts with `_`.
    pub name: Name,
    /// Name to display. Untrusted text.
    pub title: Option<String>,
    /// What the operation does, for people. Untrusted text.
    pub description: Option<String>,
    /// Schema of the arguments. Without it the operation takes no
    /// arguments: they are the empty object.
    pub input_schema: Option<Schema>,
    /// Schema of the result. Without it the manifest does not describe it.
    pub output_schema: Option<Schema>,
    /// The receiver states that the operation changes nothing, in the
    /// receiver or outside it. Absent is `false`.
    pub read_only: bool,
}

impl Operation {
    pub fn new(name: Name) -> Result<Self, OperationError> {
        if name.is_reserved() {
            return Err(OperationError::Reserved(name.as_str().to_owned()));
        }
        Ok(Self {
            name,
            title: None,
            description: None,
            input_schema: None,
            output_schema: None,
            read_only: false,
        })
    }

    /// Reads an entry of `operations`. Unknown fields are ignored; an entry
    /// that does not meet the requirements of the core is an error, and the
    /// party ignores it.
    pub fn from_json(v: &Value) -> Result<Self, OperationError> {
        let o = v.as_object().ok_or(OperationError::NotAnObject)?;
        let name = o
            .get("name")
            .and_then(Value::as_str)
            .ok_or(OperationError::Field("name"))?;
        let name = Name::new(name).map_err(|_| OperationError::Field("name"))?;
        let mut op = Self::new(name)?;
        op.title = optional_string(o, "title")?;
        op.description = optional_string(o, "description")?;
        op.input_schema = optional_schema(o, "input_schema")?;
        op.output_schema = optional_schema(o, "output_schema")?;
        op.read_only = match o.get("read_only") {
            None => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err(OperationError::Field("read_only")),
        };
        Ok(op)
    }

    /// The JSON form, without the fields that are absent or `false`.
    pub fn to_json(&self) -> Value {
        let mut o = Map::new();
        o.insert("name".into(), self.name.as_str().into());
        if let Some(t) = &self.title {
            o.insert("title".into(), t.clone().into());
        }
        if let Some(d) = &self.description {
            o.insert("description".into(), d.clone().into());
        }
        if let Some(s) = &self.input_schema {
            o.insert("input_schema".into(), s.as_json().clone());
        }
        if let Some(s) = &self.output_schema {
            o.insert("output_schema".into(), s.as_json().clone());
        }
        if self.read_only {
            o.insert("read_only".into(), true.into());
        }
        Value::Object(o)
    }
}

fn optional_string(
    o: &Map<String, Value>,
    f: &'static str,
) -> Result<Option<String>, OperationError> {
    match o.get(f) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(OperationError::Field(f)),
    }
}

fn optional_schema(
    o: &Map<String, Value>,
    f: &'static str,
) -> Result<Option<Schema>, OperationError> {
    o.get(f)
        .map(|v| Schema::new(v.clone()).map_err(|e| OperationError::Schema(f, e)))
        .transpose()
}

/// The entries of `operations` that apply: those that meet the
/// requirements, except every entry whose `name` another entry repeats.
/// Entries are compared by the value of their `name` member, whether or not
/// the rest of the entry is valid.
pub fn operations_from_json(entries: &[Value]) -> Vec<Operation> {
    let names: Vec<Option<&Value>> = entries
        .iter()
        .map(|e| e.as_object().and_then(|o| o.get("name")))
        .collect();
    let repeated = |i: usize| {
        names[i].is_some_and(|n| {
            names
                .iter()
                .enumerate()
                .any(|(j, m)| j != i && *m == Some(n))
        })
    };
    entries
        .iter()
        .enumerate()
        .filter(|(i, _)| !repeated(*i))
        .filter_map(|(_, e)| Operation::from_json(e).ok())
        .collect()
}

/// Why an entry of `operations` does not meet the requirements.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OperationError {
    #[error("an operation is a JSON object")]
    NotAnObject,
    #[error("the name {0:?} is reserved to the specification")]
    Reserved(String),
    #[error("`{0}` is missing or of the wrong type")]
    Field(&'static str),
    #[error("`{0}`: {1}")]
    Schema(&'static str, SchemaError),
}

/// A JSON Schema of draft 2020-12 that describes only objects, as
/// `input_schema` and `output_schema` require.
///
/// What is checked: the top level is an object with `"type": "object"`;
/// `$schema`, when present, is the 2020-12 dialect; no subschema has `$id`;
/// and every `$ref` and `$dynamicRef` is [`CONTENT_REF`] or `#` followed by
/// a JSON Pointer that identifies a subschema or by an `$anchor` or
/// `$dynamicAnchor` of the schema. A schema nested deeper than
/// [`MAX_SCHEMA_DEPTH`] is rejected. That a schema is otherwise a valid JSON
/// Schema is not checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schema(Value);

/// Why a schema is not accepted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SchemaError {
    #[error("the top level must be an object with \"type\": \"object\"")]
    NotObjectType,
    #[error("`$schema` must be {SCHEMA_DIALECT}")]
    Dialect,
    #[error("the reference {0:?} does not resolve within the schema")]
    Unresolved(String),
    #[error("a schema must not contain `$id`")]
    Id,
    #[error("nested deeper than {MAX_SCHEMA_DEPTH}")]
    TooDeep,
}

impl Schema {
    pub fn new(v: Value) -> Result<Self, SchemaError> {
        let o = v.as_object().ok_or(SchemaError::NotObjectType)?;
        if o.get("type") != Some(&Value::String("object".into())) {
            return Err(SchemaError::NotObjectType);
        }
        match o.get("$schema") {
            None => {}
            Some(Value::String(s)) if s == SCHEMA_DIALECT => {}
            Some(_) => return Err(SchemaError::Dialect),
        }
        let mut walk = Walk::default();
        walk.schema(&v, 0)?;
        for r in &walk.refs {
            if r != CONTENT_REF && !resolves(&v, r, &walk.anchors) {
                return Err(SchemaError::Unresolved(r.clone()));
            }
        }
        Ok(Self(v))
    }
    pub fn as_json(&self) -> &Value {
        &self.0
    }
    pub fn into_json(self) -> Value {
        self.0
    }
}

/// What walking a schema collects.
#[derive(Default)]
struct Walk {
    refs: Vec<String>,
    anchors: BTreeSet<String>,
}

/// Keywords of 2020-12 whose value is a schema.
const SCHEMA_KEYWORDS: &[&str] = &[
    "additionalProperties",
    "propertyNames",
    "items",
    "contains",
    "if",
    "then",
    "else",
    "not",
    "unevaluatedItems",
    "unevaluatedProperties",
    "contentSchema",
];
/// Keywords whose value is an array of schemas.
const ARRAY_KEYWORDS: &[&str] = &["allOf", "anyOf", "oneOf", "prefixItems"];
/// Keywords whose value is an object of schemas. `definitions` is not a
/// keyword of 2020-12, but schemas use it as `$defs`.
const MAP_KEYWORDS: &[&str] = &[
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
];

impl Walk {
    fn schema(&mut self, v: &Value, depth: usize) -> Result<(), SchemaError> {
        if depth > MAX_SCHEMA_DEPTH {
            return Err(SchemaError::TooDeep);
        }
        let Value::Object(o) = v else {
            return Ok(()); // `true`, `false`, or not a schema.
        };
        if o.contains_key("$id") {
            return Err(SchemaError::Id);
        }
        for k in ["$ref", "$dynamicRef"] {
            if let Some(Value::String(r)) = o.get(k) {
                self.refs.push(r.clone());
            }
        }
        for k in ["$anchor", "$dynamicAnchor"] {
            if let Some(Value::String(a)) = o.get(k) {
                self.anchors.insert(a.clone());
            }
        }
        for k in SCHEMA_KEYWORDS {
            if let Some(s) = o.get(*k) {
                self.schema(s, depth + 1)?;
            }
        }
        for k in ARRAY_KEYWORDS {
            if let Some(Value::Array(a)) = o.get(*k) {
                for s in a {
                    self.schema(s, depth + 1)?;
                }
            }
        }
        for k in MAP_KEYWORDS {
            if let Some(Value::Object(m)) = o.get(*k) {
                for s in m.values() {
                    self.schema(s, depth + 1)?;
                }
            }
        }
        Ok(())
    }
}

/// Whether a reference resolves within `root`, without a base URI.
fn resolves(root: &Value, r: &str, anchors: &BTreeSet<String>) -> bool {
    let Some(fragment) = r.strip_prefix('#') else {
        return false;
    };
    let Some(fragment) = percent_decode(fragment) else {
        return false;
    };
    if fragment.is_empty() || fragment.starts_with('/') {
        return Pointer::parse(&fragment)
            .ok()
            .and_then(|p| p.get(root))
            .is_some_and(|v| v.is_object() || v.is_boolean());
    }
    anchors.contains(&fragment)
}

fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(h, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema(v: Value) -> Result<Schema, SchemaError> {
        Schema::new(v)
    }

    #[test]
    fn schemas_describe_objects() {
        assert!(schema(json!({"type": "object"})).is_ok());
        assert!(schema(json!({"$schema": SCHEMA_DIALECT, "type": "object"})).is_ok());
        for bad in [
            json!(true),
            json!({}),
            json!({"type": "string"}),
            json!({"type": ["object"]}),
        ] {
            assert_eq!(schema(bad), Err(SchemaError::NotObjectType));
        }
        assert_eq!(
            schema(json!({"$schema": "http://json-schema.org/draft-07/schema#", "type": "object"})),
            Err(SchemaError::Dialect)
        );
    }

    #[test]
    fn references_resolve_within() {
        let ok = json!({
            "type": "object",
            "$defs": {"t": {"type": "string"}, "a b": {"$anchor": "here"}},
            "properties": {
                "x": {"$ref": "#/$defs/t"},
                "y": {"$ref": "#/$defs/a%20b"},
                "z": {"$ref": "#here"},
                "self": {"$ref": "#"},
                "file": {"$ref": CONTENT_REF},
                "list": {"type": "array", "items": {"$ref": "#/properties/x"}},
                "$ref": {"const": {"$ref": "http://not.a/keyword"}}
            }
        });
        assert!(schema(ok).is_ok());
        for bad in [
            "#/$defs/missing",
            "#nowhere",
            "other.json",
            "https://example.org/s.json",
            "https://open-program-communication-protocol.github.io/opcp/schema/v0.json#/$defs/Target",
            "#/$defs/t/type",
        ] {
            let s = json!({"type": "object", "$defs": {"t": {"type": "string"}}, "properties": {"x": {"$ref": bad}}});
            assert_eq!(schema(s), Err(SchemaError::Unresolved(bad.into())), "{bad}");
        }
        let dynamic = json!({"type": "object", "properties": {"x": {"$dynamicRef": "#node"}}});
        assert!(schema(dynamic.clone()).is_err());
        let mut with_anchor = dynamic;
        with_anchor["$dynamicAnchor"] = json!("node");
        assert!(schema(with_anchor).is_ok());
    }

    #[test]
    fn nested_ids_and_depth() {
        let s = json!({"type": "object", "properties": {"x": {"$id": "x.json"}}});
        assert_eq!(schema(s), Err(SchemaError::Id));
        assert_eq!(
            schema(json!({"$id": "urn:x", "type": "object"})),
            Err(SchemaError::Id)
        );
        let mut deep = json!({"type": "string"});
        for _ in 0..=MAX_SCHEMA_DEPTH {
            deep = json!({"not": deep});
        }
        deep["type"] = json!("object");
        assert_eq!(schema(deep), Err(SchemaError::TooDeep));
    }

    #[test]
    fn entries() {
        let op = Operation::from_json(&json!({
            "name": "export", "title": "Export", "description": "d",
            "input_schema": {"type": "object"}, "read_only": true, "future": 1
        }))
        .unwrap();
        assert_eq!(op.name.as_str(), "export");
        assert!(op.read_only);
        assert_eq!(
            op.to_json(),
            json!({"name": "export", "title": "Export", "description": "d", "input_schema": {"type": "object"}, "read_only": true})
        );
        for bad in [
            json!("export"),
            json!({}),
            json!({"name": "_x"}),
            json!({"name": "a b"}),
            json!({"name": "x", "title": 1}),
            json!({"name": "x", "read_only": "yes"}),
            json!({"name": "x", "input_schema": {"type": "string"}}),
            json!({"name": "x", "output_schema": {"type": "object", "$ref": "#/nope"}}),
        ] {
            assert!(Operation::from_json(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn invalid_and_repeated_entries_are_ignored() {
        let entries = [
            json!({"name": "a"}),
            json!({"name": "b"}),
            json!({"name": "b", "title": "again"}),
            json!({"name": "c", "read_only": 1}),
            json!({"name": "d"}),
            json!({"name": "d", "read_only": 1}),
            json!(7),
            json!({"name": "e"}),
        ];
        let names: Vec<String> = operations_from_json(&entries)
            .into_iter()
            .map(|o| o.name.as_str().to_owned())
            .collect();
        assert_eq!(names, ["a", "e"]);
    }
}
