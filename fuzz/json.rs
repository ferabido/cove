//! Random JSON for the fuzz targets that feed tool arguments and API bodies (included next to `kit.rs`
//! with `#[path = "../../../fuzz/json.rs"] mod json;`; needs `serde_json` in the including crate).

#![allow(dead_code)]

use serde_json::{Map, Value, json};

use super::kit::Rng;

/// Strings that break assumptions: traversal, control characters, huge numbers as text, markup, URLs of
/// the kinds a server must not fetch.
pub const NASTY_STRINGS: &[&str] = &[
    "",
    " ",
    "x",
    "..",
    "../../etc/passwd",
    "/",
    "//",
    "a/b/c",
    "\\",
    "\0",
    "\n",
    "%00",
    "%2e%2e%2f",
    "-",
    "--help",
    "-rf",
    "@",
    "#1",
    "alice",
    "root",
    "main",
    "refs/heads/main",
    "HEAD",
    "<script>alert(1)</script>",
    "javascript:alert(1)",
    "' OR 1=1 --",
    "${jndi:ldap://x}",
    "{{7*7}}",
    "9999999999999999999999",
    "-1",
    "1e999",
    "NaN",
    "\u{202e}",
    "\u{1f600}",
    "http://127.0.0.1:1/",
    "http://169.254.169.254/latest/meta-data/",
    "file:///etc/passwd",
    "https://example.invalid/x.git",
    "ssh://git@example.invalid/x.git",
    "2000-01-01T00:00:00Z",
    "read:repository",
    "all",
];

/// One random scalar or container of at most `depth` levels.
pub fn value(rng: &mut Rng, depth: usize) -> Value {
    match rng.below(if depth == 0 { 7 } else { 10 }) {
        0 => Value::Null,
        1 => json!(rng.chance(2)),
        2 => json!(rng.below(10) as i64 - 3),
        3 => json!(*rng.pick(&[
            0i64,
            1,
            -1,
            i64::MAX,
            i64::MIN,
            i32::MAX as i64,
            u32::MAX as i64,
            1 << 53
        ])),
        4 => json!(*rng.pick(&[0.0f64, 0.5, -1.5, 1e300, f64::MIN_POSITIVE])),
        5 | 6 => Value::String((*rng.pick(NASTY_STRINGS)).to_owned()),
        7 => {
            let len = rng.below(4);
            Value::Array((0..len).map(|_| value(rng, depth - 1)).collect())
        }
        8 => {
            let mut map = Map::new();
            for _ in 0..rng.below(4) {
                map.insert((*rng.pick(NASTY_STRINGS)).to_owned(), value(rng, depth - 1));
            }
            Value::Object(map)
        }
        _ => Value::String("a".repeat(1 + rng.below(70_000))),
    }
}

/// `base` with a few of its values replaced by random ones (the schema-shaped input gets type
/// confusion, bounds and nasty strings in place).
pub fn mutate(rng: &mut Rng, base: &Value) -> Value {
    let mut out = base.clone();
    for _ in 0..=rng.below(3) {
        replace_one(rng, &mut out);
    }
    out
}

fn replace_one(rng: &mut Rng, node: &mut Value) {
    match node {
        Value::Object(map) if !map.is_empty() => {
            let keys: Vec<String> = map.keys().cloned().collect();
            let key = rng.pick(&keys).clone();
            match rng.below(4) {
                0 => {
                    map.remove(&key);
                }
                1 => {
                    map.insert(key, value(rng, 2));
                }
                2 => {
                    map.insert((*rng.pick(NASTY_STRINGS)).to_owned(), value(rng, 2));
                }
                _ => {
                    if let Some(child) = map.get_mut(&key) {
                        replace_one(rng, child);
                    }
                }
            }
        }
        Value::Array(items) if !items.is_empty() => {
            let at = rng.below(items.len());
            replace_one(rng, &mut items[at]);
        }
        other => *other = value(rng, 2),
    }
}
