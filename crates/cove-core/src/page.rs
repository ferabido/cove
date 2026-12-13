//! Cursor pagination: every list query takes a [`PageRequest`] and returns a [`Page`].
//!
//! Lists are keyset-paginated: the cursor holds the sort key of the last item, the next page starts after
//! it. There is no offset and no count of an unbounded set. A cursor is opaque to clients: they pass back
//! what they were given.

use std::fmt;
use std::str::FromStr;

use base64ct::{Base64UrlUnpadded, Encoding};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::error::{Error, codes};

/// Which page of a list to return.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageRequest {
    /// Where to continue: the `next_cursor` of the previous page; `None` for the first page.
    #[serde(default)]
    pub cursor: Option<Cursor>,
    /// The number of items wanted: [`PageRequest::DEFAULT_LIMIT`] when `None`, at most
    /// [`PageRequest::MAX_LIMIT`]. Larger values are lowered to the maximum, 0 is raised to 1.
    #[serde(default)]
    pub limit: Option<u32>,
}

impl PageRequest {
    /// The page size when none is asked for.
    pub const DEFAULT_LIMIT: u32 = 50;
    /// The largest page size.
    pub const MAX_LIMIT: u32 = 100;

    /// The first page with the default size.
    pub fn first() -> Self {
        Self::default()
    }

    /// This request with another page size.
    pub fn with_limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    /// The page after `cursor` (from a previous page's `next_cursor`).
    pub fn after(cursor: Cursor) -> Self {
        Self {
            cursor: Some(cursor),
            limit: None,
        }
    }

    /// The page size that applies: the default, or the asked size within `1..=MAX_LIMIT`.
    pub fn limit(&self) -> u32 {
        self.limit
            .unwrap_or(Self::DEFAULT_LIMIT)
            .clamp(1, Self::MAX_LIMIT)
    }
}

/// One page of a list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Page<T> {
    /// The items, in the list's order.
    pub items: Vec<T>,
    /// The cursor of the next page; `None` on the last page.
    pub next_cursor: Option<Cursor>,
}

impl<T> Page<T> {
    /// Builds a page from rows fetched with `LIMIT limit + 1`: the extra row only says that there is a
    /// next page; its cursor is the key of the last row kept.
    pub(crate) fn from_probe<R>(
        mut rows: Vec<R>,
        limit: u32,
        cursor: impl FnOnce(&R) -> Cursor,
        item: impl FnMut(R) -> T,
    ) -> Self {
        let limit = limit as usize;
        let next_cursor = if rows.len() > limit {
            rows.truncate(limit);
            rows.last().map(cursor)
        } else {
            None
        };
        Page {
            items: rows.into_iter().map(item).collect(),
            next_cursor,
        }
    }
}

/// An opaque position in a list. Its text is URL-safe; clients pass it back unchanged.
///
/// Inside it is the list's name and the sort key of the last item, so a cursor of one list is refused by
/// another. It is not secret and not signed: a changed cursor only moves the start of a page, and every
/// query applies the actor's permissions to whatever it returns.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Cursor(String);

impl Cursor {
    /// The text form, for the wire.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The cursor of `list` positioned after the item with sort key `key`.
    pub(crate) fn encode<K: Serialize>(list: &'static str, key: &K) -> Cursor {
        let json = serde_json::to_vec(&(list, key)).expect("cursor keys serialize");
        Cursor(Base64UrlUnpadded::encode_string(&json))
    }

    /// The sort key of a cursor of `list`. A cursor that is malformed or belongs to another list is
    /// [`Error::Invalid`] on the field `cursor`.
    pub(crate) fn decode<K: DeserializeOwned>(&self, list: &'static str) -> Result<K, Error> {
        let invalid = || Error::invalid("cursor", codes::INVALID);
        let json = Base64UrlUnpadded::decode_vec(&self.0).map_err(|_| invalid())?;
        let (name, key): (String, K) = serde_json::from_slice(&json).map_err(|_| invalid())?;
        if name == list { Ok(key) } else { Err(invalid()) }
    }
}

impl fmt::Display for Cursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for Cursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Cursor({})", self.0)
    }
}

impl From<String> for Cursor {
    fn from(text: String) -> Self {
        Cursor(text)
    }
}

impl FromStr for Cursor {
    type Err = std::convert::Infallible;

    /// Any text is accepted here; a malformed cursor is refused by the list query.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Ok(Cursor(text.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_have_a_default_and_a_maximum() {
        assert_eq!(PageRequest::first().limit(), 50);
        assert_eq!(PageRequest::first().with_limit(10).limit(), 10);
        assert_eq!(PageRequest::first().with_limit(1000).limit(), 100);
        assert_eq!(PageRequest::first().with_limit(0).limit(), 1);
    }

    #[test]
    fn cursors_round_trip_and_belong_to_one_list() {
        let cursor = Cursor::encode("users", &("alice", 7));
        assert!(
            cursor
                .as_str()
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "{cursor}"
        );
        assert_eq!(
            cursor.decode::<(String, i64)>("users").unwrap(),
            ("alice".to_owned(), 7)
        );
        let wire: Cursor = cursor.to_string().parse().unwrap();
        assert_eq!(wire, cursor);

        let invalid = Error::invalid("cursor", codes::INVALID);
        assert_eq!(
            cursor.decode::<(String, i64)>("repositories"),
            Err(invalid.clone())
        );
        assert_eq!(cursor.decode::<i64>("users"), Err(invalid.clone()));
        assert_eq!(
            Cursor::from("not a cursor!".to_owned()).decode::<i64>("users"),
            Err(invalid)
        );
    }

    #[test]
    fn pages_are_cut_from_a_probe() {
        let cursor = |n: &u32| Cursor::encode("n", n);
        let page = Page::from_probe(vec![1u32, 2, 3], 2, cursor, |n| n * 10);
        assert_eq!(page.items, [10, 20]);
        assert_eq!(page.next_cursor.unwrap().decode::<u32>("n").unwrap(), 2);

        let last = Page::from_probe(vec![1u32, 2], 2, cursor, |n| n);
        assert_eq!(last.items, [1, 2]);
        assert_eq!(last.next_cursor, None);

        let empty = Page::from_probe(Vec::<u32>::new(), 2, cursor, |n| n);
        assert!(empty.items.is_empty());
        assert_eq!(empty.next_cursor, None);
    }
}
