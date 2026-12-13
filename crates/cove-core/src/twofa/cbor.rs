//! A small CBOR decoder (RFC 8949) for what WebAuthn sends: the attestation object and the COSE key.
//! Definite lengths only, no floats, no tags that matter; nesting and sizes are bounded, so hostile input
//! costs little. Anything else decodes to `None`.

/// A decoded value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Cbor {
    Int(i64),
    Bytes(Vec<u8>),
    Text(String),
    Array(Vec<Cbor>),
    Map(Vec<(Cbor, Cbor)>),
    Bool(bool),
    Null,
}

const MAX_DEPTH: usize = 8;
const MAX_ITEMS: usize = 256;

impl Cbor {
    /// The value of the map entry with this text key.
    pub(crate) fn get_text(&self, key: &str) -> Option<&Cbor> {
        match self {
            Cbor::Map(entries) => entries
                .iter()
                .find(|(k, _)| matches!(k, Cbor::Text(t) if t == key))
                .map(|(_, v)| v),
            _ => None,
        }
    }

    /// The value of the map entry with this integer key.
    pub(crate) fn get_int(&self, key: i64) -> Option<&Cbor> {
        match self {
            Cbor::Map(entries) => entries
                .iter()
                .find(|(k, _)| matches!(k, Cbor::Int(i) if *i == key))
                .map(|(_, v)| v),
            _ => None,
        }
    }

    pub(crate) fn as_int(&self) -> Option<i64> {
        match self {
            Cbor::Int(i) => Some(*i),
            _ => None,
        }
    }

    pub(crate) fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Cbor::Bytes(b) => Some(b),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn as_text(&self) -> Option<&str> {
        match self {
            Cbor::Text(t) => Some(t),
            _ => None,
        }
    }
}

/// Decodes the first item of `input`: the value and the number of bytes it took.
pub(crate) fn decode(input: &[u8]) -> Option<(Cbor, usize)> {
    let mut reader = Reader { input, position: 0 };
    let value = reader.item(0)?;
    Some((value, reader.position))
}

struct Reader<'a> {
    input: &'a [u8],
    position: usize,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let end = self.position.checked_add(n)?;
        let bytes = self.input.get(self.position..end)?;
        self.position = end;
        Some(bytes)
    }

    fn byte(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    /// The argument of an item with initial byte `info` (the low five bits).
    fn argument(&mut self, info: u8) -> Option<u64> {
        match info {
            0..=23 => Some(u64::from(info)),
            24 => Some(u64::from(self.byte()?)),
            25 => Some(u64::from(u16::from_be_bytes(self.take(2)?.try_into().ok()?))),
            26 => Some(u64::from(u32::from_be_bytes(self.take(4)?.try_into().ok()?))),
            27 => Some(u64::from_be_bytes(self.take(8)?.try_into().ok()?)),
            _ => None,
        }
    }

    fn item(&mut self, depth: usize) -> Option<Cbor> {
        if depth > MAX_DEPTH {
            return None;
        }
        let initial = self.byte()?;
        let (major, info) = (initial >> 5, initial & 0x1f);
        match major {
            0 => Some(Cbor::Int(i64::try_from(self.argument(info)?).ok()?)),
            1 => {
                let n = i64::try_from(self.argument(info)?).ok()?;
                Some(Cbor::Int(-1 - n))
            }
            2 => {
                let len = usize::try_from(self.argument(info)?).ok()?;
                Some(Cbor::Bytes(self.take(len)?.to_vec()))
            }
            3 => {
                let len = usize::try_from(self.argument(info)?).ok()?;
                let text = std::str::from_utf8(self.take(len)?).ok()?;
                Some(Cbor::Text(text.to_owned()))
            }
            4 => {
                let len = usize::try_from(self.argument(info)?).ok()?;
                if len > MAX_ITEMS {
                    return None;
                }
                let mut items = Vec::with_capacity(len);
                for _ in 0..len {
                    items.push(self.item(depth + 1)?);
                }
                Some(Cbor::Array(items))
            }
            5 => {
                let len = usize::try_from(self.argument(info)?).ok()?;
                if len > MAX_ITEMS {
                    return None;
                }
                let mut entries = Vec::with_capacity(len);
                for _ in 0..len {
                    let key = self.item(depth + 1)?;
                    let value = self.item(depth + 1)?;
                    entries.push((key, value));
                }
                Some(Cbor::Map(entries))
            }
            6 => {
                // A tag: the value it tags.
                self.argument(info)?;
                self.item(depth + 1)
            }
            7 => match info {
                20 => Some(Cbor::Bool(false)),
                21 => Some(Cbor::Bool(true)),
                22 | 23 => Some(Cbor::Null),
                _ => None,
            },
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_maps_ints_and_bytes() {
        // {1: 2, 3: -7, -1: 1, -2: h'0102', "fmt": "none"}
        let bytes = [
            0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x42, 0x01, 0x02, 0x63, b'f', b'm', b't', 0x64,
            b'n', b'o', b'n', b'e',
        ];
        let (value, used) = decode(&bytes).unwrap();
        assert_eq!(used, bytes.len());
        assert_eq!(value.get_int(3).and_then(Cbor::as_int), Some(-7));
        assert_eq!(value.get_int(-2).and_then(Cbor::as_bytes), Some(&[1u8, 2][..]));
        assert_eq!(value.get_text("fmt").and_then(Cbor::as_text), Some("none"));
    }

    #[test]
    fn refuses_truncated_deep_and_indefinite_input() {
        assert!(decode(&[0x42, 0x01]).is_none());
        assert!(decode(&[0x9f, 0x01, 0xff]).is_none(), "indefinite length");
        assert!(decode(&[0x81; 20]).is_none(), "too deep");
        assert!(decode(&[0xf9, 0x3c, 0x00]).is_none(), "float");
        assert!(decode(&[]).is_none());
    }
}
