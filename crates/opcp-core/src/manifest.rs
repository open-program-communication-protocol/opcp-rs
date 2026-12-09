//! Manifest (core, "Manifest") and the sender rule on offering receivers.

use serde_json::{Map, Value};

use crate::content::Content;
use crate::media::{MediaRange, TypeHierarchy};
use crate::name::Name;
use crate::operation::{Operation, operations_from_json};

/// Why a manifest field is invalid.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ManifestError {
    #[error("`id` must not be empty and must not contain `/`")]
    Id,
    #[error("invalid entry in `accepts`: {0}")]
    Accepts(#[from] crate::media::MediaError),
    #[error("a manifest is a JSON object")]
    NotAnObject,
    #[error("`{0}` is missing or of the wrong type")]
    Field(&'static str),
}

/// Native identifier of a program. Its syntax beyond this is set by the profile.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProgramId(String);

impl ProgramId {
    pub fn new(s: impl Into<String>) -> Result<Self, ManifestError> {
        let s = s.into();
        if s.is_empty() || s.contains('/') {
            return Err(ManifestError::Id);
        }
        Ok(Self(s))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What a program offers: the content it accepts and its operations. The
/// one that a program declares about itself, or the one that an instance
/// gives with `describe`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub id: ProgramId,
    pub name: Option<String>,
    /// Absent and empty are the same: the program accepts no content.
    pub accepts: Vec<MediaRange>,
    /// Program operations, with distinct names. Absent and empty are the
    /// same: the program declares no operations.
    pub operations: Vec<Operation>,
}

impl Manifest {
    pub fn new(id: ProgramId) -> Self {
        Self {
            id,
            name: None,
            accepts: Vec::new(),
            operations: Vec::new(),
        }
    }

    /// Reads a manifest from its JSON form. Unknown fields are ignored. A
    /// known field of the wrong type, an invalid `id` or an invalid entry
    /// of `accepts` makes it invalid; entries of `operations` that do not
    /// meet the requirements, and every entry whose `name` another entry
    /// repeats, are ignored. The syntax that a profile gives to `id` is
    /// checked by the profile.
    pub fn from_json(v: &Value) -> Result<Self, ManifestError> {
        let o = v.as_object().ok_or(ManifestError::NotAnObject)?;
        let id = o
            .get("id")
            .and_then(Value::as_str)
            .ok_or(ManifestError::Field("id"))?;
        let id = ProgramId::new(id)?;
        let name = match o.get("name") {
            None => None,
            Some(Value::String(n)) => Some(n.clone()),
            Some(_) => return Err(ManifestError::Field("name")),
        };
        let accepts = match o.get("accepts") {
            None => Vec::new(),
            Some(Value::Array(a)) => a
                .iter()
                .map(|r| {
                    let r = r.as_str().ok_or(ManifestError::Field("accepts"))?;
                    Ok(MediaRange::parse(r)?)
                })
                .collect::<Result<_, ManifestError>>()?,
            Some(_) => return Err(ManifestError::Field("accepts")),
        };
        let operations = match o.get("operations") {
            None => Vec::new(),
            Some(Value::Array(a)) => operations_from_json(a),
            Some(_) => return Err(ManifestError::Field("operations")),
        };
        Ok(Self {
            id,
            name,
            accepts,
            operations,
        })
    }

    /// The JSON form, without the fields that are absent or empty.
    pub fn to_json(&self) -> Value {
        let mut o = Map::new();
        o.insert("id".into(), self.id.as_str().into());
        if let Some(n) = &self.name {
            o.insert("name".into(), n.clone().into());
        }
        if !self.accepts.is_empty() {
            let a = self.accepts.iter().map(|r| Value::from(r.to_string()));
            o.insert("accepts".into(), Value::Array(a.collect()));
        }
        if !self.operations.is_empty() {
            let ops = self.operations.iter().map(Operation::to_json);
            o.insert("operations".into(), Value::Array(ops.collect()));
        }
        Value::Object(o)
    }

    /// The operation with this name, compared byte by byte.
    pub fn operation(&self, name: &str) -> Option<&Operation> {
        self.operations.iter().find(|o| o.name.as_str() == name)
    }

    /// Whether the names of `operations` are distinct, as a manifest that
    /// a party gives requires.
    pub fn has_distinct_operations(&self) -> bool {
        let mut seen = std::collections::BTreeSet::<&Name>::new();
        self.operations.iter().all(|o| seen.insert(&o.name))
    }

    /// The name a sender displays: the native one, then `name`, then `id`.
    pub fn display_name<'a>(&'a self, native: Option<&'a str>) -> &'a str {
        native.or(self.name.as_deref()).unwrap_or(self.id.as_str())
    }

    /// Whether some entry of `accepts` matches the content item.
    pub fn accepts_content<D, H>(
        &self,
        content: &Content<D, H>,
        hierarchy: &dyn TypeHierarchy,
    ) -> bool {
        crate::media::any_matches(&self.accepts, content.media_type(), hierarchy)
    }

    /// Whether a sender that offers receivers to choose from may offer this
    /// program for these items: it MUST NOT unless every item matches an
    /// entry of `accepts`.
    pub fn may_be_offered<D, H>(
        &self,
        content: &[Content<D, H>],
        hierarchy: &dyn TypeHierarchy,
    ) -> bool {
        crate::offer::accepts_all(&self.accepts, content, hierarchy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{MediaType, NoHierarchy};

    type C = Content<(), ()>;

    fn manifest(accepts: &[&str]) -> Manifest {
        Manifest {
            name: Some("Viewer".into()),
            accepts: accepts
                .iter()
                .map(|s| MediaRange::parse(s).unwrap())
                .collect(),
            ..Manifest::new(ProgramId::new("org.example.Viewer").unwrap())
        }
    }
    fn text(mt: &str) -> C {
        C::text(MediaType::parse(mt).unwrap(), "x").unwrap()
    }

    #[test]
    fn ids() {
        assert!(ProgramId::new("").is_err());
        assert!(ProgramId::new("a/b").is_err());
        assert!(ProgramId::new("org.gnome.Nautilus").is_ok());
    }

    #[test]
    fn json() {
        use serde_json::json;
        let m = Manifest::from_json(&json!({
            "id": "org.example.Viewer", "name": "Viewer", "accepts": ["text/*"],
            "operations": [{"name": "open"}, {"name": "_x"}, {"name": "zoom", "read_only": true}],
            "future": {}
        }))
        .unwrap();
        assert_eq!(m.operations.len(), 2);
        assert!(m.operation("zoom").unwrap().read_only);
        assert!(m.operation("Zoom").is_none());
        assert_eq!(
            m.to_json(),
            json!({"id": "org.example.Viewer", "name": "Viewer", "accepts": ["text/*"],
                   "operations": [{"name": "open"}, {"name": "zoom", "read_only": true}]})
        );
        assert_eq!(
            Manifest::from_json(&json!({"id": "x"})).unwrap().to_json(),
            json!({"id": "x"})
        );
        for bad in [
            json!([]),
            json!({}),
            json!({"id": ""}),
            json!({"id": "a/b"}),
            json!({"id": 1}),
            json!({"id": "x", "name": 1}),
            json!({"id": "x", "accepts": "text/plain"}),
            json!({"id": "x", "accepts": [1]}),
            json!({"id": "x", "accepts": ["*/plain"]}),
            json!({"id": "x", "operations": {}}),
        ] {
            assert!(Manifest::from_json(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn display_name_order() {
        let m = manifest(&[]);
        assert_eq!(m.display_name(Some("Native")), "Native");
        assert_eq!(m.display_name(None), "Viewer");
        let m = Manifest { name: None, ..m };
        assert_eq!(m.display_name(None), "org.example.Viewer");
    }

    #[test]
    fn offered_when_every_item_matches() {
        let m = manifest(&["text/*"]);
        assert!(m.may_be_offered(&[text("text/plain"), text("text/markdown")], &NoHierarchy));
        assert!(!m.may_be_offered(
            &[text("application/json"), text("text/markdown")],
            &NoHierarchy
        ));
        assert!(!m.may_be_offered(&[text("application/json")], &NoHierarchy));
        assert!(!manifest(&[]).may_be_offered(&[text("text/plain")], &NoHierarchy));
    }
}
