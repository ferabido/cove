//! Body formats of webhooks (E12.8): Gitea's own JSON, and the shapes that chat and service receivers expect.
//!
//! The delivery stores Gitea's payload ([`super::payload`]). At the moment of sending, [`render`] turns it
//! into the body of the hook's [`HookFormat`]. The conversion is a pure function of the payload and the
//! event, so it is tested by shape (`tests/hooks_formats.rs`). The shapes follow the receivers' public
//! documentation and Gitea's `services/webhook/*.go` (MIT, behaviour only, see THIRD-PARTY-NOTICES.md).
//!
//! | Format | Body | Notes |
//! |---|---|---|
//! | `gitea` | the payload | default |
//! | `slack` | `{text, attachments:[{color,title,title_link,text}]}` | incoming webhook URL |
//! | `discord` | `{username, avatar_url, embeds:[{title,description,url,color,author}]}` | |
//! | `msteams` | a `MessageCard` | |
//! | `telegram` | `{text, parse_mode:"HTML", disable_web_page_preview}` | chat id in the URL query |
//! | `matrix` | `m.notice` with HTML | sent as `PUT`; the delivery id is appended as transaction id |
//! | `feishu` | `{msg_type:"text", content:{text}}` | |
//! | `dingtalk` | `actionCard` | |
//! | `wechatwork` | `{msgtype:"markdown", markdown:{content}}` | |
//! | `packagist` | `{repository:{url}}` | push events only |

use serde::Serialize;
use serde_json::{Value, json};

/// The body format of a hook.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookFormat {
    /// Gitea's JSON payload.
    Gitea,
    /// Slack incoming webhook.
    Slack,
    /// Discord webhook.
    Discord,
    /// Microsoft Teams (MessageCard).
    Msteams,
    /// Telegram bot `sendMessage`.
    Telegram,
    /// Matrix room message.
    Matrix,
    /// Feishu (Lark) bot.
    Feishu,
    /// DingTalk robot.
    Dingtalk,
    /// WeChat Work robot.
    Wechatwork,
    /// Packagist update hook.
    Packagist,
}

impl HookFormat {
    /// Every format.
    pub const ALL: [HookFormat; 10] = [
        Self::Gitea,
        Self::Slack,
        Self::Discord,
        Self::Msteams,
        Self::Telegram,
        Self::Matrix,
        Self::Feishu,
        Self::Dingtalk,
        Self::Wechatwork,
        Self::Packagist,
    ];

    /// The stable name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gitea => "gitea",
            Self::Slack => "slack",
            Self::Discord => "discord",
            Self::Msteams => "msteams",
            Self::Telegram => "telegram",
            Self::Matrix => "matrix",
            Self::Feishu => "feishu",
            Self::Dingtalk => "dingtalk",
            Self::Wechatwork => "wechatwork",
            Self::Packagist => "packagist",
        }
    }

    /// The format of a name (case-insensitive; `teams` and `gogs` are accepted as aliases).
    pub fn parse(text: &str) -> Option<Self> {
        let lower = text.trim().to_ascii_lowercase();
        match lower.as_str() {
            "teams" => Some(Self::Msteams),
            "gogs" => Some(Self::Gitea),
            _ => Self::ALL.into_iter().find(|f| f.as_str() == lower),
        }
    }

    /// Whether the receiver takes a body of this format for the event. Packagist only wants pushes.
    pub fn accepts(self, event: &str) -> bool {
        self != Self::Packagist || event == "push"
    }
}

/// What a body carries, independent of the receiver.
struct Summary {
    title: String,
    text: String,
    url: String,
    /// `0xRRGGBB`.
    color: u32,
    author: String,
    author_url: String,
    avatar: String,
    repo_url: String,
}

const GREEN: u32 = 0x1b_a8_41;
const RED: u32 = 0xc8_2a_2a;
const BLUE: u32 = 0x1f_6f_eb;
const ORANGE: u32 = 0xe6_7e_22;

fn str_at<'a>(value: &'a Value, path: &[&str]) -> &'a str {
    let mut cur = value;
    for key in path {
        match cur.get(key) {
            Some(next) => cur = next,
            None => return "",
        }
    }
    cur.as_str().unwrap_or("")
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("").trim()
}

fn short(text: &str, n: usize) -> &str {
    &text[..text.len().min(n)]
}

fn summarize(event: &str, body: &Value) -> Summary {
    let repo = str_at(body, &["repository", "full_name"]).to_owned();
    let repo_url = str_at(body, &["repository", "html_url"]).to_owned();
    let sender = if body.get("sender").is_some_and(Value::is_object) {
        "sender"
    } else {
        "pusher"
    };
    let author = {
        let login = str_at(body, &[sender, "login"]);
        if login.is_empty() {
            str_at(body, &[sender, "username"])
        } else {
            login
        }
    }
    .to_owned();
    let author_url = str_at(body, &[sender, "html_url"]).to_owned();
    let avatar = str_at(body, &[sender, "avatar_url"]).to_owned();
    let action = str_at(body, &["action"]);
    let mut s = Summary {
        title: String::new(),
        text: String::new(),
        url: repo_url.clone(),
        color: BLUE,
        author,
        author_url,
        avatar,
        repo_url,
    };
    match event {
        "push" => {
            let branch = str_at(body, &["ref"])
                .trim_start_matches("refs/heads/")
                .to_owned();
            let commits = body
                .get("commits")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let total = body
                .get("total_commits")
                .and_then(Value::as_u64)
                .unwrap_or(commits.len() as u64);
            s.title = format!(
                "[{repo}:{branch}] {total} new commit{}",
                if total == 1 { "" } else { "s" }
            );
            s.url = str_at(body, &["compare_url"]).to_owned();
            s.text = commits
                .iter()
                .map(|c| {
                    format!(
                        "[{}]({}) {} - {}",
                        short(str_at(c, &["id"]), 7),
                        str_at(c, &["url"]),
                        first_line(str_at(c, &["message"])),
                        str_at(c, &["author", "name"])
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
        }
        "create" | "delete" => {
            let kind = str_at(body, &["ref_type"]);
            let name = str_at(body, &["ref"]);
            s.title = format!(
                "[{repo}] {kind} {name} {}",
                if event == "create" { "created" } else { "deleted" }
            );
            s.color = if event == "create" { GREEN } else { RED };
        }
        "fork" => {
            s.title = format!("[{repo}] Repository forked");
            s.url = str_at(body, &["repository", "html_url"]).to_owned();
        }
        "repository" => {
            s.title = format!("[{repo}] Repository {action}");
        }
        "release" => {
            let tag = str_at(body, &["release", "tag_name"]);
            s.title = format!("[{repo}] Release {action}: {tag}");
            s.url = str_at(body, &["release", "html_url"]).to_owned();
            s.text = str_at(body, &["release", "body"]).to_owned();
            s.color = GREEN;
        }
        "wiki" => {
            s.title = format!("[{repo}] Wiki page {} {action}", str_at(body, &["page"]));
            s.url = str_at(body, &["repository", "html_url"]).to_owned();
        }
        "package" => {
            s.title = format!(
                "[{repo}] Package {action}: {} {}",
                str_at(body, &["package", "name"]),
                str_at(body, &["package", "version"])
            );
        }
        "status" => {
            let state = str_at(body, &["state"]);
            s.title = format!("[{repo}] Commit status {state}: {}", str_at(body, &["context"]));
            s.url = str_at(body, &["target_url"]).to_owned();
            s.text = str_at(body, &["description"]).to_owned();
            s.color = match state {
                "success" => GREEN,
                "failure" | "error" => RED,
                _ => ORANGE,
            };
        }
        e if e.starts_with("pull_request_review") => {
            let n = body
                .get("pull_request")
                .and_then(|p| p.get("number"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let kind = str_at(body, &["review", "type"]);
            s.title = format!(
                "[{repo}] Pull request review {kind}: #{n} {}",
                str_at(body, &["pull_request", "title"])
            );
            s.url = str_at(body, &["pull_request", "html_url"]).to_owned();
            s.text = str_at(body, &["review", "content"]).to_owned();
        }
        e if e.starts_with("pull_request") || e.starts_with("issue") => {
            let item = if body.get("pull_request").is_some_and(Value::is_object) {
                "pull_request"
            } else {
                "issue"
            };
            let obj = body.get(item).cloned().unwrap_or(Value::Null);
            let n = obj.get("number").and_then(Value::as_i64).unwrap_or(0);
            let noun = if item == "pull_request" {
                "Pull request"
            } else {
                "Issue"
            };
            let what = if e.ends_with("comment") {
                format!("{noun} comment {action}")
            } else {
                format!("{noun} {action}")
            };
            s.title = format!("[{repo}] {what}: #{n} {}", str_at(&obj, &["title"]));
            s.url = str_at(&obj, &["html_url"]).to_owned();
            s.text = if e.ends_with("comment") {
                str_at(body, &["comment", "body"]).to_owned()
            } else {
                str_at(&obj, &["body"]).to_owned()
            };
            if e.ends_with("comment") {
                let c = str_at(body, &["comment", "html_url"]);
                if !c.is_empty() {
                    s.url = c.to_owned();
                }
            }
            s.color = match action {
                "opened" | "reopened" => GREEN,
                "closed" => RED,
                _ => BLUE,
            };
            if body
                .get("pull_request")
                .and_then(|p| p.get("merged"))
                .and_then(Value::as_bool)
                == Some(true)
                && action == "closed"
            {
                s.title = format!("[{repo}] Pull request merged: #{n} {}", str_at(&obj, &["title"]));
                s.color = 0x80_44_c2;
            }
        }
        other => {
            s.title = format!("[{repo}] {other}");
        }
    }
    s
}

fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Markdown links `[text](url)` become HTML anchors; everything else is escaped.
fn md_to_html(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        if let Some(mid) = after.find("](")
            && let Some(close) = after[mid + 2..].find(')')
            && !after[..mid].contains('\n')
        {
            out.push_str(&html_escape(&rest[..open]));
            let label = &after[..mid];
            let href = &after[mid + 2..mid + 2 + close];
            out.push_str(&format!(
                "<a href=\"{}\">{}</a>",
                html_escape(href).replace('"', "&quot;"),
                html_escape(label)
            ));
            rest = &after[mid + 2 + close + 1..];
            continue;
        }
        out.push_str(&html_escape(&rest[..=open]));
        rest = after;
    }
    out.push_str(&html_escape(rest));
    out
}

fn plain(text: &str) -> String {
    // `[label](url)` -> `label (url)` for receivers without markup.
    let mut out = String::new();
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        if let Some(mid) = after.find("](")
            && let Some(close) = after[mid + 2..].find(')')
            && !after[..mid].contains('\n')
        {
            out.push_str(&rest[..open]);
            out.push_str(&format!(
                "{} ({})",
                &after[..mid],
                &after[mid + 2..mid + 2 + close]
            ));
            rest = &after[mid + 2 + close + 1..];
            continue;
        }
        out.push_str(&rest[..=open]);
        rest = after;
    }
    out.push_str(rest);
    out
}

/// The body for a format. `None`: the receiver takes no body for this event (see [`HookFormat::accepts`]).
pub fn render(format: HookFormat, event: &str, payload: &Value) -> Option<Value> {
    if !format.accepts(event) {
        return None;
    }
    if format == HookFormat::Gitea {
        return Some(payload.clone());
    }
    let s = summarize(event, payload);
    let full_text = |s: &Summary| {
        if s.text.is_empty() {
            s.title.clone()
        } else {
            format!("{}\n{}", s.title, s.text)
        }
    };
    Some(match format {
        HookFormat::Gitea => payload.clone(),
        HookFormat::Slack => json!({
            "text": s.title,
            "username": s.author,
            "icon_url": s.avatar,
            "attachments": [{
                "fallback": s.title,
                "color": format!("#{:06x}", s.color),
                "title": s.title,
                "title_link": s.url,
                "text": s.text,
            }],
        }),
        HookFormat::Discord => json!({
            "username": s.author,
            "avatar_url": s.avatar,
            "embeds": [{
                "title": s.title,
                "description": s.text,
                "url": s.url,
                "color": s.color,
                "author": { "name": s.author, "url": s.author_url, "icon_url": s.avatar },
            }],
        }),
        HookFormat::Msteams => json!({
            "@type": "MessageCard",
            "@context": "https://schema.org/extensions",
            "summary": s.title,
            "themeColor": format!("{:06x}", s.color),
            "title": s.title,
            "sections": [{
                "activityTitle": s.author,
                "activitySubtitle": s.repo_url,
                "activityImage": s.avatar,
                "text": s.text,
            }],
            "potentialAction": [{
                "@type": "OpenUri",
                "name": "View",
                "targets": [{ "os": "default", "uri": s.url }],
            }],
        }),
        HookFormat::Telegram => {
            let html = format!(
                "<a href=\"{}\">{}</a>{}",
                html_escape(&s.url).replace('"', "&quot;"),
                html_escape(&s.title),
                if s.text.is_empty() {
                    String::new()
                } else {
                    format!("\n{}", md_to_html(&s.text))
                }
            );
            json!({ "text": html, "parse_mode": "HTML", "disable_web_page_preview": true })
        }
        HookFormat::Matrix => json!({
            "msgtype": "m.notice",
            "body": plain(&full_text(&s)),
            "format": "org.matrix.custom.html",
            "formatted_body": format!(
                "<a href=\"{}\">{}</a>{}",
                html_escape(&s.url).replace('"', "&quot;"),
                html_escape(&s.title),
                if s.text.is_empty() { String::new() } else { format!("<br>{}", md_to_html(&s.text).replace('\n', "<br>")) }
            ),
        }),
        HookFormat::Feishu => json!({
            "msg_type": "text",
            "content": { "text": format!("{}\n{}", plain(&full_text(&s)), s.url) },
        }),
        HookFormat::Dingtalk => json!({
            "msgtype": "actionCard",
            "actionCard": {
                "text": format!("# {}\n\n{}", s.title, s.text),
                "title": s.title,
                "hideAvatar": "0",
                "btnOrientation": "0",
                "singleTitle": "View",
                "singleURL": s.url,
            },
        }),
        HookFormat::Wechatwork => json!({
            "msgtype": "markdown",
            "markdown": { "content": format!("**{}**\n{}\n[View]({})", s.title, s.text, s.url) },
        }),
        HookFormat::Packagist => json!({ "repository": { "url": s.repo_url } }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue() -> Value {
        json!({
            "action": "opened",
            "issue": { "number": 7, "title": "It breaks", "body": "Steps: [a](http://x/y) <b>", "html_url": "https://forge/o/r/issues/7" },
            "repository": { "full_name": "o/r", "html_url": "https://forge/o/r" },
            "sender": { "login": "alice", "html_url": "https://forge/alice", "avatar_url": "https://forge/a.png" },
        })
    }

    fn push() -> Value {
        json!({
            "ref": "refs/heads/main",
            "compare_url": "https://forge/o/r/compare/a...b",
            "total_commits": 1,
            "commits": [{ "id": "0123456789abcdef", "url": "https://forge/o/r/commit/0123", "message": "fix it\n\nmore", "author": { "name": "Al" } }],
            "repository": { "full_name": "o/r", "html_url": "https://forge/o/r" },
            "pusher": { "login": "alice" },
            "sender": { "login": "alice" },
        })
    }

    #[test]
    fn names_parse_and_aliases_work() {
        for f in HookFormat::ALL {
            assert_eq!(HookFormat::parse(f.as_str()), Some(f));
        }
        assert_eq!(HookFormat::parse("Teams"), Some(HookFormat::Msteams));
        assert_eq!(HookFormat::parse("irc"), None);
    }

    #[test]
    fn slack_shape() {
        let b = render(HookFormat::Slack, "issues", &issue()).unwrap();
        assert_eq!(b["attachments"][0]["title"], "[o/r] Issue opened: #7 It breaks");
        assert_eq!(b["attachments"][0]["title_link"], "https://forge/o/r/issues/7");
        assert_eq!(b["attachments"][0]["color"], "#1ba841");
        assert_eq!(b["username"], "alice");
    }

    #[test]
    fn discord_shape() {
        let b = render(HookFormat::Discord, "push", &push()).unwrap();
        let e = &b["embeds"][0];
        assert_eq!(e["title"], "[o/r:main] 1 new commit");
        assert!(
            e["description"]
                .as_str()
                .unwrap()
                .contains("[0123456](https://forge/o/r/commit/0123) fix it - Al")
        );
        assert!(e["color"].is_u64());
        assert_eq!(e["author"]["name"], "alice");
    }

    #[test]
    fn teams_shape() {
        let b = render(HookFormat::Msteams, "issues", &issue()).unwrap();
        assert_eq!(b["@type"], "MessageCard");
        assert_eq!(
            b["potentialAction"][0]["targets"][0]["uri"],
            "https://forge/o/r/issues/7"
        );
        assert_eq!(b["themeColor"], "1ba841");
    }

    #[test]
    fn telegram_escapes_html_and_links() {
        let b = render(HookFormat::Telegram, "issues", &issue()).unwrap();
        let t = b["text"].as_str().unwrap();
        assert_eq!(b["parse_mode"], "HTML");
        assert!(t.contains("<a href=\"https://forge/o/r/issues/7\">"));
        assert!(t.contains("<a href=\"http://x/y\">a</a>"));
        assert!(t.contains("&lt;b&gt;"), "{t}");
    }

    #[test]
    fn matrix_feishu_dingtalk_wechat_shapes() {
        let m = render(HookFormat::Matrix, "push", &push()).unwrap();
        assert_eq!(m["msgtype"], "m.notice");
        assert_eq!(m["format"], "org.matrix.custom.html");
        assert!(m["body"].as_str().unwrap().contains("o/r:main"));
        let f = render(HookFormat::Feishu, "push", &push()).unwrap();
        assert_eq!(f["msg_type"], "text");
        assert!(f["content"]["text"].as_str().unwrap().contains("compare/a...b"));
        let d = render(HookFormat::Dingtalk, "push", &push()).unwrap();
        assert_eq!(d["msgtype"], "actionCard");
        assert_eq!(d["actionCard"]["singleURL"], "https://forge/o/r/compare/a...b");
        let w = render(HookFormat::Wechatwork, "push", &push()).unwrap();
        assert_eq!(w["msgtype"], "markdown");
        assert!(
            w["markdown"]["content"]
                .as_str()
                .unwrap()
                .starts_with("**[o/r:main]")
        );
    }

    #[test]
    fn packagist_takes_pushes_only() {
        let b = render(HookFormat::Packagist, "push", &push()).unwrap();
        assert_eq!(b, json!({ "repository": { "url": "https://forge/o/r" } }));
        assert!(render(HookFormat::Packagist, "issues", &issue()).is_none());
    }

    #[test]
    fn gitea_is_the_payload_unchanged() {
        assert_eq!(render(HookFormat::Gitea, "push", &push()).unwrap(), push());
    }
}
