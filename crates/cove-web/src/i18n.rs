//! Internationalization (E08.3): message catalogues in English and German, compiled into the binary, the
//! locale of the request, plural rules, date and relative-time formatting and the texts of service errors.
//!
//! Catalogues are `locales/<code>.toml`: dotted keys (nested tables flatten), `{name}` placeholders, plural
//! messages as a table with `one` and `other`. A test checks that both catalogues have the same keys and
//! that every key a template or source file uses exists.
//!
//! **Templates** call the helpers by path, no field is needed: the locale of the request is task-local,
//! set by `layer` around the whole request.
//!
//! ```text
//! {{ crate::i18n::t("layout.skip") }}                        plain text
//! {{ crate::i18n::tf("sample.hello", "name", name) }}        one placeholder   (tf2: two)
//! {{ crate::i18n::tn("sample.items", count) }}               plural, `{n}` is the count
//! {{ crate::i18n::date(ts) }} / datetime(ts) / ago(ts)       unix seconds
//! <html lang="{{ crate::i18n::lang() }}">
//! ```
//!
//! The locale comes from the cookie [`LANG_COOKIE`] (`en` or `de`), else `Accept-Language`, else English.
//! A signed-in user's own language setting (E04.7) comes first: `crate::prefs` runs behind the session
//! layer and puts it in front (it also sets the cookie when the setting is saved, for the pages outside
//! the session).

use std::borrow::{Borrow, Cow};
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::middleware::Next;
use axum::response::Response;

/// Name of the cookie that picks the language (`en` or `de`).
pub const LANG_COOKIE: &str = "cove_lang";

/// A language of the web UI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Locale {
    /// English (the default).
    #[default]
    En,
    /// German.
    De,
}

tokio::task_local! {
    static CURRENT: Locale;
}

impl Locale {
    /// All locales.
    pub const ALL: [Locale; 2] = [Locale::En, Locale::De];

    /// The language code: `en`, `de`.
    pub fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::De => "de",
        }
    }

    /// The locale of a language tag (`de`, `de-DE`, `EN`), if it is a supported one.
    pub fn from_tag(tag: &str) -> Option<Locale> {
        match tag.trim().split(['-', '_']).next()?.to_ascii_lowercase().as_str() {
            "en" => Some(Self::En),
            "de" => Some(Self::De),
            _ => None,
        }
    }

    /// The locale of a request: the cookie, then the most preferred supported language of
    /// `Accept-Language`, then English.
    pub fn for_request(headers: &HeaderMap) -> Locale {
        if let Some(locale) = cookie(headers, LANG_COOKIE).and_then(Locale::from_tag) {
            return locale;
        }
        let Some(accept) = headers.get(header::ACCEPT_LANGUAGE).and_then(|v| v.to_str().ok()) else {
            return Locale::En;
        };
        let mut best: Option<(f32, Locale)> = None;
        for item in accept.split(',') {
            let mut pieces = item.split(';');
            let Some(locale) = pieces.next().and_then(Locale::from_tag) else {
                continue;
            };
            let quality = pieces
                .find_map(|p| p.trim().strip_prefix("q="))
                .and_then(|q| q.trim().parse::<f32>().ok())
                .unwrap_or(1.0);
            if quality > 0.0 && best.is_none_or(|(q, _)| quality > q) {
                best = Some((quality, locale));
            }
        }
        best.map_or(Locale::En, |(_, locale)| locale)
    }

    /// The plural category of `n`: `one` or `other` (the rule of English and German).
    pub fn plural(self, n: i64) -> &'static str {
        if n == 1 { "one" } else { "other" }
    }

    /// The message of `key`, `[key]` when there is none (and a warning in the log).
    pub fn t(self, key: &str) -> Cow<'static, str> {
        match catalogue(self).get(key) {
            Some(text) => Cow::Borrowed(text.as_str()),
            None => {
                tracing::warn!(key, locale = self.code(), "missing message");
                Cow::Owned(format!("[{key}]"))
            }
        }
    }

    /// The message of `key` with its `{placeholders}` replaced.
    pub fn format(self, key: &str, args: &[(&str, &str)]) -> String {
        let mut text = self.t(key).into_owned();
        for (name, value) in args {
            text = text.replace(&format!("{{{name}}}"), value);
        }
        text
    }

    /// The plural message `key.one` / `key.other` for `n`, with `{n}` replaced.
    pub fn tn(self, key: &str, n: i64) -> String {
        self.format(&format!("{key}.{}", self.plural(n)), &[("n", &n.to_string())])
    }

    /// A date such as `Dec 13, 2026` or `13. Dez. 2026` for unix seconds (UTC).
    pub fn date(self, ts: i64) -> String {
        let (year, month, day) = civil(ts.div_euclid(86_400));
        self.format(
            "format.date",
            &[
                ("year", &year.to_string()),
                ("month", &self.t(&format!("month.{month}"))),
                ("day", &day.to_string()),
            ],
        )
    }

    /// A time of day such as `14:05 UTC`.
    pub fn time(self, ts: i64) -> String {
        let secs = ts.rem_euclid(86_400);
        self.format(
            "format.time",
            &[
                ("hour", &format!("{:02}", secs / 3600)),
                ("minute", &format!("{:02}", secs % 3600 / 60)),
            ],
        )
    }

    /// Date and time.
    pub fn datetime(self, ts: i64) -> String {
        self.format(
            "format.datetime",
            &[("date", &self.date(ts)), ("time", &self.time(ts))],
        )
    }

    /// `ts` relative to `now` (both unix seconds): `3 minutes ago`, `in 2 days`, `just now`.
    pub fn relative(self, ts: i64, now: i64) -> String {
        const UNITS: [(&str, i64); 5] = [
            ("year", 365 * 86_400),
            ("month", 30 * 86_400),
            ("day", 86_400),
            ("hour", 3600),
            ("minute", 60),
        ];
        let diff = now - ts;
        let size = diff.abs();
        if size < 10 {
            return self.t("relative.now").into_owned();
        }
        let (unit, span) = UNITS
            .iter()
            .copied()
            .find(|(_, span)| size >= *span)
            .unwrap_or(("second", 1));
        let n = size / span;
        let direction = if diff > 0 { "past" } else { "future" };
        self.format(
            &format!("relative.{direction}.{unit}.{}", self.plural(n)),
            &[("n", &n.to_string())],
        )
    }
}

/// Year, month (1-12) and day of the day number `days` since 1970-01-01 (proleptic Gregorian).
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            (key.trim() == name).then_some(value.trim())
        })
}

const EN_SOURCE: &str = include_str!("../locales/en.toml");
const DE_SOURCE: &str = include_str!("../locales/de.toml");

/// The source of the catalogue of `locale`.
pub fn catalogue_source(locale: Locale) -> &'static str {
    match locale {
        Locale::En => EN_SOURCE,
        Locale::De => DE_SOURCE,
    }
}

/// The flat catalogue of `locale`: dotted key to text. Panics on a malformed catalogue (a test covers it).
pub fn catalogue(locale: Locale) -> &'static HashMap<String, String> {
    static EN: OnceLock<HashMap<String, String>> = OnceLock::new();
    static DE: OnceLock<HashMap<String, String>> = OnceLock::new();
    let cell = match locale {
        Locale::En => &EN,
        Locale::De => &DE,
    };
    cell.get_or_init(|| {
        parse(catalogue_source(locale))
            .unwrap_or_else(|e| panic!("the {} catalogue is malformed: {e}", locale.code()))
    })
}

/// Parses a catalogue source into dotted keys.
pub fn parse(source: &str) -> Result<HashMap<String, String>, String> {
    fn walk(prefix: &str, table: &toml::Table, out: &mut HashMap<String, String>) -> Result<(), String> {
        for (key, value) in table {
            let path = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            match value {
                toml::Value::String(text) => {
                    out.insert(path, text.clone());
                }
                toml::Value::Table(inner) => walk(&path, inner, out)?,
                _ => return Err(format!("{path}: only strings and tables")),
            }
        }
        Ok(())
    }
    let table: toml::Table = source.parse().map_err(|e: toml::de::Error| e.to_string())?;
    let mut out = HashMap::new();
    walk("", &table, &mut out)?;
    Ok(out)
}

/// Runs `f` with `locale` as the current locale (for rendering outside a request, and in tests).
pub fn in_locale<R>(locale: Locale, f: impl FnOnce() -> R) -> R {
    CURRENT.sync_scope(locale, f)
}

/// Runs `future` with `locale` as the current locale, inside a request that has one already (the user's
/// own language setting overrides the browser's).
pub(crate) async fn with_locale<F: std::future::Future>(locale: Locale, future: F) -> F::Output {
    CURRENT.scope(locale, future).await
}

/// The locale of the current request (English outside a request).
pub fn current() -> Locale {
    CURRENT.try_with(|l| *l).unwrap_or_default()
}

/// The language code of the current request, for `<html lang>`.
pub fn lang() -> &'static str {
    current().code()
}

/// The message of `key` in the current locale.
pub fn t(key: &str) -> Cow<'static, str> {
    current().t(key)
}

/// Whether the catalogue of the current locale has a message for `key`.
pub fn has(key: &str) -> bool {
    catalogue(current()).contains_key(key)
}

/// The message with one placeholder replaced.
pub fn tf(key: &str, name: &str, value: &str) -> String {
    current().format(key, &[(name, value)])
}

/// The message with two placeholders replaced.
pub fn tf2(key: &str, name1: &str, value1: &str, name2: &str, value2: &str) -> String {
    current().format(key, &[(name1, value1), (name2, value2)])
}

/// The plural message for `n`.
pub fn tn(key: &str, n: impl Borrow<i64>) -> String {
    current().tn(key, *n.borrow())
}

/// A date (unix seconds).
pub fn date(ts: impl Borrow<i64>) -> String {
    current().date(*ts.borrow())
}

/// A date and time (unix seconds).
pub fn datetime(ts: impl Borrow<i64>) -> String {
    current().datetime(*ts.borrow())
}

/// A time relative to now (unix seconds).
pub fn ago(ts: impl Borrow<i64>) -> String {
    current().relative(*ts.borrow(), now())
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// The text of a service error code: `error.code.<code>` for field and conflict codes of
/// `cove_core::error::codes`, `error.<code>` for the error kinds (`not_found`, `forbidden`, ...), a generic
/// text for anything else.
pub fn error_text(locale: Locale, code: &str) -> String {
    for key in [format!("error.{code}"), format!("error.code.{code}")] {
        if let Some(text) = catalogue(locale).get(&key) {
            return text.clone();
        }
    }
    locale.t("error.unknown").into_owned()
}

/// The text of a service error, for a page or a message; `Conflict` and `Invalid` say what is wrong.
pub fn error_message(locale: Locale, error: &cove_core::Error) -> String {
    match error {
        cove_core::Error::Conflict { code } => error_text(locale, code),
        cove_core::Error::Invalid { fields } if fields.len() == 1 => {
            format!("{}: {}", fields[0].field, error_text(locale, fields[0].code))
        }
        other => error_text(locale, other.code()),
    }
}

/// Middleware: sets the locale of the request for the handlers and templates below and marks the response
/// with `Content-Language` and `Vary`.
pub(crate) async fn layer(request: Request, next: Next) -> Response {
    let locale = Locale::for_request(request.headers());
    let mut response = CURRENT.scope(locale, next.run(request)).await;
    let h = response.headers_mut();
    h.insert(header::CONTENT_LANGUAGE, HeaderValue::from_static(locale.code()));
    h.append(header::VARY, HeaderValue::from_static("accept-language, cookie"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::Path;

    fn keys(locale: Locale) -> BTreeSet<String> {
        catalogue(locale).keys().cloned().collect()
    }

    #[test]
    fn both_catalogues_have_the_same_keys_and_placeholders() {
        let (en, de) = (catalogue(Locale::En), catalogue(Locale::De));
        assert_eq!(keys(Locale::En), keys(Locale::De));
        let placeholders = |text: &str| {
            let mut found: Vec<String> = text
                .split('{')
                .skip(1)
                .filter_map(|rest| rest.split_once('}').map(|(name, _)| name.to_owned()))
                .collect();
            found.sort();
            found
        };
        for (key, text) in en {
            assert_eq!(placeholders(text), placeholders(&de[key]), "{key}");
            assert!(!text.is_empty() && !de[key].is_empty(), "{key} is empty");
        }
        // Plural messages come in pairs.
        for key in en.keys() {
            if let Some(base) = key.strip_suffix(".one") {
                assert!(en.contains_key(&format!("{base}.other")), "{base}");
            }
        }
    }

    /// The first string literal after each `marker` in `source`.
    fn literals(source: &str, marker: &str) -> Vec<String> {
        source
            .match_indices(marker)
            .filter_map(|(at, _)| {
                let rest = &source[at + marker.len()..];
                let rest = rest.strip_prefix('"')?;
                Some(rest[..rest.find('"')?].to_owned())
            })
            .collect()
    }

    /// The sources under `dir` with extension `ext`, except this file (its tests and docs hold samples).
    fn files(dir: &Path, ext: &str, out: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                files(&path, ext, out);
            } else if path.extension().is_some_and(|e| e == ext) && !path.ends_with("i18n.rs") {
                out.push(fs::read_to_string(&path).unwrap());
            }
        }
    }

    #[test]
    fn every_key_used_in_templates_and_sources_exists() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut sources = Vec::new();
        files(&root.join("templates"), "html", &mut sources);
        files(&root.join("src"), "rs", &mut sources);
        let (en, mut used) = (catalogue(Locale::En), 0);
        for source in &sources {
            for (marker, plural) in [
                ("i18n::t(", false),
                ("i18n::tf(", false),
                ("i18n::tf2(", false),
                ("i18n::tn(", true),
                ("l.t(", false),
            ] {
                for key in literals(source, marker) {
                    used += 1;
                    if plural {
                        assert!(en.contains_key(&format!("{key}.one")), "{key}.one");
                        assert!(en.contains_key(&format!("{key}.other")), "{key}.other");
                    } else {
                        assert!(en.contains_key(&key), "{key}");
                    }
                }
            }
        }
        assert!(used > 3, "the scan finds the template calls ({used})");
    }

    #[test]
    fn every_service_error_code_has_a_text() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let source = fs::read_to_string(root.join("../cove-core/src/error.rs")).unwrap();
        // `pub const NAME: &str = "code";` has the code after the equals sign.
        let codes: Vec<String> = source
            .lines()
            .filter(|l| l.trim_start().starts_with("pub const ") && l.contains(": &str = \""))
            .filter_map(|l| l.split('"').nth(1).map(str::to_owned))
            .collect();
        assert!(codes.len() >= 20, "{codes:?}");
        for locale in Locale::ALL {
            for code in &codes {
                assert!(
                    catalogue(locale).contains_key(&format!("error.code.{code}")),
                    "error.code.{code} ({})",
                    locale.code()
                );
            }
            for kind in [
                "not_found",
                "forbidden",
                "unauthenticated",
                "conflict",
                "invalid",
                "deadline_exceeded",
                "rate_limited",
                "internal",
            ] {
                assert!(catalogue(locale).contains_key(&format!("error.{kind}")), "{kind}");
            }
        }
    }

    #[test]
    fn locale_follows_cookie_then_accept_language() {
        let mut h = HeaderMap::new();
        assert_eq!(Locale::for_request(&h), Locale::En);
        h.insert(header::ACCEPT_LANGUAGE, "fr,de;q=0.7,en;q=0.3".parse().unwrap());
        assert_eq!(Locale::for_request(&h), Locale::De);
        h.insert(header::ACCEPT_LANGUAGE, "de;q=0,en;q=0.1".parse().unwrap());
        assert_eq!(Locale::for_request(&h), Locale::En);
        h.insert(header::COOKIE, "a=b; cove_lang=de".parse().unwrap());
        assert_eq!(Locale::for_request(&h), Locale::De);
    }

    #[test]
    fn plurals_dates_and_relative_times() {
        assert_eq!(Locale::En.tn("sample.items", 1), "1 item");
        assert_eq!(Locale::En.tn("sample.items", 0), "0 items");
        assert_eq!(Locale::De.tn("sample.items", 1), "1 Eintrag");
        assert_eq!(Locale::De.tn("sample.items", 5), "5 Einträge");
        // 2026-12-13 14:05:09 UTC
        let ts = 1_797_170_709;
        assert_eq!(Locale::En.date(ts), "Dec 13, 2026");
        assert_eq!(Locale::De.date(ts), "13. Dez. 2026");
        assert_eq!(Locale::En.datetime(ts), "Dec 13, 2026, 14:05 UTC");
        assert_eq!(Locale::En.date(0), "Jan 1, 1970");
        assert_eq!(Locale::En.date(-86_400), "Dec 31, 1969");
        assert_eq!(Locale::En.date(951_782_400), "Feb 29, 2000");
        assert_eq!(Locale::En.relative(ts, ts + 3), "just now");
        assert_eq!(Locale::En.relative(ts, ts + 180), "3 minutes ago");
        assert_eq!(Locale::En.relative(ts, ts + 3600), "1 hour ago");
        assert_eq!(Locale::De.relative(ts, ts + 2 * 86_400), "vor 2 Tagen");
        assert_eq!(Locale::En.relative(ts + 7200, ts), "in 2 hours");
        assert_eq!(Locale::De.relative(ts, ts + 40), "vor 40 Sekunden");
    }

    #[test]
    fn errors_map_to_texts() {
        use cove_core::codes;
        let e = cove_core::Error::conflict(codes::NAME_TAKEN);
        assert_eq!(error_message(Locale::En, &e), "This name is taken.");
        assert_eq!(error_message(Locale::De, &e), "Dieser Name ist vergeben.");
        let e = cove_core::Error::invalid("name", codes::TOO_LONG);
        assert_eq!(error_message(Locale::En, &e), "name: The value is too long.");
        assert_eq!(
            error_message(Locale::De, &cove_core::Error::Forbidden),
            "Das dürfen Sie nicht."
        );
        assert_eq!(
            error_text(Locale::En, "no_such_code"),
            "An unknown error occurred."
        );
    }
}
