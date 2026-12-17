//! Small readers and writers the formats share: a ZIP reader, a tar.gz reader, a multipart parser, a tiny
//! XML tree, dates and version ordering. Everything works on bytes in memory and is bounded.

use std::cmp::Ordering;
use std::io::Read;

use cove_store::Timestamp;
use flate2::read::{DeflateDecoder, GzDecoder};

/// The most bytes one unpacked member may have.
pub(crate) const MAX_MEMBER: u64 = 8 * 1024 * 1024;

// ---------------------------------------------------------------------------------------------------
// ZIP

/// One member of a ZIP archive.
#[derive(Clone, Debug)]
pub(crate) struct ZipEntry {
    pub(crate) name: String,
    method: u16,
    csize: u64,
    usize: u64,
    offset: u64,
}

/// A ZIP archive in memory (stored and deflated members; no ZIP64).
pub(crate) struct Zip<'a> {
    data: &'a [u8],
    pub(crate) entries: Vec<ZipEntry>,
}

fn le16(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

fn le32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

impl<'a> Zip<'a> {
    /// Reads the central directory.
    pub(crate) fn open(data: &'a [u8]) -> Option<Self> {
        if data.len() < 22 {
            return None;
        }
        let from = data.len().saturating_sub(22 + 65_535);
        let mut at = data.len() - 22;
        loop {
            if le32(data, at)? == 0x0605_4b50 {
                break;
            }
            if at == from {
                return None;
            }
            at -= 1;
        }
        let count = usize::from(le16(data, at + 10)?);
        let cd = usize::try_from(le32(data, at + 16)?).ok()?;
        let mut entries = Vec::new();
        let mut pos = cd;
        for _ in 0..count.min(100_000) {
            if le32(data, pos)? != 0x0201_4b50 {
                return None;
            }
            let method = le16(data, pos + 10)?;
            let csize = u64::from(le32(data, pos + 20)?);
            let usize = u64::from(le32(data, pos + 24)?);
            let nlen = usize::from(le16(data, pos + 28)?);
            let elen = usize::from(le16(data, pos + 30)?);
            let clen = usize::from(le16(data, pos + 32)?);
            let offset = u64::from(le32(data, pos + 42)?);
            if csize == 0xFFFF_FFFF || usize == 0xFFFF_FFFF || offset == 0xFFFF_FFFF {
                return None;
            }
            let name = String::from_utf8_lossy(data.get(pos + 46..pos + 46 + nlen)?).into_owned();
            entries.push(ZipEntry {
                name,
                method,
                csize,
                usize,
                offset,
            });
            pos += 46 + nlen + elen + clen;
        }
        Some(Self { data, entries })
    }

    /// The content of a member, at most `max` bytes.
    pub(crate) fn read(&self, entry: &ZipEntry, max: u64) -> Option<Vec<u8>> {
        if entry.usize > max {
            return None;
        }
        let at = usize::try_from(entry.offset).ok()?;
        if le32(self.data, at)? != 0x0403_4b50 {
            return None;
        }
        let nlen = usize::from(le16(self.data, at + 26)?);
        let elen = usize::from(le16(self.data, at + 28)?);
        let start = at + 30 + nlen + elen;
        let raw = self.data.get(start..start + usize::try_from(entry.csize).ok()?)?;
        match entry.method {
            0 => Some(raw.to_vec()),
            8 => {
                let mut out = Vec::new();
                DeflateDecoder::new(raw)
                    .take(max + 1)
                    .read_to_end(&mut out)
                    .ok()?;
                (out.len() as u64 <= max).then_some(out)
            }
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// tar.gz and tar

/// The members of a tar archive (plain) whose path satisfies `wanted`, with at most `max` bytes each. At
/// most 100 000 members are walked.
pub(crate) fn tar_members(
    data: impl Read,
    wanted: impl Fn(&str) -> bool,
    max: u64,
) -> Option<Vec<(String, Vec<u8>)>> {
    let mut archive = tar::Archive::new(data);
    let mut out = Vec::new();
    for (index, entry) in archive.entries().ok()?.enumerate() {
        if index > 100_000 {
            return None;
        }
        let mut entry = entry.ok()?;
        let path = entry.path().ok()?.to_string_lossy().into_owned();
        if !entry.header().entry_type().is_file() || !wanted(&path) {
            continue;
        }
        let mut content = Vec::new();
        entry.by_ref().take(max + 1).read_to_end(&mut content).ok()?;
        if content.len() as u64 > max {
            return None;
        }
        out.push((path, content));
    }
    Some(out)
}

/// As [`tar_members`] for a gzip-compressed archive.
pub(crate) fn tar_gz_members(
    data: &[u8],
    wanted: impl Fn(&str) -> bool,
    max: u64,
) -> Option<Vec<(String, Vec<u8>)>> {
    tar_members(GzDecoder::new(data), wanted, max)
}

// ---------------------------------------------------------------------------------------------------
// Multipart

/// A part of a `multipart/form-data` body.
#[derive(Debug)]
pub(crate) struct Part {
    pub(crate) name: String,
    pub(crate) filename: Option<String>,
    pub(crate) content_type: Option<String>,
    pub(crate) data: Vec<u8>,
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() || from > haystack.len() - needle.len() {
        return None;
    }
    let first = needle[0];
    let mut i = from;
    let last = haystack.len() - needle.len();
    while i <= last {
        i += haystack[i..=last].iter().position(|b| *b == first)?;
        if &haystack[i..i + needle.len()] == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn header_param(value: &str, key: &str) -> Option<String> {
    let lower = value.to_ascii_lowercase();
    let pattern = format!("{key}=");
    let mut from = 0;
    while let Some(found) = lower[from..].find(&pattern) {
        let at = from + found;
        let boundary = at == 0 || matches!(lower.as_bytes()[at - 1], b' ' | b';');
        if boundary {
            let rest = &value[at + pattern.len()..];
            return Some(if let Some(quoted) = rest.strip_prefix('"') {
                quoted.split('"').next().unwrap_or("").to_owned()
            } else {
                rest.split(';').next().unwrap_or("").trim().to_owned()
            });
        }
        from = at + pattern.len();
    }
    None
}

/// Splits a `multipart/form-data` body. `content_type` is the request header with the boundary.
pub(crate) fn multipart(content_type: &str, body: &[u8]) -> Option<Vec<Part>> {
    if !content_type.to_ascii_lowercase().starts_with("multipart/") {
        return None;
    }
    let boundary = header_param(content_type, "boundary")?;
    let delimiter = format!("--{boundary}").into_bytes();
    let mut parts = Vec::new();
    let mut at = find(body, &delimiter, 0)?;
    loop {
        at += delimiter.len();
        if body.get(at..at + 2)? == b"--" {
            break;
        }
        // The line break after the delimiter.
        if body.get(at..at + 2)? != b"\r\n" {
            return None;
        }
        at += 2;
        let head_end = find(body, b"\r\n\r\n", at)?;
        let head = String::from_utf8_lossy(&body[at..head_end]).into_owned();
        let start = head_end + 4;
        let next = find(body, &[b"\r\n".as_slice(), &delimiter].concat(), start)?;
        let mut part = Part {
            name: String::new(),
            filename: None,
            content_type: None,
            data: body[start..next].to_vec(),
        };
        for line in head.split("\r\n") {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            match key.trim().to_ascii_lowercase().as_str() {
                "content-disposition" => {
                    part.name = header_param(value, "name").unwrap_or_default();
                    part.filename = header_param(value, "filename");
                }
                "content-type" => part.content_type = Some(value.trim().to_owned()),
                _ => {}
            }
        }
        parts.push(part);
        at = next + 2;
        if parts.len() > 1000 {
            return None;
        }
    }
    Some(parts)
}

// ---------------------------------------------------------------------------------------------------
// XML

/// An element of a parsed XML document. Names have their namespace prefix removed.
#[derive(Clone, Debug, Default)]
pub(crate) struct Node {
    pub(crate) name: String,
    pub(crate) attrs: Vec<(String, String)>,
    pub(crate) children: Vec<Node>,
    pub(crate) text: String,
}

impl Node {
    /// The first child of that name.
    pub(crate) fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name.eq_ignore_ascii_case(name))
    }

    /// The text of the first child of that name, trimmed and not empty.
    pub(crate) fn child_text(&self, name: &str) -> Option<String> {
        self.child(name)
            .map(|c| c.text.trim().to_owned())
            .filter(|t| !t.is_empty())
    }

    /// The children of that name.
    pub(crate) fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> {
        self.children
            .iter()
            .filter(move |c| c.name.eq_ignore_ascii_case(name))
    }

    /// An attribute.
    pub(crate) fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let Some(end) = rest.find(';').filter(|e| *e <= 10) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..end];
        let replaced = match entity {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => entity
                .strip_prefix('#')
                .and_then(|n| {
                    n.strip_prefix(['x', 'X'])
                        .map_or_else(|| n.parse::<u32>().ok(), |h| u32::from_str_radix(h, 16).ok())
                })
                .and_then(char::from_u32),
        };
        match replaced {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Escapes text for XML content and attribute values.
pub(crate) fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() && !matches!(c, '\n' | '\t' | '\r') => {}
            c => out.push(c),
        }
    }
    out
}

fn local(name: &str) -> String {
    name.rsplit(':').next().unwrap_or(name).to_owned()
}

/// Parses an XML document into a tree (no DTD, no external entities; depth and size are bounded).
pub(crate) fn parse_xml(text: &str) -> Option<Node> {
    if text.len() > 4 * 1024 * 1024 {
        return None;
    }
    let bytes = text.as_bytes();
    let mut stack: Vec<Node> = vec![Node::default()];
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            let end = text[i..].find('<').map_or(bytes.len(), |p| i + p);
            let chunk = unescape(&text[i..end]);
            stack.last_mut()?.text.push_str(&chunk);
            i = end;
            continue;
        }
        let rest = &text[i..];
        if rest.starts_with("<!--") {
            i += rest.find("-->")? + 3;
        } else if rest.starts_with("<![CDATA[") {
            let end = rest.find("]]>")?;
            stack.last_mut()?.text.push_str(&rest[9..end]);
            i += end + 3;
        } else if rest.starts_with("<?") {
            i += rest.find("?>")? + 2;
        } else if rest.starts_with("<!") {
            if rest.contains("<!ENTITY") {
                return None;
            }
            i += rest.find('>')? + 1;
        } else if let Some(closing) = rest.strip_prefix("</") {
            let end = closing.find('>')?;
            let node = stack.pop()?;
            if stack.is_empty() {
                return None;
            }
            stack.last_mut()?.children.push(node);
            i += 2 + end + 1;
        } else {
            let end = tag_end(rest)?;
            let inner = &rest[1..end];
            let self_closing = inner.ends_with('/');
            let inner = inner.trim_end_matches('/');
            let (name, attrs) = parse_tag(inner)?;
            let node = Node {
                name: local(&name),
                attrs,
                ..Node::default()
            };
            i += end + 1;
            if self_closing {
                stack.last_mut()?.children.push(node);
            } else {
                if stack.len() > 64 {
                    return None;
                }
                stack.push(node);
            }
        }
    }
    if stack.len() != 1 {
        return None;
    }
    stack.pop()?.children.into_iter().next()
}

fn tag_end(rest: &str) -> Option<usize> {
    let mut quote = None;
    for (at, c) in rest.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => quote = Some(c),
            (None, '>') => return Some(at),
            _ => {}
        }
    }
    None
}

fn parse_tag(inner: &str) -> Option<(String, Vec<(String, String)>)> {
    let inner = inner.trim();
    let name_end = inner.find(char::is_whitespace).unwrap_or(inner.len());
    let name = inner[..name_end].to_owned();
    if name.is_empty() {
        return None;
    }
    let mut attrs = Vec::new();
    let mut rest = inner[name_end..].trim_start();
    while !rest.is_empty() {
        let eq = rest.find('=')?;
        let key = local(rest[..eq].trim());
        let after = rest[eq + 1..].trim_start();
        let quote = after.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let close = after[1..].find(quote)?;
        attrs.push((key, unescape(&after[1..1 + close])));
        rest = after[close + 2..].trim_start();
    }
    Some((name, attrs))
}

// ---------------------------------------------------------------------------------------------------
// Dates

/// `(year, month, day, hour, minute, second)` of a time in UTC.
pub(crate) fn civil(time: Timestamp) -> (i64, u32, u32, u32, u32, u32) {
    let secs = time.as_unix_millis().div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Howard Hinnant's days-to-civil algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(1);
    let m = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(1);
    let y = if m <= 2 { y + 1 } else { y };
    (
        y,
        m,
        d,
        u32::try_from(rem / 3600).unwrap_or(0),
        u32::try_from(rem % 3600 / 60).unwrap_or(0),
        u32::try_from(rem % 60).unwrap_or(0),
    )
}

/// `2026-12-17T10:20:30Z`.
pub(crate) fn rfc3339(time: Timestamp) -> String {
    let (y, m, d, h, mi, s) = civil(time);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

/// `2026-12-17T10:20:30.123Z`.
pub(crate) fn rfc3339_millis(time: Timestamp) -> String {
    let (y, m, d, h, mi, s) = civil(time);
    let ms = time.as_unix_millis().rem_euclid(1000);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{ms:03}Z")
}

/// `20261217102030`.
pub(crate) fn compact(time: Timestamp) -> String {
    let (y, m, d, h, mi, s) = civil(time);
    format!("{y:04}{m:02}{d:02}{h:02}{mi:02}{s:02}")
}

/// `Thu, 17 Dec 2026 10:20:30 +0000`.
pub(crate) fn rfc2822(time: Timestamp) -> String {
    let (y, m, d, h, mi, s) = civil(time);
    let days = time.as_unix_millis().div_euclid(1000).div_euclid(86_400);
    let weekday =
        ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"][usize::try_from(days.rem_euclid(7)).unwrap_or(0)];
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ][usize::try_from(m - 1).unwrap_or(0)];
    format!("{weekday}, {d:02} {month} {y:04} {h:02}:{mi:02}:{s:02} +0000")
}

// ---------------------------------------------------------------------------------------------------
// Versions

fn split_version(version: &str) -> (Vec<&str>, Option<&str>) {
    let main = version.split('+').next().unwrap_or(version);
    match main.split_once('-') {
        Some((core, pre)) => (core.split('.').collect(), Some(pre)),
        None => (main.split('.').collect(), None),
    }
}

fn compare_part(a: &str, b: &str) -> Ordering {
    match (a.parse::<u64>(), b.parse::<u64>()) {
        (Ok(x), Ok(y)) => x.cmp(&y),
        (Ok(_), Err(_)) => Ordering::Less,
        (Err(_), Ok(_)) => Ordering::Greater,
        _ => a.cmp(b),
    }
}

/// Orders versions the way semantic versioning does (a leading `v` is ignored; a pre-release is older than
/// its release; build metadata is ignored). Versions that are no semantic versions order by their text
/// parts, numbers first.
pub(crate) fn compare_versions(a: &str, b: &str) -> Ordering {
    let a = a.strip_prefix('v').unwrap_or(a);
    let b = b.strip_prefix('v').unwrap_or(b);
    let ((ac, ap), (bc, bp)) = (split_version(a), split_version(b));
    for i in 0..ac.len().max(bc.len()) {
        let x = ac.get(i).copied().unwrap_or("0");
        let y = bc.get(i).copied().unwrap_or("0");
        match compare_part(x, y) {
            Ordering::Equal => {}
            other => return other,
        }
    }
    match (ap, bp) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => {
            let (xs, ys): (Vec<_>, Vec<_>) = (x.split('.').collect(), y.split('.').collect());
            for i in 0..xs.len().max(ys.len()) {
                match (xs.get(i), ys.get(i)) {
                    (Some(p), Some(q)) => match compare_part(p, q) {
                        Ordering::Equal => {}
                        other => return other,
                    },
                    (None, Some(_)) => return Ordering::Less,
                    (Some(_), None) => return Ordering::Greater,
                    (None, None) => {}
                }
            }
            Ordering::Equal
        }
    }
}

/// Whether the version is a pre-release (has a `-` suffix).
pub(crate) fn is_prerelease(version: &str) -> bool {
    split_version(version.strip_prefix('v').unwrap_or(version))
        .1
        .is_some()
}

// ---------------------------------------------------------------------------------------------------
// YAML

/// A YAML value as JSON (scalars other than booleans become strings; at most 32 levels deep).
pub(crate) fn yaml_to_json(yaml: &yaml_rust2::Yaml, depth: u32) -> serde_json::Value {
    if depth > 32 {
        return serde_json::Value::Null;
    }
    match yaml {
        yaml_rust2::Yaml::String(s) | yaml_rust2::Yaml::Real(s) => serde_json::json!(s),
        yaml_rust2::Yaml::Integer(i) => serde_json::json!(i.to_string()),
        yaml_rust2::Yaml::Boolean(b) => serde_json::json!(b),
        yaml_rust2::Yaml::Array(items) => {
            serde_json::Value::Array(items.iter().map(|i| yaml_to_json(i, depth + 1)).collect())
        }
        yaml_rust2::Yaml::Hash(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                let key = match k {
                    yaml_rust2::Yaml::String(s) | yaml_rust2::Yaml::Real(s) => s.clone(),
                    yaml_rust2::Yaml::Integer(i) => i.to_string(),
                    yaml_rust2::Yaml::Boolean(b) => b.to_string(),
                    _ => continue,
                };
                out.insert(key, yaml_to_json(v, depth + 1));
            }
            serde_json::Value::Object(out)
        }
        _ => serde_json::Value::Null,
    }
}

// ---------------------------------------------------------------------------------------------------
// Encodings

/// Lowercase hexadecimal.
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Standard Base64 with padding.
pub(crate) fn base64(bytes: &[u8]) -> String {
    use base64ct::{Base64, Encoding};
    Base64::encode_string(bytes)
}

/// Decodes standard Base64 (padding required).
pub(crate) fn unbase64(text: &str) -> Option<Vec<u8>> {
    use base64ct::{Base64, Encoding};
    Base64::decode_vec(text.trim()).ok()
}

/// Percent-encodes a path segment.
pub(crate) fn encode_path(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'+') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Bytes of a hexadecimal text.
pub(crate) fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

/// A writer that refuses to take more than `limit` bytes (decompression bombs).
pub(crate) struct Limited {
    pub(crate) out: Vec<u8>,
    pub(crate) limit: usize,
}

impl std::io::Write for Limited {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.out.len() + buf.len() > self.limit {
            return Err(std::io::Error::other("too large"));
        }
        self.out.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Decompresses `data` by the suffix of `name` (`.gz`, `.xz`, `.zst`, or none), at most `limit` bytes.
pub(crate) fn decompress(name: &str, data: &[u8], limit: usize) -> Option<Vec<u8>> {
    let mut out = Limited {
        out: Vec::new(),
        limit,
    };
    if name.ends_with(".gz") {
        std::io::copy(&mut flate2::read::MultiGzDecoder::new(data), &mut out).ok()?;
    } else if name.ends_with(".xz") {
        lzma_rs::xz_decompress(&mut std::io::BufReader::new(data), &mut out).ok()?;
    } else if name.ends_with(".bz2") {
        std::io::copy(&mut bzip2_rs::DecoderReader::new(data), &mut out).ok()?;
    } else if name.ends_with(".zst") {
        std::io::copy(&mut zstd::stream::read::Decoder::new(data).ok()?, &mut out).ok()?;
    } else {
        return (data.len() <= limit).then(|| data.to_vec());
    }
    Some(out.out)
}

/// Gzip with the default level; the same input always gives the same bytes.
pub(crate) fn gzip(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let _ = encoder.write_all(data);
    encoder.finish().unwrap_or_default()
}

/// Hex digests `(md5, sha1, sha256)` of a text, for Release and repomd files.
pub(crate) fn digests(data: &[u8]) -> (String, String, String) {
    use sha2::Digest;
    (
        hex(&md5::Md5::digest(data)),
        hex(&sha1::Sha1::digest(data)),
        hex(&sha2::Sha256::digest(data)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_order_like_semver() {
        let mut v = vec![
            "1.10.0",
            "1.2.0",
            "1.2.0-beta.2",
            "1.2.0-beta.11",
            "v1.2.0-alpha",
            "0.9",
        ];
        v.sort_by(|a, b| compare_versions(a, b));
        assert_eq!(
            v,
            [
                "0.9",
                "v1.2.0-alpha",
                "1.2.0-beta.2",
                "1.2.0-beta.11",
                "1.2.0",
                "1.10.0"
            ]
        );
    }

    #[test]
    fn xml_trees_and_escapes() {
        let doc = r#"<?xml version="1.0"?><a:p xmlns:a="x"><id>A&amp;B</id><d v="1"/><!-- c --><t><![CDATA[<x>]]></t></a:p>"#;
        let node = parse_xml(doc).unwrap();
        assert_eq!(node.name, "p");
        assert_eq!(node.child_text("id").unwrap(), "A&B");
        assert_eq!(node.child("d").unwrap().attr("v"), Some("1"));
        assert_eq!(node.child_text("t").unwrap(), "<x>");
        assert!(parse_xml("<a><b></a>").is_none());
        assert_eq!(xml_escape("a<b&\"c"), "a&lt;b&amp;&quot;c");
    }

    #[test]
    fn dates_are_formatted() {
        let t = Timestamp::from_unix_millis(1_797_503_430_123);
        assert_eq!(rfc3339(t), "2026-12-17T10:30:30Z");
        assert_eq!(rfc2822(t), "Thu, 17 Dec 2026 10:30:30 +0000");
        assert_eq!(compact(Timestamp::UNIX_EPOCH), "19700101000000");
    }

    #[test]
    fn multipart_bodies_are_split() {
        let body = b"--XX\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\n1\r\n--XX\r\nContent-Disposition: form-data; name=\"f\"; filename=\"x.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n\x00\x01\r\n--XX--\r\n";
        let parts = multipart("multipart/form-data; boundary=XX", body).unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].name, "a");
        assert_eq!(parts[0].data, b"1");
        assert_eq!(parts[1].filename.as_deref(), Some("x.bin"));
        assert_eq!(parts[1].data, [0, 1]);
    }
}
