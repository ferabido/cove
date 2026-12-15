//! The templates of notification mails (E13.4), English and German, text and HTML.

use super::Language;
use super::notify::{NotificationMail, NotifyEvent};
use super::render::{Doc, Prepared, Site, footer};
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

pub(super) fn render(site: &Site, language: Language, n: &NotificationMail) -> Prepared {
    let de = language == Language::De;
    let t = |en: String, de_text: String| if de { de_text } else { en };
    let thing = if n.pull_request {
        t("pull request".to_owned(), "Pull Request".to_owned())
    } else {
        t("issue".to_owned(), "Issue".to_owned())
    };
    let who = if n.actor.is_empty() {
        t("Someone".to_owned(), "Jemand".to_owned())
    } else {
        n.actor.clone()
    };
    let number = n.number;
    let heading = match n.event {
        NotifyEvent::Opened => t(
            format!("{who} opened {thing} #{number}"),
            format!("{who} hat {thing} #{number} er\u{f6}ffnet"),
        ),
        NotifyEvent::Commented => t(
            format!("{who} commented on {thing} #{number}"),
            format!("{who} hat {thing} #{number} kommentiert"),
        ),
        NotifyEvent::Mentioned => t(
            format!("{who} mentioned you in {thing} #{number}"),
            format!("{who} hat Sie in {thing} #{number} erw\u{e4}hnt"),
        ),
        NotifyEvent::Assigned => t(
            format!("{who} assigned {thing} #{number} to you"),
            format!("{who} hat Ihnen {thing} #{number} zugewiesen"),
        ),
        NotifyEvent::Closed => t(
            format!("{who} closed {thing} #{number}"),
            format!("{who} hat {thing} #{number} geschlossen"),
        ),
        NotifyEvent::Reopened => t(
            format!("{who} reopened {thing} #{number}"),
            format!("{who} hat {thing} #{number} wieder ge\u{f6}ffnet"),
        ),
        NotifyEvent::ReviewApproved => t(
            format!("{who} approved {thing} #{number}"),
            format!("{who} hat {thing} #{number} freigegeben"),
        ),
        NotifyEvent::ReviewChangesRequested => t(
            format!("{who} requested changes on {thing} #{number}"),
            format!("{who} hat \u{c4}nderungen an {thing} #{number} angefordert"),
        ),
        NotifyEvent::ReviewCommented => t(
            format!("{who} reviewed {thing} #{number}"),
            format!("{who} hat {thing} #{number} begutachtet"),
        ),
        NotifyEvent::Merged => t(
            format!("{who} merged {thing} #{number}"),
            format!("{who} hat {thing} #{number} zusammengef\u{fc}hrt"),
        ),
    };
    let why = match n.reason {
        Reason::Mentioned => t(
            "You receive this because you were mentioned.".to_owned(),
            "Sie erhalten dies, weil Sie erw\u{e4}hnt wurden.".to_owned(),
        ),
        Reason::Assigned => t(
            "You receive this because you were assigned.".to_owned(),
            "Sie erhalten dies, weil Ihnen die Aufgabe zugewiesen wurde.".to_owned(),
        ),
        Reason::Subscribed => t(
            "You receive this because you take part in this conversation.".to_owned(),
            "Sie erhalten dies, weil Sie an dieser Unterhaltung teilnehmen.".to_owned(),
        ),
        Reason::Watching => t(
            "You receive this because you watch this repository.".to_owned(),
            "Sie erhalten dies, weil Sie dieses Repository beobachten.".to_owned(),
        ),
    };
    let mut footer_lines = vec![
        why,
        t(
            format!("Unsubscribe from this conversation: {}", n.unsubscribe_url),
            format!("Diese Unterhaltung abbestellen: {}", n.unsubscribe_url),
        ),
        t(
            format!("Choose which notifications are mailed: {}", n.preferences_url),
            format!(
                "Festlegen, welche Benachrichtigungen per E-Mail kommen: {}",
                n.preferences_url
            ),
        ),
    ];
    footer_lines.extend(footer(site, language));
    let doc = Doc {
        heading,
        paragraphs: vec![format!("{} \u{b7} {}", n.repository, n.title)],
        quote: n.excerpt.clone(),
        button: Some((
            t(
                "View it on the forge".to_owned(),
                "In der Forge ansehen".to_owned(),
            ),
            n.url.clone(),
        )),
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
        html: doc.html(language),
        message_id: Some(message_id),
        in_reply_to: (!opened).then(|| root.clone()),
        references: if opened { Vec::new() } else { vec![root] },
        list_unsubscribe: Some(n.unsubscribe_url.clone()),
        one_click: true,
        auto_submitted: true,
    }
}
