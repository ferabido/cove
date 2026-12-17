//! The templates of notification mails (E13.4), in the recipient's language and form of address, text and HTML.

use super::notify::{NotificationMail, NotifyEvent};
use super::render::{Doc, Prepared, Site, Texts, footer};
use crate::notifications::Reason;

/// The host part of the instance URL, for the right-hand side of message ids.
fn id_host(base_url: &str) -> String {
    let rest = base_url.split_once("://").map_or(base_url, |(_, rest)| rest);
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
    // No port (a colon is no part of an id's domain); an IPv6 literal keeps its digits.
    let host = match host.strip_prefix('[') {
        Some(literal) => literal.split(']').next().unwrap_or(""),
        None => host.split(':').next().unwrap_or(""),
    };
    let clean: String = host
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    if clean.is_empty() {
        "localhost".to_owned()
    } else {
        clean
    }
}

/// The `Message-ID` that opens a thread; later mails of the thread refer to it.
fn root_id(site: &Site, thread: i64) -> String {
    format!("<cove-t{thread}@{}>", id_host(&site.base_url))
}

pub(super) fn render(site: &Site, texts: &Texts, n: &NotificationMail) -> Prepared {
    let thing = texts.get(if n.pull_request {
        "notify.thing_pull_request"
    } else {
        "notify.thing_issue"
    });
    let who = if n.actor.is_empty() {
        texts.get("notify.someone")
    } else {
        n.actor.clone()
    };
    let number = n.number.to_string();
    let event = match n.event {
        NotifyEvent::Opened => "opened",
        NotifyEvent::Commented => "commented",
        NotifyEvent::Mentioned => "mentioned",
        NotifyEvent::Assigned => "assigned",
        NotifyEvent::Closed => "closed",
        NotifyEvent::Reopened => "reopened",
        NotifyEvent::ReviewApproved => "review_approved",
        NotifyEvent::ReviewChangesRequested => "review_changes_requested",
        NotifyEvent::ReviewCommented => "review_commented",
        NotifyEvent::Merged => "merged",
    };
    let heading = texts.format(
        &format!("notify.heading.{event}"),
        &[("who", &who), ("thing", &thing), ("number", &number)],
    );
    let why = texts.get(match n.reason {
        Reason::Mentioned => "notify.reason.mentioned",
        Reason::Assigned => "notify.reason.assigned",
        Reason::Subscribed => "notify.reason.subscribed",
        Reason::Watching => "notify.reason.watching",
    });
    let mut footer_lines = vec![
        why,
        texts.format("notify.unsubscribe", &[("url", &n.unsubscribe_url)]),
        texts.format("notify.preferences", &[("url", &n.preferences_url)]),
    ];
    footer_lines.extend(footer(site, texts));
    let doc = Doc {
        heading,
        paragraphs: vec![format!("{} \u{b7} {}", n.repository, n.title)],
        quote: n.excerpt.clone(),
        button: Some((texts.get("notify.view"), n.url.clone())),
        footer: footer_lines,
    };

    let root = root_id(site, n.thread);
    let opened = n.event == NotifyEvent::Opened;
    let message_id = if opened {
        root.clone()
    } else {
        format!("<cove-t{}-{}@{}>", n.thread, n.event_key, id_host(&site.base_url))
    };
    let subject = format!(
        "{}[{}] {} (#{})",
        if opened { "" } else { "Re: " },
        n.repository,
        n.title.replace(['\r', '\n'], " "),
        n.number
    );
    Prepared {
        to: String::new(),
        subject,
        text: doc.text(),
        html: doc.html(texts.language()),
        message_id: Some(message_id),
        in_reply_to: (!opened).then(|| root.clone()),
        references: if opened { Vec::new() } else { vec![root] },
        list_unsubscribe: Some(n.unsubscribe_url.clone()),
        one_click: true,
        auto_submitted: true,
        reply_to: n.reply_to.clone(),
    }
}
