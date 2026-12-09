//! The `call` operation (core, "Operations"): performs a program operation.

use serde_json::{Map, Value};

use crate::content::Content;
use crate::name::{Name, is_name};
use crate::pointer::Pointer;

/// The arguments or the result of a program operation: a JSON object.
pub type Object = Map<String, Value>;

/// A content item that a request marks: one that has `data` or `handle`,
/// at the place in the arguments that its pointer identifies.
#[derive(Debug)]
pub struct Marked<D, H> {
    pub pointer: Pointer,
    pub content: Content<D, H>,
}

/// Arguments of `call`: the name of the program operation and its
/// arguments, with the content items that have `data` or `handle` held
/// apart, each with the place where it goes.
///
/// In the arguments that a receiver gets, the place of a marked item holds
/// its JSON form, where `data` and `handle` are the indices that the
/// binding used; its bytes are in [`Call::content`].
#[derive(Debug)]
pub struct Call<D, H> {
    operation: Name,
    arguments: Object,
    content: Vec<Marked<D, H>>,
}

/// Why the arguments of a program operation cannot be sent as they are.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CallError {
    #[error("the field {0:?} at the top level is not a name")]
    Field(String),
    #[error("{0}: no place for a content item there")]
    Place(String),
    #[error("two content items at {0}")]
    Repeated(String),
    #[error("a content item cannot be the arguments themselves")]
    Root,
}

impl<D, H> Call<D, H> {
    /// A call with these arguments. The fields at their top level are
    /// names.
    pub fn new(operation: Name, arguments: Object) -> Result<Self, CallError> {
        check_fields(&arguments).map_err(CallError::Field)?;
        Ok(Self {
            operation,
            arguments,
            content: Vec::new(),
        })
    }

    /// As the binding builds it on the receiving side, with the marked
    /// items already checked.
    pub fn received(operation: Name, arguments: Object, content: Vec<Marked<D, H>>) -> Self {
        Self {
            operation,
            arguments,
            content,
        }
    }

    /// Puts a content item at `pointer`, replacing what is there or adding
    /// a member to an existing object. The binding writes its JSON form
    /// there when it sends the call; until then the place holds `null`.
    pub fn attach(mut self, pointer: Pointer, content: Content<D, H>) -> Result<Self, CallError> {
        if pointer.tokens().is_empty() {
            return Err(CallError::Root);
        }
        if self.content.iter().any(|m| m.pointer == pointer) {
            return Err(CallError::Repeated(pointer.to_string()));
        }
        // An item placed inside another one is lost when the outer one is
        // written: refuse it.
        if self.content.iter().any(|m| {
            m.pointer.tokens().starts_with(pointer.tokens())
                || pointer.tokens().starts_with(m.pointer.tokens())
        }) {
            return Err(CallError::Place(pointer.to_string()));
        }
        let mut doc = Value::Object(std::mem::take(&mut self.arguments));
        let placed = pointer.set(&mut doc, Value::Null);
        let Value::Object(arguments) = doc else {
            unreachable!("the root is not replaced")
        };
        self.arguments = arguments;
        if !placed {
            return Err(CallError::Place(pointer.to_string()));
        }
        check_fields(&self.arguments).map_err(CallError::Field)?;
        self.content.push(Marked { pointer, content });
        Ok(self)
    }

    pub fn operation(&self) -> &Name {
        &self.operation
    }
    pub fn arguments(&self) -> &Object {
        &self.arguments
    }
    /// The content items with `data` or `handle`, in the order of the
    /// request.
    pub fn content(&self) -> &[Marked<D, H>] {
        &self.content
    }
    /// The content item at `pointer`, when the request marks one there.
    pub fn content_at(&self, pointer: &str) -> Option<&Content<D, H>> {
        let p = Pointer::parse(pointer).ok()?;
        self.content
            .iter()
            .find(|m| m.pointer == p)
            .map(|m| &m.content)
    }
    pub fn into_parts(self) -> (Name, Object, Vec<Marked<D, H>>) {
        (self.operation, self.arguments, self.content)
    }
}

/// Checks that every field at the top level of the arguments or result of a
/// program operation is a name. The error is the first one that is not.
pub fn check_fields(o: &Object) -> Result<(), String> {
    match o.keys().find(|k| !is_name(k)) {
        Some(k) => Err(k.clone()),
        None => Ok(()),
    }
}

/// Removes the fields at the top level whose names start with `_`. They are
/// reserved to the specification and this implementation knows none, so a
/// party ignores them, and removes them before validating against a
/// schema. Whether one was removed.
pub fn strip_reserved(o: &mut Object) -> bool {
    let before = o.len();
    o.retain(|k, _| !k.starts_with('_'));
    o.len() != before
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::MediaType;
    use serde_json::json;

    fn obj(v: Value) -> Object {
        v.as_object().unwrap().clone()
    }
    fn op() -> Name {
        Name::new("export").unwrap()
    }
    fn item() -> Content<u8, u8> {
        Content::data(MediaType::parse("application/pdf").unwrap(), 0).unwrap()
    }

    #[test]
    fn top_level_fields_are_names() {
        assert!(
            Call::<(), ()>::new(op(), obj(json!({"a": 1, "_b": 2, "c.d": {"any key": 1}}))).is_ok()
        );
        assert_eq!(
            Call::<(), ()>::new(op(), obj(json!({"a b": 1}))).unwrap_err(),
            CallError::Field("a b".into())
        );
        assert_eq!(check_fields(&obj(json!({"1": 0}))), Err("1".into()));
    }

    #[test]
    fn attach_places_items() {
        let p = |s: &str| Pointer::parse(s).unwrap();
        let c = Call::new(op(), obj(json!({"files": [0, 1], "opts": {}})))
            .unwrap()
            .attach(p("/file"), item())
            .unwrap()
            .attach(p("/files/1"), item())
            .unwrap()
            .attach(p("/opts/cover"), item())
            .unwrap();
        assert_eq!(
            Value::Object(c.arguments().clone()),
            json!({"file": null, "files": [0, null], "opts": {"cover": null}})
        );
        assert!(c.content_at("/files/1").is_some());
        assert!(c.content_at("/files/0").is_none());
        let again = |c: Call<u8, u8>, s: &str| c.attach(p(s), item()).unwrap_err();
        let c2 = Call::new(op(), obj(json!({"files": [0]}))).unwrap();
        assert_eq!(again(c2, "/files/1"), CallError::Place("/files/1".into()));
        let c3 = Call::new(op(), obj(json!({}))).unwrap();
        assert_eq!(again(c3, "/bad key"), CallError::Field("bad key".into()));
        let c4 = Call::new(op(), obj(json!({}))).unwrap();
        assert_eq!(again(c4, ""), CallError::Root);
        let c5 = Call::new(op(), obj(json!({})))
            .unwrap()
            .attach(p("/a"), item())
            .unwrap();
        assert_eq!(again(c5, "/a"), CallError::Repeated("/a".into()));
        let c6 = Call::new(op(), obj(json!({"a": {}})))
            .unwrap()
            .attach(p("/a/b"), item())
            .unwrap();
        assert_eq!(again(c6, "/a"), CallError::Place("/a".into()));
    }

    #[test]
    fn reserved_fields_are_stripped() {
        let mut o = obj(json!({"_meta": 1, "a": 2, "a_": 3}));
        assert!(strip_reserved(&mut o));
        assert_eq!(Value::Object(o.clone()), json!({"a": 2, "a_": 3}));
        assert!(!strip_reserved(&mut o));
    }
}
