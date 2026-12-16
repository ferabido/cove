//! The language bar (E07.19) for the repository home: a stacked bar and a legend of the languages of the
//! default branch, from [`cove_core::languages::LanguageStats`] (which `Repository::languages` carries).
//!
//! The bar is an inline SVG: widths and colours are presentation attributes, which the content security
//! policy allows (inline `style` attributes it does not). Use it from a page template as
//! `{{ bar|safe }}` where `bar` is the string [`language_bar`] returned (empty when there is nothing to
//! show); the styles are in `css/code/code.css`, which the code pages load.

use askama::Template;
use cove_core::languages::LanguageStats;

use crate::i18n;

/// Languages with less than this share (in tenths of a percent) are grouped as "Other".
const MIN_PERMILLE: u64 = 10;
/// At most this many languages are named; the rest is "Other".
const MAX_NAMED: usize = 6;
/// The colour of "Other".
const OTHER_COLOR: &str = "ededed";

struct Segment {
    name: String,
    color: String,
    /// `12.3` (a comma in German).
    percent: String,
    /// The start and width on the 0..100 scale of the bar.
    x: String,
    width: String,
}

#[derive(Template)]
#[template(path = "partials/language_bar.html")]
struct Bar {
    summary: String,
    segments: Vec<Segment>,
}

/// A colour for an attribute: six hexadecimal digits, else the grey of "Other".
fn color(value: &str) -> String {
    if value.len() == 6 && value.bytes().all(|b| b.is_ascii_hexdigit()) {
        value.to_ascii_lowercase()
    } else {
        OTHER_COLOR.to_owned()
    }
}

fn number(value: f64) -> String {
    format!("{value:.1}")
}

fn localized(value: f64) -> String {
    let text = number(value);
    if i18n::lang() == "de" {
        text.replace('.', ",")
    } else {
        text
    }
}

/// The bar and legend for the statistics of a repository, as HTML to put into a page with `|safe`; empty
/// when the statistics are missing or count nothing.
pub(crate) fn language_bar(stats: Option<&LanguageStats>) -> String {
    let Some(stats) = stats else {
        return String::new();
    };
    let total = stats.total_bytes();
    if total == 0 {
        return String::new();
    }
    let mut shown: Vec<(String, String, u64)> = Vec::new();
    let mut other = 0u64;
    for (i, language) in stats.languages.iter().enumerate() {
        if i < MAX_NAMED && language.bytes * 1000 / total >= MIN_PERMILLE {
            shown.push((language.name.clone(), color(&language.color), language.bytes));
        } else {
            other += language.bytes;
        }
    }
    if other > 0 {
        shown.push((
            i18n::t("code.languages_other").into_owned(),
            OTHER_COLOR.to_owned(),
            other,
        ));
    }
    let mut x = 0.0;
    let mut segments = Vec::with_capacity(shown.len());
    for (name, color, bytes) in shown {
        let share = bytes as f64 * 100.0 / total as f64;
        segments.push(Segment {
            name,
            color,
            percent: localized(stats.percent(bytes).clamp(0.0, 100.0)),
            x: number(x),
            width: number(share),
        });
        x += share;
    }
    let list = segments
        .iter()
        .map(|s| format!("{} {}%", s.name, s.percent))
        .collect::<Vec<_>>()
        .join(", ");
    let bar = Bar {
        summary: i18n::tf("code.languages_summary", "list", &list),
        segments,
    };
    bar.render().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use cove_core::languages::{LanguageShare, LanguageStats};

    use super::*;

    fn share(name: &str, color: &str, bytes: u64) -> LanguageShare {
        LanguageShare {
            name: name.into(),
            color: color.into(),
            bytes,
            files: 1,
        }
    }

    fn stats(languages: Vec<LanguageShare>) -> LanguageStats {
        LanguageStats {
            commit: "c".into(),
            branch: "main".into(),
            computed_at: 0,
            truncated: false,
            languages,
        }
    }

    #[test]
    fn nothing_to_show_is_empty() {
        assert_eq!(language_bar(None), "");
        assert_eq!(language_bar(Some(&stats(Vec::new()))), "");
    }

    #[test]
    fn small_shares_are_grouped_and_values_are_escaped() {
        let html = language_bar(Some(&stats(vec![
            share("Rust", "dea584", 900),
            share("<b>X</b>", "zzzzzz", 99),
            share("Tiny", "000000", 1),
        ])));
        assert!(html.contains("Rust") && html.contains("90.0%"), "{html}");
        assert!(!html.contains("<b>X"), "{html}");
        // The bad colour falls back to grey, the tiny share joins "Other".
        assert!(html.contains("fill=\"#ededed\""), "{html}");
        assert!(html.contains("Other"), "{html}");
        assert!(!html.contains("Tiny"), "{html}");
    }
}
