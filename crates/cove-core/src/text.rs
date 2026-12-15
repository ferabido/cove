//! Message catalogues with forms of address (E08.11): the loader shared by the web pages (`cove-web`) and the
//! e-mail templates (`mail`).
//!
//! A catalogue set is a table of [`Source`]s generated at build time from a directory of TOML files
//! (`build/locales.rs`):
//!
//! ```text
//! en.toml            English
//! de.toml            German: the texts that do not address the reader (shared by every form)
//! de.formal.toml     German, form "formal" (Sie): the texts that do address the reader
//! de.informal.toml   German, form "informal" (du): the same keys, in the other form
//! ```
//!
//! A *form* is a variant of a language, never a language of its own. A language without form files has
//! one catalogue. A language with forms keeps in the base file only texts that are the same in every form;
//! each form file holds the same set of keys, so a form is complete by itself and nothing is overridden:
//! the base and the forms never share a key, and every form has the same keys as every other form. A
//! third form (or a language) is a new file and nothing else; the checks in [`Catalogues::problems`] hold
//! it to the same rules.
//!
//! Keys are dotted (nested tables flatten), values strings with `{name}` placeholders. The base file of a
//! language with forms may name the form to use when nobody chose one with `locale.default_form`.

use std::collections::{BTreeMap, BTreeSet, HashMap};

/// A catalogue file as the build script embeds it.
#[derive(Clone, Copy, Debug)]
pub struct Source {
    /// The language code (`en`, `de`).
    pub lang: &'static str,
    /// The form of address (`formal`), `None` for the base file of the language.
    pub form: Option<&'static str>,
    /// The TOML text.
    pub text: &'static str,
}

/// The key of the base catalogue that names the form used when nobody chose one.
pub const DEFAULT_FORM_KEY: &str = "locale.default_form";

#[derive(Debug, Default)]
struct Language {
    base: HashMap<String, String>,
    forms: BTreeMap<&'static str, HashMap<String, String>>,
}

/// All catalogues of one set (the pages, the mails), parsed once.
#[derive(Debug)]
pub struct Catalogues {
    languages: BTreeMap<&'static str, Language>,
}

impl Catalogues {
    /// Parses `sources`; the error names the malformed file.
    pub fn try_load(sources: &'static [Source]) -> Result<Self, String> {
        let mut languages: BTreeMap<&'static str, Language> = BTreeMap::new();
        for source in sources {
            let table = parse(source.text).map_err(|e| {
                format!(
                    "the {}{} catalogue is malformed: {e}",
                    source.lang,
                    source.form.map(|f| format!(".{f}")).unwrap_or_default()
                )
            })?;
            let language = languages.entry(source.lang).or_default();
            match source.form {
                None => language.base = table,
                Some(form) => {
                    language.forms.insert(form, table);
                }
            }
        }
        Ok(Self { languages })
    }

    /// Parses `sources`, panicking on a malformed file (a test covers every shipped one).
    pub fn load(sources: &'static [Source]) -> Self {
        Self::try_load(sources).unwrap_or_else(|e| panic!("{e}"))
    }

    /// The language codes, sorted.
    pub fn languages(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.languages.keys().copied()
    }

    /// The language of a tag (`de`, `de-AT`, `EN_gb`), if there is a catalogue for it.
    pub fn language(&self, tag: &str) -> Option<&'static str> {
        let primary = tag.trim().split(['-', '_']).next()?.to_ascii_lowercase();
        self.languages.keys().copied().find(|code| *code == primary)
    }

    /// The forms of a language, sorted; empty for a language without forms.
    pub fn forms(&self, language: &str) -> Vec<&'static str> {
        self.languages
            .get(language)
            .map(|l| l.forms.keys().copied().collect())
            .unwrap_or_default()
    }

    /// The form of a language used when nobody chose one: `locale.default_form` of the base file if it names
    /// an existing form, else the first form; `None` for a language without forms.
    pub fn default_form(&self, language: &str) -> Option<&'static str> {
        let language = self.languages.get(language)?;
        language
            .base
            .get(DEFAULT_FORM_KEY)
            .and_then(|name| language.forms.keys().copied().find(|f| f == name))
            .or_else(|| language.forms.keys().next().copied())
    }

    /// The form to use: `preferred` (a user's choice) if the language has it, else `fallback` (the instance's
    /// choice), else the language's default; `None` for a language without forms.
    pub fn form(
        &self,
        language: &str,
        preferred: Option<&str>,
        fallback: Option<&str>,
    ) -> Option<&'static str> {
        let language_data = self.languages.get(language)?;
        [preferred, fallback]
            .into_iter()
            .flatten()
            .find_map(|name| language_data.forms.keys().copied().find(|f| *f == name))
            .or_else(|| self.default_form(language))
    }

    /// The text of `key` in `language` and `form` (`None`: the default form), if there is one.
    pub fn get(&self, language: &str, form: Option<&str>, key: &str) -> Option<&str> {
        let data = self.languages.get(language)?;
        if let Some(text) = data.base.get(key) {
            return Some(text);
        }
        let form = form
            .filter(|f| data.forms.contains_key(f))
            .or_else(|| self.default_form(language))?;
        data.forms.get(form)?.get(key).map(String::as_str)
    }

    /// Every key of `language`: the base and the forms (once).
    pub fn keys(&self, language: &str) -> BTreeSet<String> {
        let Some(data) = self.languages.get(language) else {
            return BTreeSet::new();
        };
        data.base
            .keys()
            .chain(data.forms.values().flat_map(HashMap::keys))
            .cloned()
            .collect()
    }

    /// What is wrong with the set, for the catalogue checks: a key that a form lacks or that is in the
    /// base too, a key a language lacks compared with `reference`, differing placeholders, empty texts.
    /// Empty when everything is in order.
    pub fn problems(&self, reference: &str) -> Vec<String> {
        let mut out = Vec::new();
        let ignored = |key: &str| key.starts_with("locale.");
        for (code, language) in &self.languages {
            // Forms: the same keys everywhere, none in the base.
            let all_form_keys: BTreeSet<&String> = language.forms.values().flat_map(HashMap::keys).collect();
            for (form, table) in &language.forms {
                for key in &all_form_keys {
                    if !table.contains_key(*key) {
                        out.push(format!("{code}.{form}: key `{key}` is missing in this form"));
                    }
                }
                for key in table.keys() {
                    if language.base.contains_key(key) {
                        out.push(format!(
                            "{code}.{form}: key `{key}` is in the base catalogue too; a text is either shared or in every form"
                        ));
                    }
                }
            }
            // Placeholders agree between the forms of one key.
            for key in &all_form_keys {
                let mut seen: Option<(Vec<String>, &str)> = None;
                for (form, table) in &language.forms {
                    let Some(text) = table.get(*key) else { continue };
                    let found = placeholders(text);
                    match &seen {
                        Some((first, first_form)) if *first != found => out.push(format!(
                            "{code}: `{key}` has other placeholders in `{form}` than in `{first_form}`"
                        )),
                        None => seen = Some((found, form)),
                        _ => {}
                    }
                }
            }
            // Compared with the reference language.
            if *code == reference {
                continue;
            }
            let (have, want) = (self.keys(code), self.keys(reference));
            for key in want.iter().filter(|k| !have.contains(*k) && !ignored(k)) {
                out.push(format!("{code}: key `{key}` of `{reference}` is missing"));
            }
            for key in have.iter().filter(|k| !want.contains(*k) && !ignored(k)) {
                out.push(format!("{code}: key `{key}` does not exist in `{reference}`"));
            }
            for key in have.intersection(&want) {
                let (a, b) = (self.any(code, key), self.any(reference, key));
                if let (Some(a), Some(b)) = (a, b)
                    && placeholders(a) != placeholders(b)
                {
                    out.push(format!(
                        "{code}: `{key}` has other placeholders than in `{reference}`"
                    ));
                }
            }
        }
        for (code, language) in &self.languages {
            for (key, text) in language
                .base
                .iter()
                .chain(language.forms.values().flat_map(|t| t.iter()))
            {
                if text.is_empty() {
                    out.push(format!("{code}: `{key}` is empty"));
                }
            }
        }
        out.sort();
        out
    }

    /// The text of `key` in any form (for comparisons that do not care which).
    fn any(&self, language: &str, key: &str) -> Option<&str> {
        let data = self.languages.get(language)?;
        data.base
            .get(key)
            .or_else(|| data.forms.values().find_map(|t| t.get(key)))
            .map(String::as_str)
    }

    /// Every text of one form of a language (the base and that form), key to text; for tests that look at
    /// what a reader of that form sees.
    pub fn texts(&self, language: &str, form: Option<&str>) -> BTreeMap<String, String> {
        let Some(data) = self.languages.get(language) else {
            return BTreeMap::new();
        };
        let mut out: BTreeMap<String, String> = data.base.clone().into_iter().collect();
        let form = form.or_else(|| self.default_form(language));
        if let Some(table) = form.and_then(|f| data.forms.get(f)) {
            out.extend(table.clone());
        }
        out
    }
}

/// The sorted `{placeholders}` of a text.
pub fn placeholders(text: &str) -> Vec<String> {
    let mut found: Vec<String> = text
        .split('{')
        .skip(1)
        .filter_map(|rest| rest.split_once('}').map(|(name, _)| name.to_owned()))
        .collect();
    found.sort();
    found
}

/// Parses a catalogue source into dotted keys; only strings and tables are allowed.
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

/// The words a German text of the given form must not contain, for the address check of the catalogue
/// tests: the informal form must not address with `Sie` / `Ihr...`, the formal form not with `du` / `dein...`.
/// A word is a run of letters, so `Sieb` and `dirigieren` are no findings. `allowed` lists
/// `(key, word)` pairs that are no address (a sentence that is about "sie", the feminine "she", ...).
/// Forms other than `formal` and `informal` are not checked. Returns the findings as `key: word`.
pub fn german_address_problems<'a>(
    form: &str,
    texts: impl IntoIterator<Item = (&'a str, &'a str)>,
    allowed: &[(&str, &str)],
) -> Vec<String> {
    const INFORMAL_WORDS: &[&str] = &[
        "du", "dein", "deine", "deinem", "deinen", "deiner", "deines", "dich", "dir",
    ];
    const FORMAL_WORDS: &[&str] = &["Sie", "Ihr", "Ihre", "Ihrem", "Ihren", "Ihrer", "Ihres", "Ihnen"];
    let forbidden: &[&str] = match form {
        "formal" => INFORMAL_WORDS,
        "informal" => FORMAL_WORDS,
        _ => return Vec::new(),
    };
    let mut out = Vec::new();
    for (key, text) in texts {
        // `{placeholders}` are names, not words.
        let mut plain = String::with_capacity(text.len());
        let mut depth = 0u32;
        for c in text.chars() {
            match c {
                '{' => depth += 1,
                '}' => depth = depth.saturating_sub(1),
                c if depth == 0 => plain.push(c),
                _ => {}
            }
        }
        for word in plain
            .split(|c: char| !c.is_alphabetic())
            .filter(|w| !w.is_empty())
        {
            // Formal words are capitalised, so `sie` and `ihr` (she, they) are never findings; the informal
            // words are lower case, so `Du` at a sentence start counts too.
            let hit = forbidden.contains(&word)
                || (form == "formal" && forbidden.contains(&lowercase_first(word).as_str()));
            if hit && !allowed.contains(&(key, word)) {
                out.push(format!("{key}: `{word}`"));
            }
        }
    }
    out.sort();
    out
}

fn lowercase_first(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The instance-wide defaults of the user interface (the settings `ui.*`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UiPolicy {
    /// The form of German for everybody who chose none (`formal` or `informal`, the name of a
    /// `de.<form>.toml`); `None` or an unknown form: the default of the catalogue (`locale.default_form`).
    pub german_address: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    static GOOD: &[Source] = &[
        Source {
            lang: "en",
            form: None,
            text: "a = \"Hello {name}\"\nb = \"You\"",
        },
        Source {
            lang: "de",
            form: None,
            text: "a = \"Hallo {name}\"\n[locale]\ndefault_form = \"informal\"",
        },
        Source {
            lang: "de",
            form: Some("formal"),
            text: "b = \"Sie\"",
        },
        Source {
            lang: "de",
            form: Some("informal"),
            text: "b = \"du\"",
        },
    ];
    static BAD: &[Source] = &[
        Source {
            lang: "en",
            form: None,
            text: "a = \"Hello {name}\"\nb = \"You\"\nc = \"x\"",
        },
        Source {
            lang: "de",
            form: None,
            text: "a = \"Hallo\"\nb = \"shared too\"",
        },
        Source {
            lang: "de",
            form: Some("formal"),
            text: "b = \"Sie\"\nc = \"x\"",
        },
        Source {
            lang: "de",
            form: Some("informal"),
            text: "b = \"du\"",
        },
    ];

    #[test]
    fn forms_are_variants_of_a_language() {
        let c = Catalogues::load(GOOD);
        assert!(c.problems("en").is_empty(), "{:?}", c.problems("en"));
        assert_eq!(c.languages().collect::<Vec<_>>(), ["de", "en"]);
        assert_eq!(c.language("de-AT"), Some("de"));
        assert_eq!(c.forms("de"), ["formal", "informal"]);
        assert!(c.forms("en").is_empty());
        // The default form is named by the base catalogue; a user's, then the instance's choice come first.
        assert_eq!(c.default_form("de"), Some("informal"));
        assert_eq!(c.form("de", Some("formal"), Some("informal")), Some("formal"));
        assert_eq!(c.form("de", Some("x"), Some("formal")), Some("formal"));
        assert_eq!(c.form("de", None, None), Some("informal"));
        assert_eq!(c.form("en", Some("formal"), None), None);
        assert_eq!(c.get("de", Some("formal"), "b"), Some("Sie"));
        assert_eq!(c.get("de", None, "b"), Some("du"));
        assert_eq!(c.get("de", Some("formal"), "a"), Some("Hallo {name}"));
        assert_eq!(c.get("en", Some("formal"), "b"), Some("You"));
    }

    #[test]
    fn the_check_finds_what_a_form_lacks() {
        let problems = Catalogues::load(BAD).problems("en");
        let text = problems.join("\n");
        assert!(
            text.contains("de.informal: key `c` is missing in this form"),
            "{text}"
        );
        assert!(
            text.contains("de.formal: key `b` is in the base catalogue too"),
            "{text}"
        );
        assert!(
            text.contains("de: `a` has other placeholders than in `en`"),
            "{text}"
        );
    }

    #[test]
    fn the_address_check_finds_the_wrong_form() {
        let find = |form, text| german_address_problems(form, [("k", text)], &[]);
        assert!(find("informal", "Bitte melden Sie sich an.").len() == 1);
        assert!(find("informal", "Ihr Konto, Ihnen gehört es.").len() == 2);
        assert!(find("informal", "Bitte melde dich an, {sie} Sieb.").is_empty());
        assert!(find("formal", "Melde dich an, dein Konto.").len() == 2);
        assert!(find("formal", "Du bist angemeldet.").len() == 1);
        assert!(find("formal", "Sie sind angemeldet; dirigieren Sie das.").is_empty());
        assert!(find("other", "du Sie").is_empty());
        assert!(german_address_problems("informal", [("k", "Sie")], &[("k", "Sie")]).is_empty());
    }
}
