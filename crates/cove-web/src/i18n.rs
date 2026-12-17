//! Internationalization (E08.3, E08.11): message catalogues in English and German, compiled into the binary,
//! the locale of the request, plural rules, date and relative-time formatting and the texts of service errors.
//!
//! Catalogues are `locales/<lang>.toml` (the texts of a language) and `locales/<lang>.<form>.toml` (one form of
//! address of that language: `de.formal.toml` for Sie, `de.informal.toml` for du): dotted keys (nested tables
//! flatten), `{name}` placeholders, plural messages as a table with `one` and `other`. A form is a variant of
//! its language: the base file holds the texts that do not address the reader, each form file the texts that do,
//! with the same keys in every form (see `cove_core::text`). The build script (`build.rs`) finds the files, so a
//! new language or a new form is a new file. Tests check that every language and form has the same keys, that
//! every key a template or source file uses exists and that the informal form has no `Sie` and the formal one no
//! `du`.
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
//! The language comes from the cookie [`LANG_COOKIE`] (`en` or `de`), else `Accept-Language`, else English.
//! A signed-in user's own language setting (E04.7) comes first: `crate::prefs` runs behind the session
//! layer and puts it in front (it also sets the cookie when the setting is saved, for the pages outside
//! the session). The form of address of a language that has forms is the signed-in user's own choice
//! (`german_address`), else the instance's (`ui.german_address`), else the default of the catalogue
//! (`locale.default_form`); `Accept-Language` plays no part in it. Handlers that need the locale in Rust take
//! it from [`current`], never from the headers, so flash messages and form errors follow the same rules.

use std::borrow::{Borrow, Cow};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::middleware::Next;
use axum::response::Response;
use cove_core::Ctx;
use cove_core::text::Catalogues;

/// Name of the cookie that picks the language (`en` or `de`).
pub const LANG_COOKIE: &str = "cove_lang";

include!(concat!(env!("OUT_DIR"), "/web_locales.rs"));

/// The catalogues of the pages (`locales/`), parsed once.
pub fn catalogues() -> &'static Catalogues {
    static CATALOGUES: OnceLock<Catalogues> = OnceLock::new();
    CATALOGUES.get_or_init(|| Catalogues::load(SOURCES))
}

/// A language of the web UI and, for a language that has forms of address, the form: what the texts are
/// looked up with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Locale {
    lang: &'static str,
    /// `None`: the default form of the language (if it has forms).
    form: Option<&'static str>,
}

impl Default for Locale {
    fn default() -> Self {
        Self::EN
    }
}

tokio::task_local! {
    static CURRENT: Locale;
}

impl Locale {
    /// English (the default).
    pub const EN: Locale = Locale {
        lang: "en",
        form: None,
    };
    /// German, in the default form of address.
    pub const DE: Locale = Locale {
        lang: "de",
        form: None,
    };

    /// All languages, in the default form of address.
    pub fn all() -> impl Iterator<Item = Locale> {
        catalogues().languages().map(|lang| Locale { lang, form: None })
    }

    /// The language code: `en`, `de`.
    pub fn code(self) -> &'static str {
        self.lang
    }

    /// The form of address, `None` for the default form (and for a language without forms).
    pub fn form(self) -> Option<&'static str> {
        self.form
    }

    /// The forms of address this language has (`formal`, `informal`); empty if it has none.
    pub fn forms(self) -> Vec<&'static str> {
        catalogues().forms(self.lang)
    }

    /// The form that applies: `chosen` (a user's choice), else `instance` (the instance's), else the
    /// language's default. A name the language does not have is skipped.
    #[must_use]
    pub fn with_form(self, chosen: Option<&str>, instance: Option<&str>) -> Locale {
        Locale {
            lang: self.lang,
            form: catalogues().form(self.lang, chosen, instance),
        }
    }

    /// The name of the language in itself (`English`, `Deutsch`), `locale.name` of its catalogue.
    pub fn name(self) -> &'static str {
        catalogues()
            .get(self.lang, None, "locale.name")
            .unwrap_or(self.lang)
    }

    /// The writing direction of the language, `ltr` or `rtl`: `locale.dir` of its catalogue (default `ltr`).
    /// A language written right to left sets `dir = "rtl"` in its catalogue; the style sheets use logical
    /// properties, so nothing else changes.
    pub fn dir(self) -> &'static str {
        match catalogues().get(self.lang, None, "locale.dir") {
            Some("rtl") => "rtl",
            _ => "ltr",
        }
    }

    /// The locale of a language tag (`de`, `de-DE`, `EN`), if it is a supported one.
    pub fn from_tag(tag: &str) -> Option<Locale> {
        catalogues().language(tag).map(|lang| Locale { lang, form: None })
    }

    /// The locale of a request: the cookie, then the most preferred supported language of
    /// `Accept-Language`, then English. The form is the default one; `layer` and `crate::prefs` apply the
    /// choices of the instance and the user.
    pub fn for_request(headers: &HeaderMap) -> Locale {
        if let Some(locale) = cookie(headers, LANG_COOKIE).and_then(Locale::from_tag) {
            return locale;
        }
        let Some(accept) = headers.get(header::ACCEPT_LANGUAGE).and_then(|v| v.to_str().ok()) else {
            return Locale::EN;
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
        best.map_or(Locale::EN, |(_, locale)| locale)
    }

    /// The plural category of `n`: `one` or `other` (the rule of English and German).
    pub fn plural(self, n: i64) -> &'static str {
        if n == 1 { "one" } else { "other" }
    }

    /// The message of `key`, `[key]` when there is none (and a warning in the log).
    pub fn t(self, key: &str) -> Cow<'static, str> {
        match catalogues().get(self.lang, self.form, key) {
            Some(text) => Cow::Borrowed(text),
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

/// The locale of the current request, `None` outside a request.
pub(crate) fn try_current() -> Option<Locale> {
    CURRENT.try_with(|l| *l).ok()
}

/// The language code of the current request, for `<html lang>`.
pub fn lang() -> &'static str {
    current().code()
}

/// The writing direction of the current request, for `<html dir>`.
pub fn dir() -> &'static str {
    current().dir()
}

/// The message of `key` in the current locale.
pub fn t(key: &str) -> Cow<'static, str> {
    current().t(key)
}

/// Whether the catalogue of the current locale has a message for `key`.
pub fn has(key: &str) -> bool {
    catalogues().get(current().lang, current().form, key).is_some()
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
        if let Some(text) = catalogues().get(locale.lang, locale.form, &key) {
            return text.to_owned();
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
pub(crate) async fn layer(State(ctx): State<Ctx>, request: Request, next: Next) -> Response {
    let locale =
        Locale::for_request(request.headers()).with_form(None, ctx.ui_policy().german_address.as_deref());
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

    /// E08.10: a language is a catalogue file and nothing else. A third language, written right to left,
    /// is found by tag, complete against English, has its direction, and needs no code.
    #[test]
    fn a_third_language_needs_only_a_catalogue_file() {
        let english: &'static str = Box::leak(
            catalogues()
                .texts("en", None)
                .iter()
                .map(|(k, v)| format!("{} = {:?}\n", toml_key(k), v))
                .collect::<String>()
                .into_boxed_str(),
        );
        // The same keys as English with a marker in front, plus the direction and the name.
        let third: &'static str = Box::leak(
            catalogues()
                .texts("en", None)
                .iter()
                .filter(|(k, _)| !k.starts_with("locale."))
                .map(|(k, v)| format!("{} = {:?}\n", toml_key(k), format!("x {v}")))
                .chain([
                    "\"locale.name\" = \"Third\"\n".to_owned(),
                    "\"locale.dir\" = \"rtl\"\n".to_owned(),
                ])
                .collect::<String>()
                .into_boxed_str(),
        );
        let sources: &'static [cove_core::text::Source] = Box::leak(Box::new([
            cove_core::text::Source {
                lang: "en",
                form: None,
                text: english,
            },
            cove_core::text::Source {
                lang: "xx",
                form: None,
                text: third,
            },
        ]));
        let set = Catalogues::try_load(sources).expect("both parse");
        assert_eq!(set.language("xx-YY"), Some("xx"));
        assert_eq!(set.problems("en"), Vec::<String>::new());
        assert_eq!(set.get("xx", None, "locale.dir"), Some("rtl"));
        assert!(set.get("xx", None, "layout.skip").unwrap().starts_with("x "));
        // A missing text is found.
        let broken: &'static str = Box::leak(String::from("\"locale.name\" = \"Broken\"\n").into_boxed_str());
        let sources: &'static [cove_core::text::Source] = Box::leak(Box::new([
            cove_core::text::Source {
                lang: "en",
                form: None,
                text: english,
            },
            cove_core::text::Source {
                lang: "yy",
                form: None,
                text: broken,
            },
        ]));
        assert!(!Catalogues::try_load(sources).unwrap().problems("en").is_empty());
    }

    /// A dotted key as a quoted TOML key.
    fn toml_key(key: &str) -> String {
        format!("{key:?}")
    }

    #[test]
    fn the_shipped_languages_are_written_left_to_right() {
        for locale in Locale::all() {
            assert_eq!(locale.dir(), "ltr", "{}", locale.code());
        }
    }

    #[test]
    fn every_language_and_form_has_the_same_keys_and_placeholders() {
        let problems = catalogues().problems("en");
        assert!(problems.is_empty(), "{problems:#?}");
        // German has its two forms; a form is complete by itself.
        assert_eq!(Locale::DE.forms(), ["formal", "informal"]);
        let (formal, informal) = (
            catalogues().texts("de", Some("formal")),
            catalogues().texts("de", Some("informal")),
        );
        let keys =
            |m: &std::collections::BTreeMap<String, String>| m.keys().cloned().collect::<BTreeSet<_>>();
        assert_eq!(keys(&formal), keys(&informal));
        assert_eq!(keys(&formal), catalogues().keys("de"));
        // Plural messages come in pairs.
        for key in catalogues().keys("en") {
            if let Some(base) = key.strip_suffix(".one") {
                assert!(
                    catalogues().keys("en").contains(&format!("{base}.other")),
                    "{base}"
                );
            }
        }
    }

    /// The words of the address check that are no address: the labels of the forms themselves, and a `Sie`
    /// at a sentence start that means "they" (the codes, the redirect addresses) and stays in the du form.
    const NOT_ADDRESS: &[(&str, &str)] = &[
        ("form.de.formal", "Sie"),
        ("form.de.informal", "du"),
        ("security.recovery_shown", "Sie"),
        ("settings.app_redirects_hint", "Sie"),
    ];

    #[test]
    fn the_informal_form_has_no_sie_and_the_formal_form_no_du() {
        for form in Locale::DE.forms() {
            let texts = catalogues().texts("de", Some(form));
            let found = cove_core::text::german_address_problems(
                form,
                texts.iter().map(|(k, v)| (k.as_str(), v.as_str())),
                NOT_ADDRESS,
            );
            assert!(found.is_empty(), "{form}: {found:#?}");
        }
    }

    #[test]
    fn every_form_has_a_label_and_the_mail_catalogues_have_the_same_forms() {
        for locale in Locale::all() {
            for form in locale.forms() {
                for ui in Locale::all() {
                    assert!(
                        catalogues()
                            .get(ui.code(), None, &format!("form.{}.{form}", locale.code()))
                            .is_some(),
                        "form.{}.{form} in {}",
                        locale.code(),
                        ui.code()
                    );
                }
            }
            assert!(!locale.name().is_empty());
        }
        assert_eq!(Locale::DE.forms(), cove_core::mail::Language::DE.forms());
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
        let (en, mut used) = (catalogues().keys("en"), 0);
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
                        assert!(en.contains(&format!("{key}.one")), "{key}.one");
                        assert!(en.contains(&format!("{key}.other")), "{key}.other");
                    } else {
                        assert!(en.contains(&key), "{key}");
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
        for locale in Locale::all() {
            let has = |key: &str| catalogues().keys(locale.code()).contains(key);
            for code in &codes {
                assert!(
                    has(&format!("error.code.{code}")),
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
                assert!(has(&format!("error.{kind}")), "{kind}");
            }
        }
    }

    #[test]
    fn locale_follows_cookie_then_accept_language() {
        let mut h = HeaderMap::new();
        assert_eq!(Locale::for_request(&h), Locale::EN);
        h.insert(header::ACCEPT_LANGUAGE, "fr,de;q=0.7,en;q=0.3".parse().unwrap());
        assert_eq!(Locale::for_request(&h), Locale::DE);
        h.insert(header::ACCEPT_LANGUAGE, "de;q=0,en;q=0.1".parse().unwrap());
        assert_eq!(Locale::for_request(&h), Locale::EN);
        h.insert(header::COOKIE, "a=b; cove_lang=de".parse().unwrap());
        assert_eq!(Locale::for_request(&h), Locale::DE);
    }

    #[test]
    fn plurals_dates_and_relative_times() {
        assert_eq!(Locale::EN.tn("sample.items", 1), "1 item");
        assert_eq!(Locale::EN.tn("sample.items", 0), "0 items");
        assert_eq!(Locale::DE.tn("sample.items", 1), "1 Eintrag");
        assert_eq!(Locale::DE.tn("sample.items", 5), "5 Einträge");
        // 2026-12-13 14:05:09 UTC
        let ts = 1_797_170_709;
        assert_eq!(Locale::EN.date(ts), "Dec 13, 2026");
        assert_eq!(Locale::DE.date(ts), "13. Dez. 2026");
        assert_eq!(Locale::EN.datetime(ts), "Dec 13, 2026, 14:05 UTC");
        assert_eq!(Locale::EN.date(0), "Jan 1, 1970");
        assert_eq!(Locale::EN.date(-86_400), "Dec 31, 1969");
        assert_eq!(Locale::EN.date(951_782_400), "Feb 29, 2000");
        assert_eq!(Locale::EN.relative(ts, ts + 3), "just now");
        assert_eq!(Locale::EN.relative(ts, ts + 180), "3 minutes ago");
        assert_eq!(Locale::EN.relative(ts, ts + 3600), "1 hour ago");
        assert_eq!(Locale::DE.relative(ts, ts + 2 * 86_400), "vor 2 Tagen");
        assert_eq!(Locale::EN.relative(ts + 7200, ts), "in 2 hours");
        assert_eq!(Locale::DE.relative(ts, ts + 40), "vor 40 Sekunden");
    }

    #[test]
    fn errors_map_to_texts() {
        use cove_core::codes;
        let e = cove_core::Error::conflict(codes::NAME_TAKEN);
        assert_eq!(error_message(Locale::EN, &e), "This name is taken.");
        assert_eq!(error_message(Locale::DE, &e), "Dieser Name ist vergeben.");
        let e = cove_core::Error::invalid("name", codes::TOO_LONG);
        assert_eq!(error_message(Locale::EN, &e), "name: The value is too long.");
        assert_eq!(
            error_message(Locale::DE, &cove_core::Error::Forbidden),
            "Das dürfen Sie nicht."
        );
        assert_eq!(
            error_text(Locale::EN, "no_such_code"),
            "An unknown error occurred."
        );
    }
}
