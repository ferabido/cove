//! AWS Signature Version 4 (header and query-string forms), with `ring` for the HMAC and `sha2` for the
//! payload hash.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ring::hmac;
use sha2::{Digest, Sha256};

/// The hash of an empty payload.
pub(crate) const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// The marker of a pre-signed URL: the payload is not part of the signature.
pub(crate) const UNSIGNED_PAYLOAD: &str = "UNSIGNED-PAYLOAD";

/// Lowercase hexadecimal.
pub(crate) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
    out
}

/// The SHA-256 of `data` in hexadecimal.
pub(crate) fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

/// Percent-encoding of the SigV4 rules: everything but `A-Z a-z 0-9 - _ . ~` is encoded; `/` only when
/// `keep_slash` is false (query values, not paths).
pub(crate) fn uri_encode(text: &str, keep_slash: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(char::from(byte)),
            b'/' if keep_slash => out.push('/'),
            other => {
                out.push('%');
                out.push_str(&format!("{other:02X}"));
            }
        }
    }
    out
}

/// `(YYYYMMDD, YYYYMMDDTHHMMSSZ)` of an instant.
pub(crate) fn amz_dates(now: SystemTime) -> (String, String) {
    let secs = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (year, month, day) = civil_from_days(i64::try_from(secs / 86_400).unwrap_or(0));
    let rest = secs % 86_400;
    let date = format!("{year:04}{month:02}{day:02}");
    let stamp = format!(
        "{date}T{:02}{:02}{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    );
    (date, stamp)
}

/// Days since 1970-01-01 to a civil date (proleptic Gregorian).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (year + i64::from(month <= 2), month, day)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parses `2026-12-17T10:00:00.000Z` (the `LastModified` of S3 listings).
pub(crate) fn parse_iso8601(text: &str) -> Option<SystemTime> {
    let bytes = text.as_bytes();
    if bytes.len() < 19 || bytes[4] != b'-' || bytes[7] != b'-' || bytes[10] != b'T' {
        return None;
    }
    let num = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let days = days_from_civil(num(0..4)?, num(5..7)?, num(8..10)?);
    let secs = days * 86_400 + num(11..13)? * 3600 + num(14..16)? * 60 + num(17..19)?;
    let millis = text
        .get(19..)
        .and_then(|rest| rest.strip_prefix('.'))
        .map(|rest| {
            let digits: String = rest.chars().take_while(char::is_ascii_digit).take(3).collect();
            format!("{digits:0<3}").parse::<u64>().unwrap_or(0)
        })
        .unwrap_or(0);
    let secs = u64::try_from(secs).ok()?;
    Some(UNIX_EPOCH + Duration::from_secs(secs) + Duration::from_millis(millis))
}

/// The credentials and the scope of a signature.
pub(crate) struct Signer<'a> {
    pub access_key: &'a str,
    pub secret_key: &'a str,
    pub region: &'a str,
}

impl Signer<'_> {
    fn signing_key(&self, date: &str) -> hmac::Tag {
        let mac =
            |key: &[u8], data: &str| hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data.as_bytes());
        let k_date = mac(format!("AWS4{}", self.secret_key).as_bytes(), date);
        let k_region = mac(k_date.as_ref(), self.region);
        let k_service = mac(k_region.as_ref(), "s3");
        mac(k_service.as_ref(), "aws4_request")
    }

    fn scope(&self, date: &str) -> String {
        format!("{date}/{}/s3/aws4_request", self.region)
    }

    /// The canonical request over sorted, lowercase `headers` and sorted `query` pairs (already raw, they
    /// are encoded here).
    fn canonical(
        method: &str,
        path: &str,
        query: &[(String, String)],
        headers: &[(String, String)],
        payload_hash: &str,
    ) -> (String, String) {
        let mut query: Vec<(String, String)> = query
            .iter()
            .map(|(k, v)| (uri_encode(k, false), uri_encode(v, false)))
            .collect();
        query.sort();
        let query = query
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");
        let mut headers = headers.to_vec();
        headers.sort();
        let canonical_headers: String = headers
            .iter()
            .map(|(k, v)| format!("{k}:{}\n", v.trim()))
            .collect();
        let signed = headers
            .iter()
            .map(|(k, _)| k.as_str())
            .collect::<Vec<_>>()
            .join(";");
        (
            format!("{method}\n{path}\n{query}\n{canonical_headers}\n{signed}\n{payload_hash}"),
            signed,
        )
    }

    fn signature(&self, canonical_request: &str, date: &str, stamp: &str) -> String {
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{stamp}\n{}\n{}",
            self.scope(date),
            sha256_hex(canonical_request.as_bytes())
        );
        let key = self.signing_key(date);
        hex(hmac::sign(
            &hmac::Key::new(hmac::HMAC_SHA256, key.as_ref()),
            to_sign.as_bytes(),
        )
        .as_ref())
    }

    /// The `Authorization` header value. `path` is the already-encoded canonical path; `headers` are
    /// lowercase name and value pairs that are signed (at least `host`, `x-amz-date`,
    /// `x-amz-content-sha256`).
    pub(crate) fn authorization(
        &self,
        method: &str,
        path: &str,
        query: &[(String, String)],
        headers: &[(String, String)],
        payload_hash: &str,
        now: SystemTime,
    ) -> String {
        let (date, stamp) = amz_dates(now);
        let (canonical, signed) = Self::canonical(method, path, query, headers, payload_hash);
        let signature = self.signature(&canonical, &date, &stamp);
        format!(
            "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={signed}, Signature={signature}",
            self.access_key,
            self.scope(&date)
        )
    }

    /// The query pairs of a pre-signed URL for `method` on `path` of `host`, valid for `expires`.
    pub(crate) fn presign(
        &self,
        method: &str,
        host: &str,
        path: &str,
        extra: &[(String, String)],
        expires: Duration,
        now: SystemTime,
    ) -> Vec<(String, String)> {
        let (date, stamp) = amz_dates(now);
        let mut query: Vec<(String, String)> = extra.to_vec();
        query.extend([
            ("X-Amz-Algorithm".to_owned(), "AWS4-HMAC-SHA256".to_owned()),
            (
                "X-Amz-Credential".to_owned(),
                format!("{}/{}", self.access_key, self.scope(&date)),
            ),
            ("X-Amz-Date".to_owned(), stamp.clone()),
            (
                "X-Amz-Expires".to_owned(),
                expires.as_secs().clamp(1, 604_800).to_string(),
            ),
            ("X-Amz-SignedHeaders".to_owned(), "host".to_owned()),
        ]);
        let headers = [("host".to_owned(), host.to_owned())];
        let (canonical, _) = Self::canonical(method, path, &query, &headers, UNSIGNED_PAYLOAD);
        let signature = self.signature(&canonical, &date, &stamp);
        query.push(("X-Amz-Signature".to_owned(), signature));
        query
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_round_trip() {
        let t = UNIX_EPOCH + Duration::from_secs(1_368_144_000); // 2013-05-10
        assert_eq!(amz_dates(t).0, "20130510");
        let parsed = parse_iso8601("2013-05-10T00:00:00.000Z").unwrap();
        assert_eq!(parsed, t);
        assert_eq!(
            amz_dates(parse_iso8601("2026-12-17T10:20:30Z").unwrap()).1,
            "20261217T102030Z"
        );
    }

    /// The `GET /test.txt` example of the AWS documentation ("Signature Calculations for the
    /// Authorization Header"): the signature is `f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41`.
    #[test]
    fn matches_the_aws_documentation_example() {
        let signer = Signer {
            access_key: "AKIAIOSFODNN7EXAMPLE",
            secret_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            region: "us-east-1",
        };
        let headers = vec![
            ("host".to_owned(), "examplebucket.s3.amazonaws.com".to_owned()),
            ("range".to_owned(), "bytes=0-9".to_owned()),
            ("x-amz-content-sha256".to_owned(), EMPTY_SHA256.to_owned()),
            ("x-amz-date".to_owned(), "20130524T000000Z".to_owned()),
        ];
        let now = UNIX_EPOCH + Duration::from_secs(1_369_353_600);
        let auth = signer.authorization("GET", "/test.txt", &[], &headers, EMPTY_SHA256, now);
        assert!(
            auth.ends_with("Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"),
            "{auth}"
        );
    }

    /// The pre-signed URL example of the AWS documentation (`GET /test.txt`, 86400 s).
    #[test]
    fn presign_matches_the_aws_documentation_example() {
        let signer = Signer {
            access_key: "AKIAIOSFODNN7EXAMPLE",
            secret_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            region: "us-east-1",
        };
        let now = UNIX_EPOCH + Duration::from_secs(1_369_353_600);
        let query = signer.presign(
            "GET",
            "examplebucket.s3.amazonaws.com",
            "/test.txt",
            &[],
            Duration::from_secs(86_400),
            now,
        );
        let signature = &query.last().unwrap().1;
        assert_eq!(
            signature,
            "aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"
        );
    }
}
