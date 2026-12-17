//! Pointer files: the small text git stores in place of a large file.

/// A parsed pointer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pointer {
    /// The SHA-256 of the real content, lowercase hexadecimal.
    pub oid: String,
    /// The size of the real content in bytes.
    pub size: u64,
}

/// Reads a pointer file (`version`, `oid sha256:`, `size`; under 1024 bytes); `None` for anything else.
pub fn parse_pointer(data: &[u8]) -> Option<Pointer> {
    cove_git::code::parse_lfs_pointer(data).map(|p| Pointer {
        oid: p.oid,
        size: p.size,
    })
}

/// The text of the pointer file of an object.
pub fn pointer_text(oid: &str, size: u64) -> String {
    format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize {size}\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pointer_round_trips() {
        let oid = "4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393";
        let text = pointer_text(oid, 12345);
        let parsed = parse_pointer(text.as_bytes()).expect("a pointer");
        assert_eq!(parsed.oid, oid);
        assert_eq!(parsed.size, 12345);
        assert!(parse_pointer(b"hello\n").is_none());
    }
}
