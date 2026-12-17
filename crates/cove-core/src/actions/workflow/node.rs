//! The YAML of a workflow as an ordered tree, and its JSON text.
//!
//! JSON is valid YAML, so the single-job workflow handed to a runner is written as JSON: no YAML emitter
//! is needed and no string needs quoting rules. Maps keep the order of the file.

use serde_json::{Number, Value};
use yaml_rust2::{Yaml, YamlLoader};

/// Why a workflow could not be read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct WorkflowError(pub String);

impl WorkflowError {
    pub(crate) fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }
}

/// The longest workflow file read.
pub const FILE_MAX_BYTES: usize = 512 * 1024;
const DEPTH_MAX: usize = 64;

/// A YAML value.
#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    /// `null`, `~` or nothing.
    Null,
    /// `true` or `false`.
    Bool(bool),
    /// An integer.
    Int(i64),
    /// A number with a fraction or exponent, as written (`3.10` stays `3.10`).
    Real(String),
    /// A string.
    Str(String),
    /// A sequence.
    Seq(Vec<Node>),
    /// A mapping, in file order.
    Map(Vec<(String, Node)>),
}

impl Node {
    /// Reads the single document of `text`.
    ///
    /// Errors: the text is not YAML, has several documents, uses an alias, nests too deeply, or is too big.
    pub fn parse(text: &str) -> Result<Node, WorkflowError> {
        if text.len() > FILE_MAX_BYTES {
            return Err(WorkflowError::new("the workflow file is too large"));
        }
        let mut docs =
            YamlLoader::load_from_str(text).map_err(|e| WorkflowError::new(format!("invalid YAML: {e}")))?;
        if docs.len() > 1 {
            return Err(WorkflowError::new(
                "the workflow file has more than one YAML document",
            ));
        }
        match docs.pop() {
            Some(doc) => convert(&doc, 0),
            None => Ok(Node::Null),
        }
    }

    /// The value of `key` of a mapping (the first one, ignoring case for the keys the schema defines is not
    /// done: workflow keys are case sensitive).
    pub fn get(&self, key: &str) -> Option<&Node> {
        match self {
            Node::Map(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// The text of a string, number or boolean scalar.
    pub fn scalar(&self) -> Option<String> {
        match self {
            Node::Str(s) => Some(s.clone()),
            Node::Int(i) => Some(i.to_string()),
            Node::Real(r) => Some(r.clone()),
            Node::Bool(b) => Some(b.to_string()),
            _ => None,
        }
    }

    /// The string, when it is one.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Node::Str(s) => Some(s),
            _ => None,
        }
    }

    /// The elements of a sequence.
    pub fn as_seq(&self) -> Option<&[Node]> {
        match self {
            Node::Seq(items) => Some(items),
            _ => None,
        }
    }

    /// The entries of a mapping.
    pub fn as_map(&self) -> Option<&[(String, Node)]> {
        match self {
            Node::Map(entries) => Some(entries),
            _ => None,
        }
    }

    /// Whether it is `null`.
    pub fn is_null(&self) -> bool {
        matches!(self, Node::Null)
    }

    /// A string or a sequence of strings, as a list of strings.
    pub fn string_list(&self) -> Vec<String> {
        match self {
            Node::Seq(items) => items.iter().filter_map(Node::scalar).collect(),
            Node::Null => Vec::new(),
            other => other.scalar().into_iter().collect(),
        }
    }

    /// As a JSON value (for expressions); a mapping loses its order.
    pub fn to_json(&self) -> Value {
        match self {
            Node::Null => Value::Null,
            Node::Bool(b) => Value::Bool(*b),
            Node::Int(i) => Value::Number(Number::from(*i)),
            Node::Real(r) => r
                .parse::<f64>()
                .ok()
                .and_then(Number::from_f64)
                .map_or_else(|| Value::String(r.clone()), Value::Number),
            Node::Str(s) => Value::String(s.clone()),
            Node::Seq(items) => Value::Array(items.iter().map(Node::to_json).collect()),
            Node::Map(entries) => {
                Value::Object(entries.iter().map(|(k, v)| (k.clone(), v.to_json())).collect())
            }
        }
    }

    /// From a JSON value.
    pub fn from_json(value: &Value) -> Node {
        match value {
            Value::Null => Node::Null,
            Value::Bool(b) => Node::Bool(*b),
            Value::Number(n) => match n.as_i64() {
                Some(i) => Node::Int(i),
                None => Node::Real(n.to_string()),
            },
            Value::String(s) => Node::Str(s.clone()),
            Value::Array(items) => Node::Seq(items.iter().map(Node::from_json).collect()),
            Value::Object(map) => {
                Node::Map(map.iter().map(|(k, v)| (k.clone(), Node::from_json(v))).collect())
            }
        }
    }

    /// The JSON text, keys in order.
    pub fn to_json_text(&self) -> String {
        let mut out = String::new();
        self.write_json(&mut out);
        out
    }

    fn write_json(&self, out: &mut String) {
        match self {
            Node::Null => out.push_str("null"),
            Node::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Node::Int(i) => out.push_str(&i.to_string()),
            Node::Real(r) => {
                // A number JSON cannot write (`.5`, `.inf`) goes as a string.
                if serde_json::from_str::<Number>(r).is_ok() {
                    out.push_str(r);
                } else {
                    out.push_str(&Value::String(r.clone()).to_string());
                }
            }
            Node::Str(s) => out.push_str(&Value::String(s.clone()).to_string()),
            Node::Seq(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_json(out);
                }
                out.push(']');
            }
            Node::Map(entries) => {
                out.push('{');
                for (i, (key, value)) in entries.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&Value::String(key.clone()).to_string());
                    out.push(':');
                    value.write_json(out);
                }
                out.push('}');
            }
        }
    }
}

fn convert(yaml: &Yaml, depth: usize) -> Result<Node, WorkflowError> {
    if depth > DEPTH_MAX {
        return Err(WorkflowError::new("the workflow file nests too deeply"));
    }
    Ok(match yaml {
        Yaml::Null | Yaml::BadValue => Node::Null,
        Yaml::Boolean(b) => Node::Bool(*b),
        Yaml::Integer(i) => Node::Int(*i),
        Yaml::Real(r) => Node::Real(r.clone()),
        Yaml::String(s) => Node::Str(s.clone()),
        Yaml::Array(items) => Node::Seq(
            items
                .iter()
                .map(|i| convert(i, depth + 1))
                .collect::<Result<_, _>>()?,
        ),
        Yaml::Hash(map) => {
            let mut entries = Vec::with_capacity(map.len());
            for (key, value) in map {
                let key = match key {
                    Yaml::String(s) => s.clone(),
                    Yaml::Integer(i) => i.to_string(),
                    Yaml::Real(r) => r.clone(),
                    Yaml::Boolean(b) => b.to_string(),
                    Yaml::Null => "null".to_owned(),
                    _ => return Err(WorkflowError::new("a mapping key is not a scalar")),
                };
                entries.push((key, convert(value, depth + 1)?));
            }
            Node::Map(entries)
        }
        Yaml::Alias(_) => return Err(WorkflowError::new("YAML aliases are not supported in workflows")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_scalars_and_json_text_are_kept() {
        let node = Node::parse("name: ci\non: push\nenv:\n  B: 1\n  A: 3.10\njobs:\n  z:\n    steps:\n      - run: |\n          echo \"a\"\n          echo b\n").unwrap();
        assert_eq!(node.get("name").unwrap().as_str(), Some("ci"));
        let keys: Vec<_> = node.as_map().unwrap().iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["name", "on", "env", "jobs"]);
        assert_eq!(node.get("env").unwrap().to_json_text(), r#"{"B":1,"A":3.10}"#);
        let text = node.to_json_text();
        assert_eq!(Node::parse(&text).unwrap(), node, "JSON is YAML");
        assert!(text.contains(r#"echo \"a\"\necho b\n"#));
    }

    #[test]
    fn what_is_refused() {
        assert!(Node::parse("a: [1").is_err());
        assert!(Node::parse("a: 1\n---\nb: 2\n").is_err());
        assert!(Node::parse(&"x".repeat(FILE_MAX_BYTES + 1)).is_err());
        assert_eq!(Node::parse("").unwrap(), Node::Null);
        let deep = format!("{}1{}", "[".repeat(100), "]".repeat(100));
        assert!(Node::parse(&deep).is_err());
    }

    #[test]
    fn lists_come_from_strings_and_sequences() {
        let node = Node::parse("a: x\nb: [x, 2, true]\nc:\n").unwrap();
        assert_eq!(node.get("a").unwrap().string_list(), ["x"]);
        assert_eq!(node.get("b").unwrap().string_list(), ["x", "2", "true"]);
        assert!(node.get("c").unwrap().string_list().is_empty());
    }
}
