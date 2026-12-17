//! Incoming mail (E13.8): reply to a notification mail to add a comment, and unsubscribe by mail.
//!
//! # How it works
//!
//! * Every notification mail carries `Reply-To: <local>+r.<token>@<domain>` when `mail.incoming_address`
//!   (`<local>@<domain>`) is set. The **token** is signed, not stored ([`super::unsubscribe`] holds the key):
//!   it names the user and the thread (HMAC-SHA-256 under the purpose `reply-thread`, so it never verifies as
//!   an unsubscribe token). `<local>+u.<token>@<domain>` is the same for unsubscribing.
//! * The job `mail.poll` ([`POLL_JOB`], every minute) reads the maildir `mail.incoming_maildir` (`new/`),
//!   hands each message to [`process`] and moves it to `cur/` flagged seen (`:2,S`). A message that fails
//!   for a reason that may pass (the database) stays in `new/`. IMAP is not implemented: let the MTA or a
//!   fetcher (`getmail`, `fetchmail`, `mbsync`) deliver into the maildir.
//! * [`process`] finds the token in the recipient headers (`To`, `Cc`, `Delivered-To`, `X-Original-To`),
//!   verifies it, checks that the sender is the user's verified primary address, drops mail that is
//!   automatic (`Auto-Submitted`, `Precedence: bulk|list|junk`), takes the text part, cuts quoted text and
//!   signature, and posts the rest as a comment **as that user** through the ordinary service, so every
//!   permission rule applies (a user who lost access gets nothing). A reply whose first line is
//!   `unsubscribe` mutes the thread instead.
//!
//! Limits: the `From` header is not authenticated (SPF, DKIM and DMARC are the MTA's job; only accept
//! mail for this mailbox that passed them); a replay of the same message is not detected.

use std::path::Path;

use cove_store::ids::{IssueId, UserId};
use cove_store::notifications as thread_store;
use ring::hmac;
use serde::Serialize;

use super::MailPolicy;
use super::unsubscribe::{make_token_for, open_token_for, signing_key};
use crate::actor::{Actor, UserActor};
use crate::ctx::Ctx;
use crate::error::Error;
use crate::issues::{self, CreateComment, IssueRef};
use crate::repos::RepoRef;

/// The scheduled job that polls the maildir.
pub const POLL_JOB: &str = "mail.poll";
/// What a reply token is signed for.
const PURPOSE_REPLY: &str = "reply-thread";
/// What an unsubscribe-by-mail token is signed for.
const PURPOSE_UNSUBSCRIBE: &str = "unsubscribe-thread-mail";
/// The most messages one poll handles.
pub const POLL_BATCH: usize = 50;
/// The largest message read (larger ones are dropped).
pub const MESSAGE_MAX_BYTES: u64 = 1024 * 1024;
/// The longest comment taken from a mail, in characters.
pub const COMMENT_MAX_CHARS: usize = 20_000;

/// Splits `local@domain`.
fn split_address(address: &str) -> Option<(&str, &str)> {
    let (local, domain) = address.trim().rsplit_once('@')?;
    (!local.is_empty() && !domain.is_empty() && !local.contains('+')).then_some((local, domain))
}

/// The `Reply-To` address of a notification for `user` about `issue`; `None` when replies by mail are off.
pub(crate) fn reply_address(
    policy: &MailPolicy,
    key: &hmac::Key,
    user: UserId,
    issue: IssueId,
) -> Option<String> {
    let base = policy.reply_address.as_deref()?;
    let (local, domain) = split_address(base)?;
    let token = make_token_for(key, PURPOSE_REPLY, user, issue);
    Some(format!("{local}+r.{token}@{domain}"))
}

/// The address that unsubscribes `user` from `issue` when a mail is sent to it.
pub async fn unsubscribe_address(ctx: &Ctx, user: UserId, issue: IssueId) -> Result<Option<String>, Error> {
    let Some(base) = ctx.mail_policy().reply_address.clone() else {
        return Ok(None);
    };
    let Some((local, domain)) = split_address(&base) else {
        return Ok(None);
    };
    let key = signing_key(ctx).await?;
    let token = make_token_for(&key, PURPOSE_UNSUBSCRIBE, user, issue);
    Ok(Some(format!("{local}+u.{token}@{domain}")))
}

/// What became of a message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Outcome {
    /// A comment was added.
    Commented,
    /// The thread was muted.
    Unsubscribed,
    /// Nothing was done; the reason is for the log.
    Ignored(&'static str),
}

// --- parsing -----------------------------------------------------------------------------------------

/// A message as far as this module reads it.
#[derive(Debug, Default)]
pub struct Parsed {
    /// The headers, names lower-cased, values unfolded; in order.
    pub headers: Vec<(String, String)>,
    /// The first `text/plain` part, decoded.
    pub text: String,
}

impl Parsed {
    /// The first value of a header.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    fn all(&self, name: &str) -> impl Iterator<Item = &str> {
        self.headers
            .iter()
            .filter(move |(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

fn split_head(raw: &[u8]) -> (&[u8], &[u8]) {
    for (i, w) in raw.windows(4).enumerate() {
        if w == b"\r\n\r\n" {
            return (&raw[..i], &raw[i + 4..]);
        }
    }
    for (i, w) in raw.windows(2).enumerate() {
        if w == b"\n\n" {
            return (&raw[..i], &raw[i + 2..]);
        }
    }
    (raw, &[])
}

fn parse_headers(head: &[u8]) -> Vec<(String, String)> {
    let text = String::from_utf8_lossy(head);
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        if line.starts_with([' ', '\t']) {
            if let Some((_, value)) = out.last_mut() {
                value.push(' ');
                value.push_str(line.trim());
            }
        } else if let Some((name, value)) = line.split_once(':') {
            out.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
        }
    }
    out
}

/// A parameter of a header value (`boundary`, `charset`), unquoted.
fn param(value: &str, name: &str) -> Option<String> {
    for part in value.split(';').skip(1) {
        let (key, val) = part.split_once('=')?;
        if key.trim().eq_ignore_ascii_case(name) {
            return Some(val.trim().trim_matches('"').to_owned());
        }
    }
    None
}

fn decode_quoted_printable(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        match data[i] {
            b'=' if i + 1 < data.len() && (data[i + 1] == b'\n' || data[i + 1] == b'\r') => {
                // A soft line break.
                i += 1;
                if data[i] == b'\r' && data.get(i + 1) == Some(&b'\n') {
                    i += 1;
                }
                i += 1;
            }
            b'=' if data.len() > i + 2 => {
                let hex = std::str::from_utf8(&data[i + 1..i + 3])
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok());
                match hex {
                    Some(byte) => {
                        out.push(byte);
                        i += 3;
                    }
                    None => {
                        out.push(b'=');
                        i += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    out
}

fn decode_body(headers: &[(String, String)], body: &[u8]) -> Vec<u8> {
    let encoding = headers
        .iter()
        .find(|(n, _)| n == "content-transfer-encoding")
        .map(|(_, v)| v.to_ascii_lowercase())
        .unwrap_or_default();
    match encoding.trim() {
        "base64" => {
            let compact: Vec<u8> = body
                .iter()
                .copied()
                .filter(|b| !b.is_ascii_whitespace())
                .collect();
            let text = String::from_utf8_lossy(&compact).into_owned();
            <base64ct::Base64 as base64ct::Encoding>::decode_vec(&text).unwrap_or_default()
        }
        "quoted-printable" => decode_quoted_printable(body),
        _ => body.to_vec(),
    }
}

fn to_text(bytes: Vec<u8>, charset: Option<&str>) -> String {
    match charset.map(str::to_ascii_lowercase).as_deref() {
        Some("iso-8859-1" | "latin1" | "iso-8859-15" | "windows-1252") => {
            bytes.iter().map(|&b| char::from(b)).collect()
        }
        _ => String::from_utf8_lossy(&bytes).into_owned(),
    }
}

fn find_text(headers: &[(String, String)], body: &[u8], depth: usize) -> Option<String> {
    let content_type = headers
        .iter()
        .find(|(n, _)| n == "content-type")
        .map(|(_, v)| v.as_str())
        .unwrap_or("text/plain");
    let lower = content_type.to_ascii_lowercase();
    let disposition = headers
        .iter()
        .find(|(n, _)| n == "content-disposition")
        .map(|(_, v)| v.to_ascii_lowercase())
        .unwrap_or_default();
    if lower.starts_with("multipart/") && depth < 4 {
        let boundary = param(content_type, "boundary")?;
        let marker = format!("--{boundary}");
        let text = String::from_utf8_lossy(body).into_owned();
        for part in text.split(&marker).skip(1) {
            if part.starts_with("--") {
                break;
            }
            let part = part
                .strip_prefix("\r\n")
                .or_else(|| part.strip_prefix('\n'))
                .unwrap_or(part);
            let (head, rest) = split_head(part.as_bytes());
            let part_headers = parse_headers(head);
            if let Some(found) = find_text(&part_headers, rest, depth + 1) {
                return Some(found);
            }
        }
        return None;
    }
    if (lower.starts_with("text/plain") || !lower.contains('/')) && !disposition.starts_with("attachment") {
        let charset = param(content_type, "charset");
        return Some(to_text(decode_body(headers, body), charset.as_deref()));
    }
    None
}

/// Reads the headers and the first plain-text part of a message.
pub fn parse_message(raw: &[u8]) -> Parsed {
    let (head, body) = split_head(raw);
    let headers = parse_headers(head);
    let text = find_text(&headers, body, 0).unwrap_or_default();
    Parsed { headers, text }
}

/// The addresses in a header value (`Name <a@b>, c@d`), as written (the token of a reply address is case-sensitive).
fn addresses(value: &str) -> Vec<String> {
    value
        .split(',')
        .filter_map(|item| {
            let item = item.trim();
            let inner = match (item.rfind('<'), item.rfind('>')) {
                (Some(a), Some(b)) if a < b => &item[a + 1..b],
                _ => item,
            };
            let inner = inner.trim();
            inner.contains('@').then(|| inner.to_owned())
        })
        .collect()
}

/// The new text of a reply: quoted lines, the "wrote:" line that introduces them and the signature (`-- `)
/// are cut; blank lines at both ends go.
pub fn reply_text(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n");
    let mut lines: Vec<&str> = Vec::new();
    for line in normalized.lines() {
        if line == "-- " || line == "--" {
            break;
        }
        lines.push(line);
    }
    // Quoted block: everything from the "... wrote:" line before the first quoted line.
    let first_quote = lines.iter().position(|l| l.trim_start().starts_with('>'));
    let mut end = first_quote.unwrap_or(lines.len());
    if first_quote.is_some() {
        while end > 0 && lines[end - 1].trim().is_empty() {
            end -= 1;
        }
        if end > 0 && {
            let l = lines[end - 1].trim().to_ascii_lowercase();
            l.ends_with("wrote:") || l.ends_with("schrieb:") || l.ends_with("a écrit :")
        } {
            end -= 1;
        }
    }
    let kept: Vec<&str> = lines[..end]
        .iter()
        .copied()
        .filter(|l| !l.trim_start().starts_with('>'))
        .collect();
    let joined = kept.join("\n");
    let trimmed = joined.trim();
    trimmed.chars().take(COMMENT_MAX_CHARS).collect()
}

// --- processing --------------------------------------------------------------------------------------

/// The token of a recipient address of this mailbox: `(kind, token)` with `kind` `r` or `u`.
fn token_in(addresses: &[String], base: &str) -> Option<(char, String)> {
    let (local, domain) = split_address(base)?;
    let prefix = format!("{}+", local.to_ascii_lowercase());
    let domain = domain.to_ascii_lowercase();
    for address in addresses {
        let (l, d) = address.rsplit_once('@')?;
        if !d.eq_ignore_ascii_case(&domain) {
            continue;
        }
        let Some(tag) = l
            .get(..prefix.len())
            .filter(|p| p.eq_ignore_ascii_case(&prefix))
            .map(|_| &l[prefix.len()..])
        else {
            continue;
        };
        let mut chars = tag.chars();
        let kind = chars.next()?;
        if chars.next() == Some('.') && (kind == 'r' || kind == 'u') {
            return Some((kind, tag[2..].to_owned()));
        }
    }
    None
}

/// Handles one message. Errors are temporary (the database); everything else is an [`Outcome`].
///
/// Errors: `Internal` and the errors of the stores.
pub async fn process(ctx: &Ctx, raw: &[u8]) -> Result<Outcome, Error> {
    let policy = ctx.mail_policy();
    let Some(base) = policy.reply_address.clone() else {
        return Ok(Outcome::Ignored("replies by mail are off"));
    };
    let parsed = parse_message(raw);
    if parsed
        .header("auto-submitted")
        .is_some_and(|v| !v.eq_ignore_ascii_case("no"))
        || parsed
            .header("precedence")
            .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "bulk" | "list" | "junk"))
    {
        return Ok(Outcome::Ignored("an automatic message"));
    }
    let recipients: Vec<String> = ["to", "cc", "delivered-to", "x-original-to"]
        .iter()
        .flat_map(|h| parsed.all(h).flat_map(addresses).collect::<Vec<_>>())
        .collect();
    let Some((kind, token)) = token_in(&recipients, &base) else {
        return Ok(Outcome::Ignored("no reply address"));
    };
    let key = signing_key(ctx).await?;
    let purpose = if kind == 'r' {
        PURPOSE_REPLY
    } else {
        PURPOSE_UNSUBSCRIBE
    };
    let Some((user, issue)) = open_token_for(&key, purpose, &token) else {
        return Ok(Outcome::Ignored("the token does not verify"));
    };
    // The sender must be the user's own address.
    let Some(address) = super::addresses::deliverable_address(ctx, user).await? else {
        return Ok(Outcome::Ignored("the user has no deliverable address"));
    };
    let from = parsed.header("from").map(addresses).unwrap_or_default();
    if !from.iter().any(|a| a.eq_ignore_ascii_case(&address)) {
        return Ok(Outcome::Ignored("the sender is not the user"));
    }
    let Some(row) = cove_store::users::get(ctx.store().reader(), user).await? else {
        return Ok(Outcome::Ignored("the user is gone"));
    };
    let actor = Actor::User(UserActor::new(user, row.is_admin));
    let Some(thread) = thread_store::thread(ctx.store().reader(), issue).await? else {
        return Ok(Outcome::Ignored("the thread is gone"));
    };
    let text = reply_text(&parsed.text);
    if kind == 'u'
        || text
            .lines()
            .next()
            .is_some_and(|l| l.trim().eq_ignore_ascii_case("unsubscribe"))
    {
        let mut uow = ctx.write(&Actor::System).await?;
        let now = uow.now();
        cove_store::watching::set_subscription(uow.tx(), issue, user, false, "manual", now).await?;
        uow.commit().await?;
        return Ok(Outcome::Unsubscribed);
    }
    if text.is_empty() {
        return Ok(Outcome::Ignored("no text"));
    }
    match issues::create_comment(
        ctx,
        &actor,
        CreateComment {
            issue: IssueRef::new(RepoRef::Id(thread.repository_id), thread.number),
            body: text,
        },
    )
    .await
    {
        Ok(_) => Ok(Outcome::Commented),
        Err(Error::NotFound | Error::Forbidden | Error::Unauthenticated) => {
            Ok(Outcome::Ignored("the user may not comment"))
        }
        Err(Error::Conflict { .. } | Error::Invalid { .. }) => {
            Ok(Outcome::Ignored("the comment is not accepted"))
        }
        Err(error) => Err(error),
    }
}

/// What one poll did.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct PollReport {
    /// Comments added.
    pub commented: usize,
    /// Threads muted.
    pub unsubscribed: usize,
    /// Messages dropped (with a reason in the log).
    pub ignored: usize,
    /// Messages left for the next poll (a temporary failure).
    pub deferred: usize,
}

/// Polls the maildir `dir` once: up to [`POLL_BATCH`] messages of `new/`, each handled by [`process`] and
/// moved to `cur/` as seen.
pub async fn poll_maildir(ctx: &Ctx, dir: &Path) -> Result<PollReport, Error> {
    let new = dir.join("new");
    let cur = dir.join("cur");
    let listing = {
        let new = new.clone();
        tokio::task::spawn_blocking(move || -> std::io::Result<Vec<std::path::PathBuf>> {
            let mut files: Vec<_> = std::fs::read_dir(&new)?
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.is_file())
                .collect();
            files.sort();
            files.truncate(POLL_BATCH);
            Ok(files)
        })
        .await
        .map_err(|_| Error::Internal)?
    };
    let files = match listing {
        Ok(files) => files,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(PollReport::default()),
        Err(error) => {
            tracing::warn!(dir = %dir.display(), %error, "cannot read the incoming maildir");
            return Err(Error::Internal);
        }
    };
    let mut report = PollReport::default();
    for path in files {
        let read = {
            let path = path.clone();
            tokio::task::spawn_blocking(move || -> std::io::Result<Option<Vec<u8>>> {
                use std::io::Read;
                let mut data = Vec::new();
                std::fs::File::open(&path)?
                    .take(MESSAGE_MAX_BYTES + 1)
                    .read_to_end(&mut data)?;
                Ok((data.len() as u64 <= MESSAGE_MAX_BYTES).then_some(data))
            })
            .await
            .map_err(|_| Error::Internal)?
        };
        let outcome = match read {
            Ok(Some(raw)) => match process(ctx, &raw).await {
                Ok(outcome) => outcome,
                Err(error) => {
                    tracing::warn!(%error, "an incoming message is left for the next poll");
                    report.deferred += 1;
                    continue;
                }
            },
            Ok(None) => Outcome::Ignored("too large"),
            Err(_) => Outcome::Ignored("unreadable"),
        };
        match &outcome {
            Outcome::Commented => report.commented += 1,
            Outcome::Unsubscribed => report.unsubscribed += 1,
            Outcome::Ignored(reason) => {
                tracing::info!(reason, "an incoming message was not used");
                report.ignored += 1;
            }
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let target = cur.join(format!("{}:2,S", name.split(":2,").next().unwrap_or(&name)));
        let cur_dir = cur.clone();
        let from = path.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = std::fs::create_dir_all(&cur_dir);
            std::fs::rename(from, target)
        })
        .await;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_and_multipart_messages_are_read() {
        let raw = b"From: A <a@x.org>\r\nTo: reply+r.1.2.sig@forge.org\r\nSubject: Re: x\r\n\r\nHello\r\n";
        let p = parse_message(raw);
        assert_eq!(p.header("subject"), Some("Re: x"));
        assert_eq!(p.text.trim(), "Hello");

        let multipart = b"From: a@x.org\nContent-Type: multipart/alternative; boundary=\"B\"\n\n--B\nContent-Type: text/plain; charset=utf-8\nContent-Transfer-Encoding: quoted-printable\n\nCaf=C3=A9 =\nok\n--B\nContent-Type: text/html\n\n<p>no</p>\n--B--\n";
        assert_eq!(parse_message(multipart).text.trim(), "Caf\u{e9} ok");

        let b64 = b"Content-Type: text/plain\nContent-Transfer-Encoding: base64\n\nSGVsbG8gd29ybGQ=\n";
        assert_eq!(parse_message(b64).text.trim(), "Hello world");
    }

    #[test]
    fn quotes_and_signatures_are_cut() {
        let text = "Looks good.\n\nOn Mon, 1 Jan 2027, Forge wrote:\n> old text\n> more\n\n-- \nAlice";
        assert_eq!(reply_text(text), "Looks good.");
        assert_eq!(reply_text("> only quote"), "");
        assert_eq!(reply_text("unsubscribe\n"), "unsubscribe");
    }

    #[test]
    fn the_token_is_found_in_the_recipients_of_this_mailbox_only() {
        let list = vec![
            "someone@else.org".to_owned(),
            "reply+r.7.42.abc_-d@forge.org".to_owned(),
        ];
        assert_eq!(
            token_in(&list, "reply@forge.org"),
            Some(('r', "7.42.abc_-d".to_owned()))
        );
        assert_eq!(token_in(&list, "reply@other.org"), None);
        assert_eq!(
            token_in(&["reply+x.1@forge.org".to_owned()], "reply@forge.org"),
            None
        );
        assert_eq!(addresses("Al <A@X.org>, b@y.org"), ["A@X.org", "b@y.org"]);
    }
}
