//! The S3 client: the handful of operations the object store needs (PUT, multipart upload, GET, HEAD,
//! DELETE, server-side copy, list, pre-signed GET).

use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use reqwest::{Method, StatusCode};
use tokio::io::AsyncReadExt;
use url::Url;

use crate::sign::{EMPTY_SHA256, Signer, amz_dates, parse_iso8601, sha256_hex, uri_encode};

/// Where and how to reach the bucket.
#[derive(Clone)]
#[non_exhaustive]
pub struct S3Config {
    /// The endpoint, `https://s3.eu-central-1.amazonaws.com` or `http://127.0.0.1:9000`.
    pub endpoint: String,
    /// The region the signature is made for (`us-east-1` for most S3-compatible servers).
    pub region: String,
    /// The bucket; it must exist.
    pub bucket: String,
    /// A prefix every key gets, `""` or ending in `/`.
    pub prefix: String,
    /// The access key id.
    pub access_key: String,
    /// The secret access key.
    pub secret_key: String,
    /// `endpoint/bucket/key` (true, the default; what MinIO and most servers want) or
    /// `bucket.endpoint/key`.
    pub path_style: bool,
    /// Files larger than this go up in parts.
    pub multipart_threshold: u64,
    /// The size of one part (at least 5 MiB, except in tests against servers that allow less).
    pub part_size: u64,
    /// A timeout for one request (not for the whole transfer of a download stream).
    pub request_timeout: Duration,
}

impl std::fmt::Debug for S3Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3Config")
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("bucket", &self.bucket)
            .field("prefix", &self.prefix)
            .field("access_key", &self.access_key)
            .field("secret_key", &"<hidden>")
            .field("path_style", &self.path_style)
            .finish_non_exhaustive()
    }
}

impl S3Config {
    /// A configuration with the defaults: path style, multipart above 64 MiB in parts of 16 MiB.
    pub fn new(
        endpoint: impl Into<String>,
        region: impl Into<String>,
        bucket: impl Into<String>,
        access_key: impl Into<String>,
        secret_key: impl Into<String>,
    ) -> Self {
        Self {
            endpoint: endpoint.into(),
            region: region.into(),
            bucket: bucket.into(),
            prefix: String::new(),
            access_key: access_key.into(),
            secret_key: secret_key.into(),
            path_style: true,
            multipart_threshold: 64 * 1024 * 1024,
            part_size: 16 * 1024 * 1024,
            request_timeout: Duration::from_secs(300),
        }
    }
}

/// What a failed request says.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum S3Error {
    /// The server answered with an error status.
    #[error("S3 answered {status} {code}: {message}")]
    Status {
        /// The HTTP status.
        status: u16,
        /// The error code of the XML body (`NoSuchKey`, `AccessDenied`, ...), if any.
        code: String,
        /// The message of the body.
        message: String,
    },
    /// The request did not complete.
    #[error("S3 request failed: {0}")]
    Transport(#[from] reqwest::Error),
    /// A local file could not be read.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// The configuration is unusable.
    #[error("S3 configuration: {0}")]
    Config(String),
    /// The answer did not have the expected shape.
    #[error("unexpected S3 answer: {0}")]
    Protocol(String),
}

impl From<S3Error> for io::Error {
    fn from(error: S3Error) -> Self {
        match error {
            S3Error::Io(error) => error,
            S3Error::Status { status: 404, .. } => io::Error::new(io::ErrorKind::NotFound, error),
            S3Error::Status { status: 403, .. } => io::Error::new(io::ErrorKind::PermissionDenied, error),
            other => io::Error::other(other),
        }
    }
}

/// One entry of a listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    /// The key, with the prefix.
    pub key: String,
    /// The size in bytes.
    pub size: u64,
    /// The time of the last write.
    pub modified: SystemTime,
}

/// What `HEAD` tells.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    /// The size in bytes.
    pub size: u64,
}

/// A client for one bucket. Cheap to clone.
#[derive(Clone)]
pub struct S3Client {
    config: S3Config,
    http: reqwest::Client,
    base: Url,
}

impl std::fmt::Debug for S3Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3Client").field("config", &self.config).finish()
    }
}

type Query = Vec<(String, String)>;

/// A zero-length body (the request must still carry `Content-Length: 0`).
fn empty() -> (reqwest::Body, u64) {
    (reqwest::Body::from(Bytes::new()), 0)
}

impl S3Client {
    /// A client for `config`.
    pub fn new(config: S3Config) -> Result<Self, S3Error> {
        let base = Url::parse(config.endpoint.trim_end_matches('/'))
            .map_err(|e| S3Error::Config(format!("endpoint: {e}")))?;
        if !matches!(base.scheme(), "http" | "https") || base.host_str().is_none() {
            return Err(S3Error::Config("endpoint must be an http or https URL".into()));
        }
        if config.bucket.is_empty() {
            return Err(S3Error::Config("bucket is empty".into()));
        }
        if !config.prefix.is_empty() && !config.prefix.ends_with('/') {
            return Err(S3Error::Config("prefix must be empty or end in '/'".into()));
        }
        let http = reqwest::Client::builder()
            .timeout(config.request_timeout)
            .build()
            .map_err(S3Error::Transport)?;
        Ok(Self { config, http, base })
    }

    /// The configuration.
    pub fn config(&self) -> &S3Config {
        &self.config
    }

    fn signer(&self) -> Signer<'_> {
        Signer {
            access_key: &self.config.access_key,
            secret_key: &self.config.secret_key,
            region: &self.config.region,
        }
    }

    /// The `Host` header value, with the port when it is not the default one.
    fn host_header(&self) -> String {
        let host = self.base.host_str().unwrap_or_default();
        let host = if self.config.path_style {
            host.to_owned()
        } else {
            format!("{}.{host}", self.config.bucket)
        };
        match self.base.port() {
            Some(port) => format!("{host}:{port}"),
            None => host,
        }
    }

    /// `(absolute URL without query, canonical path)` of `key` (the bucket itself when `key` is empty).
    fn locate(&self, key: &str) -> (String, String) {
        let mut path = String::new();
        if self.config.path_style {
            path.push('/');
            path.push_str(&uri_encode(&self.config.bucket, false));
        }
        if !key.is_empty() {
            path.push('/');
            path.push_str(&uri_encode(key, true));
        } else if path.is_empty() {
            path.push('/');
        }
        let host = self.host_header();
        (format!("{}://{host}{path}", self.base.scheme()), path)
    }

    /// The object key of `key` below the prefix.
    pub fn full_key(&self, key: &str) -> String {
        format!("{}{key}", self.config.prefix)
    }

    async fn send(
        &self,
        method: Method,
        key: &str,
        query: &Query,
        extra: &[(&str, String)],
        payload_hash: &str,
        body: Option<(reqwest::Body, u64)>,
    ) -> Result<reqwest::Response, S3Error> {
        let (url, path) = self.locate(key);
        let now = SystemTime::now();
        let (_, stamp) = amz_dates(now);
        let mut headers = vec![
            ("host".to_owned(), self.host_header()),
            ("x-amz-content-sha256".to_owned(), payload_hash.to_owned()),
            ("x-amz-date".to_owned(), stamp),
        ];
        for (name, value) in extra {
            headers.push(((*name).to_owned(), value.clone()));
        }
        let authorization =
            self.signer()
                .authorization(method.as_str(), &path, query, &headers, payload_hash, now);
        let mut url = Url::parse(&url).map_err(|e| S3Error::Protocol(e.to_string()))?;
        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (k, v) in query {
                pairs.append_pair(k, v);
            }
        }
        let mut request = self.http.request(method, url);
        for (name, value) in &headers {
            if name != "host" {
                request = request.header(name.as_str(), value.as_str());
            }
        }
        request = request.header("authorization", authorization);
        if let Some((body, length)) = body {
            request = request.header("content-length", length).body(body);
        }
        Ok(request.send().await?)
    }

    async fn fail(response: reqwest::Response) -> S3Error {
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        S3Error::Status {
            status,
            code: xml_tag(&text, "Code").unwrap_or_default(),
            message: xml_tag(&text, "Message").unwrap_or_default(),
        }
    }

    /// Uploads the file at `path` as `key` (below the prefix): one request, or parts above the
    /// multipart threshold.
    pub async fn put_file(&self, key: &str, path: &Path) -> Result<(), S3Error> {
        let full = self.full_key(key);
        let size = tokio::fs::metadata(path).await?.len();
        if size > self.config.multipart_threshold {
            return self.put_multipart(&full, path, size).await;
        }
        let hash = hash_file(path).await?;
        let file = tokio::fs::File::open(path).await?;
        let stream = tokio_util::io::ReaderStream::with_capacity(file, 256 * 1024);
        let response = self
            .send(
                Method::PUT,
                &full,
                &Vec::new(),
                &[],
                &hash,
                Some((reqwest::Body::wrap_stream(stream), size)),
            )
            .await?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(Self::fail(response).await)
        }
    }

    async fn put_multipart(&self, full: &str, path: &Path, size: u64) -> Result<(), S3Error> {
        let part_size = self.config.part_size.max(1);
        let response = self
            .send(
                Method::POST,
                full,
                &vec![("uploads".into(), String::new())],
                &[],
                EMPTY_SHA256,
                Some(empty()),
            )
            .await?;
        if !response.status().is_success() {
            return Err(Self::fail(response).await);
        }
        let text = response.text().await?;
        let upload_id = xml_tag(&text, "UploadId").ok_or_else(|| S3Error::Protocol("no UploadId".into()))?;
        match self.upload_parts(full, path, size, part_size, &upload_id).await {
            Ok(()) => Ok(()),
            Err(error) => {
                let _ = self.abort_multipart(full, &upload_id).await;
                Err(error)
            }
        }
    }

    async fn upload_parts(
        &self,
        full: &str,
        path: &Path,
        size: u64,
        part_size: u64,
        upload_id: &str,
    ) -> Result<(), S3Error> {
        let mut file = tokio::fs::File::open(path).await?;
        let mut etags = Vec::new();
        let mut remaining = size;
        let mut number = 1_u32;
        while remaining > 0 {
            let len = remaining.min(part_size);
            let mut buffer =
                vec![0_u8; usize::try_from(len).map_err(|_| io::Error::other("part too large"))?];
            file.read_exact(&mut buffer).await?;
            let hash = sha256_hex(&buffer);
            let query = vec![
                ("partNumber".to_owned(), number.to_string()),
                ("uploadId".to_owned(), upload_id.to_owned()),
            ];
            let response = self
                .send(
                    Method::PUT,
                    full,
                    &query,
                    &[],
                    &hash,
                    Some((reqwest::Body::from(Bytes::from(buffer)), len)),
                )
                .await?;
            if !response.status().is_success() {
                return Err(Self::fail(response).await);
            }
            let etag = response
                .headers()
                .get("etag")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| S3Error::Protocol("part without ETag".into()))?
                .to_owned();
            etags.push((number, etag));
            remaining -= len;
            number += 1;
        }
        let mut xml = String::from("<CompleteMultipartUpload>");
        for (number, etag) in &etags {
            xml.push_str(&format!(
                "<Part><PartNumber>{number}</PartNumber><ETag>{}</ETag></Part>",
                xml_escape(etag)
            ));
        }
        xml.push_str("</CompleteMultipartUpload>");
        let hash = sha256_hex(xml.as_bytes());
        let length = xml.len() as u64;
        let response = self
            .send(
                Method::POST,
                full,
                &vec![("uploadId".into(), upload_id.to_owned())],
                &[],
                &hash,
                Some((reqwest::Body::from(xml), length)),
            )
            .await?;
        if !response.status().is_success() {
            return Err(Self::fail(response).await);
        }
        // S3 may answer 200 with an error document.
        let text = response.text().await?;
        if text.contains("<Error>") {
            return Err(S3Error::Status {
                status: 200,
                code: xml_tag(&text, "Code").unwrap_or_default(),
                message: xml_tag(&text, "Message").unwrap_or_default(),
            });
        }
        Ok(())
    }

    async fn abort_multipart(&self, full: &str, upload_id: &str) -> Result<(), S3Error> {
        self.send(
            Method::DELETE,
            full,
            &vec![("uploadId".into(), upload_id.to_owned())],
            &[],
            EMPTY_SHA256,
            None,
        )
        .await?;
        Ok(())
    }

    /// Uploads `data` as `key` (used by tests and small objects).
    pub async fn put_bytes(&self, key: &str, data: Vec<u8>) -> Result<(), S3Error> {
        let full = self.full_key(key);
        let hash = sha256_hex(&data);
        let length = data.len() as u64;
        let response = self
            .send(
                Method::PUT,
                &full,
                &Vec::new(),
                &[],
                &hash,
                Some((reqwest::Body::from(data), length)),
            )
            .await?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(Self::fail(response).await)
        }
    }

    /// Size of the object, or `None` when there is none.
    pub async fn head(&self, key: &str) -> Result<Option<Head>, S3Error> {
        let response = self
            .send(
                Method::HEAD,
                &self.full_key(key),
                &Vec::new(),
                &[],
                EMPTY_SHA256,
                None,
            )
            .await?;
        match response.status() {
            StatusCode::NOT_FOUND => Ok(None),
            status if status.is_success() => Ok(Some(Head {
                size: response
                    .headers()
                    .get("content-length")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0),
            })),
            _ => Err(S3Error::Status {
                status: response.status().as_u16(),
                code: String::new(),
                message: "HEAD failed".into(),
            }),
        }
    }

    /// Opens the object for streaming; `NotFound` (as [`S3Error::Status`] 404) when there is none.
    pub async fn get(&self, key: &str) -> Result<reqwest::Response, S3Error> {
        let response = self
            .send(
                Method::GET,
                &self.full_key(key),
                &Vec::new(),
                &[],
                EMPTY_SHA256,
                None,
            )
            .await?;
        if response.status().is_success() {
            Ok(response)
        } else {
            Err(Self::fail(response).await)
        }
    }

    /// Creates the bucket when it does not exist (tests and first setup; a bucket that exists is fine).
    pub async fn ensure_bucket(&self) -> Result<(), S3Error> {
        let response = self
            .send(Method::PUT, "", &Vec::new(), &[], EMPTY_SHA256, Some(empty()))
            .await?;
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        let error = Self::fail(response).await;
        match &error {
            S3Error::Status { code, .. }
                if code == "BucketAlreadyOwnedByYou" || code == "BucketAlreadyExists" =>
            {
                Ok(())
            }
            _ => Err(error),
        }
    }

    /// Deletes the object (S3 answers 204 whether there was one or not).
    pub async fn delete(&self, key: &str) -> Result<(), S3Error> {
        let response = self
            .send(
                Method::DELETE,
                &self.full_key(key),
                &Vec::new(),
                &[],
                EMPTY_SHA256,
                None,
            )
            .await?;
        if response.status().is_success() || response.status() == StatusCode::NOT_FOUND {
            Ok(())
        } else {
            Err(Self::fail(response).await)
        }
    }

    /// Writes the object onto itself, which sets its modification time to now (the content is the
    /// same, by construction of content addressing).
    pub async fn touch(&self, key: &str) -> Result<(), S3Error> {
        let full = self.full_key(key);
        let source = format!("/{}/{}", self.config.bucket, uri_encode(&full, true));
        let response = self
            .send(
                Method::PUT,
                &full,
                &Vec::new(),
                &[
                    ("x-amz-copy-source", source),
                    ("x-amz-metadata-directive", "REPLACE".to_owned()),
                ],
                EMPTY_SHA256,
                Some(empty()),
            )
            .await?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(Self::fail(response).await)
        }
    }

    /// All objects whose key (below the prefix) starts with `start`, in key order.
    pub async fn list(&self, start: &str) -> Result<Vec<Listed>, S3Error> {
        let mut found = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut query = vec![
                ("list-type".to_owned(), "2".to_owned()),
                ("prefix".to_owned(), self.full_key(start)),
            ];
            if let Some(token) = &token {
                query.push(("continuation-token".to_owned(), token.clone()));
            }
            let response = self
                .send(Method::GET, "", &query, &[], EMPTY_SHA256, None)
                .await?;
            if !response.status().is_success() {
                return Err(Self::fail(response).await);
            }
            let text = response.text().await?;
            for block in xml_blocks(&text, "Contents") {
                let key =
                    xml_tag(block, "Key").ok_or_else(|| S3Error::Protocol("entry without Key".into()))?;
                found.push(Listed {
                    key,
                    size: xml_tag(block, "Size").and_then(|v| v.parse().ok()).unwrap_or(0),
                    modified: xml_tag(block, "LastModified")
                        .and_then(|v| parse_iso8601(&v))
                        .unwrap_or(SystemTime::UNIX_EPOCH),
                });
            }
            if xml_tag(&text, "IsTruncated").as_deref() == Some("true") {
                token = xml_tag(&text, "NextContinuationToken");
                if token.is_none() {
                    return Err(S3Error::Protocol("truncated listing without a token".into()));
                }
            } else {
                return Ok(found);
            }
        }
    }

    /// A pre-signed URL that downloads `key` without credentials until `expires` has passed.
    /// `disposition` becomes the `Content-Disposition` of the answer.
    pub fn presign_get(&self, key: &str, expires: Duration, disposition: Option<&str>) -> String {
        let (url, path) = self.locate(&self.full_key(key));
        let extra: Query = disposition
            .map(|d| vec![("response-content-disposition".to_owned(), d.to_owned())])
            .unwrap_or_default();
        let query = self.signer().presign(
            "GET",
            &self.host_header(),
            &path,
            &extra,
            expires,
            SystemTime::now(),
        );
        let encoded: Vec<String> = query
            .iter()
            .map(|(k, v)| format!("{}={}", uri_encode(k, false), uri_encode(v, false)))
            .collect();
        format!("{url}?{}", encoded.join("&"))
    }
}

async fn hash_file(path: &Path) -> io::Result<String> {
    use sha2::{Digest, Sha256};
    let mut file = tokio::fs::File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 256 * 1024];
    loop {
        let n = file.read(&mut buffer).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(crate::sign::hex(&hasher.finalize()))
}

/// The text of the first `<tag>` element, with the five XML entities decoded.
fn xml_tag(text: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&format!("</{tag}>"))? + start;
    Some(xml_unescape(&text[start..end]))
}

/// The inner text of every `<tag>...</tag>` element.
fn xml_blocks<'a>(text: &'a str, tag: &str) -> Vec<&'a str> {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(&open) {
        let after = &rest[start + open.len()..];
        let Some(end) = after.find(&close) else { break };
        out.push(&after[..end]);
        rest = &after[end + close.len()..];
    }
    out
}

fn xml_unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_helpers() {
        let text =
            "<R><Contents><Key>a&amp;b</Key><Size>3</Size></Contents><Contents><Key>c</Key></Contents></R>";
        let blocks = xml_blocks(text, "Contents");
        assert_eq!(blocks.len(), 2);
        assert_eq!(xml_tag(blocks[0], "Key").as_deref(), Some("a&b"));
        assert_eq!(xml_tag(blocks[1], "Size"), None);
    }

    #[test]
    fn urls_for_both_styles() {
        let mut config = S3Config::new("http://127.0.0.1:9000", "us-east-1", "bkt", "a", "b");
        let client = S3Client::new(config.clone()).unwrap();
        assert_eq!(client.locate("p/k").0, "http://127.0.0.1:9000/bkt/p/k");
        config.path_style = false;
        config.endpoint = "https://s3.example.org".into();
        let client = S3Client::new(config).unwrap();
        assert_eq!(client.locate("k").0, "https://bkt.s3.example.org/k");
        assert_eq!(client.locate("").1, "/");
    }
}
