#!/usr/bin/env python3
"""Translation workflow of the web catalogues (E08.10).

    scripts/i18n.py status                  completeness of every language against English
    scripts/i18n.py export LANG [-o FILE]   gettext PO file for a translation platform (Weblate, Crowdin, ...)
    scripts/i18n.py import LANG FILE        write crates/cove-web/locales/LANG.toml from a translated PO file
    scripts/i18n.py check                   exit 1 when a language lacks keys or changes placeholders

Catalogues are the TOML files in crates/cove-web/locales (nested tables flatten to dotted keys). A PO entry
is one key: `msgctxt` is the key, `msgid` the English text, `msgstr` the translation. English is the
reference; a language is added by importing a PO file for a new code, no code changes are needed (the build
script finds the file). Languages with forms of address (German) keep their `LANG.<form>.toml` files by hand;
this script handles the base file `LANG.toml` of a language without forms and the base of one with forms.
Standard library only; needs Python 3.11 (tomllib).
"""
import argparse
import re
import sys
import tomllib
from pathlib import Path

LOCALES = Path(__file__).resolve().parent.parent / "crates" / "cove-web" / "locales"
PLACEHOLDER = re.compile(r"\{[a-z_0-9]+\}")


def flatten(table, prefix=""):
    out = {}
    for key, value in table.items():
        name = f"{prefix}{key}"
        if isinstance(value, dict):
            out.update(flatten(value, name + "."))
        else:
            out[name] = value
    return out


def load(lang, form=None):
    name = f"{lang}.{form}.toml" if form else f"{lang}.toml"
    path = LOCALES / name
    if not path.exists():
        return {}
    with open(path, "rb") as f:
        return flatten(tomllib.load(f))


def languages():
    return sorted({p.name.split(".")[0] for p in LOCALES.glob("*.toml")})


def forms(lang):
    return sorted(p.name.split(".")[1] for p in LOCALES.glob(f"{lang}.*.toml"))


def all_texts(lang):
    texts = load(lang)
    for form in forms(lang):
        for key, value in load(lang, form).items():
            texts.setdefault(key, value)
    return texts


def problems():
    reference = all_texts("en")
    found = []
    for lang in languages():
        if lang == "en":
            continue
        texts = all_texts(lang)
        for key, text in reference.items():
            if key.startswith("locale."):
                continue
            if key not in texts:
                found.append(f"{lang}: missing {key}")
            elif sorted(PLACEHOLDER.findall(str(text))) != sorted(PLACEHOLDER.findall(str(texts[key]))):
                found.append(f"{lang}: placeholders of {key} differ")
        for key in texts:
            if key not in reference and not key.startswith("locale."):
                found.append(f"{lang}: {key} does not exist in en")
    return found


def po_quote(text):
    return '"' + str(text).replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n") + '"'


def export(lang, out):
    reference = all_texts("en")
    texts = all_texts(lang) if lang != "en" else {}
    lines = [
        'msgid ""',
        'msgstr ""',
        po_quote(f"Language: {lang}\n"),
        po_quote("Content-Type: text/plain; charset=UTF-8\n"),
        "",
    ]
    for key, text in reference.items():
        lines += [f"msgctxt {po_quote(key)}", f"msgid {po_quote(text)}", f"msgstr {po_quote(texts.get(key, ''))}", ""]
    out.write("\n".join(lines))


def po_unquote(text):
    body = text.strip()[1:-1]
    return re.sub(r"\\(.)", lambda m: {"n": "\n"}.get(m.group(1), m.group(1)), body)


def read_po(path):
    entries, current, field = {}, {}, None
    for raw in Path(path).read_text(encoding="utf-8").splitlines() + [""]:
        line = raw.strip()
        if not line or line.startswith("#"):
            if "msgctxt" in current and current.get("msgstr"):
                entries[current["msgctxt"]] = current["msgstr"]
            if not line:
                current, field = {}, None
            continue
        m = re.match(r"(msgctxt|msgid|msgstr)\s+(\".*\")$", line)
        if m:
            field = m.group(1)
            current[field] = po_unquote(m.group(2))
        elif line.startswith('"') and field:
            current[field] += po_unquote(line)
    return entries


def toml_string(text):
    return '"' + text.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n") + '"'


def write_toml(lang, entries):
    reference = all_texts("en")
    by_section = {}
    for key in reference:
        if key in entries:
            head, _, rest = key.partition(".")
            by_section.setdefault(head, []).append((rest, entries[key]))
    path = LOCALES / f"{lang}.toml"
    lines = []
    for section, items in by_section.items():
        lines.append(f"[{section}]")
        lines += [f"{rest} = {toml_string(text)}" for rest, text in items if rest]
        lines.append("")
    path.write_text("\n".join(lines), encoding="utf-8")
    return path


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("status")
    sub.add_parser("check")
    e = sub.add_parser("export")
    e.add_argument("lang")
    e.add_argument("-o", "--output")
    i = sub.add_parser("import")
    i.add_argument("lang")
    i.add_argument("file")
    args = parser.parse_args()

    if args.command == "status":
        reference = {k for k in all_texts("en") if not k.startswith("locale.")}
        for lang in languages():
            have = {k for k in all_texts(lang) if not k.startswith("locale.")}
            done = len(reference & have)
            print(f"{lang}: {done}/{len(reference)} ({100 * done // max(len(reference), 1)}%)")
    elif args.command == "check":
        found = problems()
        print("\n".join(found) if found else "all catalogues complete")
        sys.exit(1 if found else 0)
    elif args.command == "export":
        if args.output:
            with open(args.output, "w", encoding="utf-8") as f:
                export(args.lang, f)
        else:
            export(args.lang, sys.stdout)
    elif args.command == "import":
        entries = read_po(args.file)
        print(f"wrote {write_toml(args.lang, entries)} with {len(entries)} texts")


if __name__ == "__main__":
    main()
