//! The XML of a feed: Atom (RFC 4287) and RSS 2.0. Every text is escaped; characters XML 1.0 forbids are
//! dropped.

use cove_store::Timestamp;

use super::Feed;

/// Escapes text for element content and attribute values, dropping characters XML 1.0 cannot hold.
pub(super) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(c),
            c if (c as u32) < 0x20 || c == '\u{FFFE}' || c == '\u{FFFF}' => {}
            c => out.push(c),
        }
    }
    out
}

/// RFC 822 time (`Thu, 17 Dec 2026 12:00:00 +0000`) of a timestamp, for RSS.
pub(super) fn rfc822(at: Timestamp) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let seconds = at.as_unix_millis().div_euclid(1000);
    let days = seconds.div_euclid(86_400);
    let rest = seconds.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{}, {day:02} {} {year} {:02}:{:02}:{:02} +0000",
        DAYS[days.rem_euclid(7) as usize],
        MONTHS[(month - 1) as usize],
        rest / 3600,
        rest % 3600 / 60,
        rest % 60,
    )
}

/// The feed as an Atom document.
pub fn render_atom(feed: &Feed) -> String {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    out.push_str("<feed xmlns=\"http://www.w3.org/2005/Atom\">\n");
    out.push_str(&format!("<title>{}</title>\n", escape(&feed.title)));
    out.push_str(&format!("<subtitle>{}</subtitle>\n", escape(&feed.subtitle)));
    out.push_str(&format!("<id>{}</id>\n", escape(&feed.id)));
    out.push_str(&format!("<updated>{}</updated>\n", feed.updated));
    out.push_str(&format!(
        "<link rel=\"alternate\" type=\"text/html\" href=\"{}\"/>\n",
        escape(&feed.link)
    ));
    out.push_str(&format!(
        "<link rel=\"self\" type=\"application/atom+xml\" href=\"{}\"/>\n",
        escape(&feed.self_link)
    ));
    for e in &feed.entries {
        out.push_str("<entry>\n");
        out.push_str(&format!("<title>{}</title>\n", escape(&e.title)));
        out.push_str(&format!("<id>{}</id>\n", escape(&e.id)));
        out.push_str(&format!(
            "<link rel=\"alternate\" type=\"text/html\" href=\"{}\"/>\n",
            escape(&e.link)
        ));
        out.push_str(&format!("<updated>{}</updated>\n", e.updated));
        let author = e.author.as_deref().unwrap_or("unknown");
        out.push_str(&format!("<author><name>{}</name></author>\n", escape(author)));
        if !e.summary.is_empty() {
            out.push_str(&format!(
                "<summary type=\"text\">{}</summary>\n",
                escape(&e.summary)
            ));
        }
        out.push_str("</entry>\n");
    }
    out.push_str("</feed>\n");
    out
}

/// The feed as an RSS 2.0 document.
pub fn render_rss(feed: &Feed) -> String {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    out.push_str("<rss version=\"2.0\" xmlns:atom=\"http://www.w3.org/2005/Atom\">\n<channel>\n");
    out.push_str(&format!("<title>{}</title>\n", escape(&feed.title)));
    out.push_str(&format!("<link>{}</link>\n", escape(&feed.link)));
    out.push_str(&format!(
        "<description>{}</description>\n",
        escape(&feed.subtitle)
    ));
    out.push_str(&format!(
        "<lastBuildDate>{}</lastBuildDate>\n",
        rfc822(feed.updated)
    ));
    let self_rss = feed.self_link.trim_end_matches(".atom").to_owned() + ".rss";
    out.push_str(&format!(
        "<atom:link rel=\"self\" type=\"application/rss+xml\" href=\"{}\"/>\n",
        escape(&self_rss)
    ));
    for e in &feed.entries {
        out.push_str("<item>\n");
        out.push_str(&format!("<title>{}</title>\n", escape(&e.title)));
        out.push_str(&format!("<link>{}</link>\n", escape(&e.link)));
        out.push_str(&format!("<guid isPermaLink=\"false\">{}</guid>\n", escape(&e.id)));
        out.push_str(&format!("<pubDate>{}</pubDate>\n", rfc822(e.updated)));
        if let Some(author) = &e.author {
            out.push_str(&format!(
                "<dc:creator xmlns:dc=\"http://purl.org/dc/elements/1.1/\">{}</dc:creator>\n",
                escape(author)
            ));
        }
        if !e.summary.is_empty() {
            out.push_str(&format!("<description>{}</description>\n", escape(&e.summary)));
        }
        out.push_str("</item>\n");
    }
    out.push_str("</channel>\n</rss>\n");
    out
}
