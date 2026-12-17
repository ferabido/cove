# Translations (E08.10)

The web interface speaks English and German. A new language is **a catalogue file and nothing else**: no
Rust, no template and no style sheet changes.

## How the catalogues work

`crates/cove-web/locales/<lang>.toml` holds the texts of a language (nested tables flatten to dotted keys,
`{name}` placeholders, plural messages as a table with `one` and `other`). English is the reference. The
build script finds every file and embeds it; the language is then offered in the language setting, matched
against `Accept-Language` and the `cove_lang` cookie by its tag (`de`, `de-AT` and `DE_de` all find `de`).
A language that has forms of address (German: `formal`, `informal`) adds `<lang>.<form>.toml` files, see
[web.md](web.md). The mail texts (`crates/cove-core/locales/mail/`) and the built-in sign-in pages
(`crates/cove-auth-web/locales/`) follow the same rules in their own directories.

Two keys describe the language itself and need no English counterpart:

| Key | Meaning |
|---|---|
| `locale.name` | the name of the language in itself (`Deutsch`) |
| `locale.dir` | `ltr` (default) or `rtl`; becomes `<html dir>` |

## Adding a language

1. Export the texts for the translators: `scripts/i18n.py export xx -o xx.po` (gettext PO; one entry per
   key, `msgctxt` is the key, `msgid` the English text). Weblate, Crowdin, Transifex and every PO editor read
   it.
2. Import the translated file: `scripts/i18n.py import xx xx.po` writes `crates/cove-web/locales/xx.toml`.
   Add `name = "..."` (and `dir = "rtl"` for a right-to-left language) under `[locale]`.
3. Check: `scripts/i18n.py check` (also run by `cargo test -p cove-web --lib i18n`): every key of English
   exists, no key is extra, the placeholders agree, no text is empty.

`scripts/i18n.py status` prints the completeness per language. The script needs Python 3.11 and no other
package. The unit test `a_third_language_needs_only_a_catalogue_file` builds a third language from nothing
but a catalogue and checks that it is found by tag, complete and has its direction.

Missing texts never break a page: the lookup falls back to English. The check exists so a gap is found
before a release, not by a user.

## Right to left

The style sheets use logical properties (`margin-inline-start`, `padding-inline-end`,
`inset-inline-start`, `text-align: start`, `border-inline-start`) instead of left and right, so a language
with `dir = "rtl"` mirrors the layout. Remaining physical details: the rounded corners of joined button
groups and the editor toolbar icons are not mirrored; they are cosmetic. A right-to-left language has not
been shipped yet, so its screenshots have not been reviewed by a native reader: that review is part of
adding one.

## Rules for texts

- Services return codes and data; texts live in the catalogue (see [web.md](web.md)).
- German must not address the reader in the base file; the forms hold the texts that do.
- Dates, numbers and relative times are formatted by the locale helpers, never by hand.
