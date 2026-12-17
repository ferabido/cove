#!/usr/bin/env python3
"""Mechanical step 2 of the PostgreSQL port (docs/dev/postgres.md): every `bool` / `Option<bool>` field of
a struct that derives `sqlx::FromRow` decodes through `Flag` / `OptFlag` (crates/cove-store/src/flag.rs), so
the schema's 0/1 integer columns and PostgreSQL's BOOLEAN expressions both read as `bool`. Idempotent; re-run
after a rebase that brought new row structs:  python3 scripts/dev/pg-port-flags.py"""
import pathlib, re, sys

root = pathlib.Path(__file__).resolve().parents[2] / "crates" / "cove-store" / "src"
field = re.compile(r"^(\s*)(pub(?:\([a-z]+\))? )?([a-z_0-9r#]+): (Option<bool>|bool),\s*$")
changed = 0
for path in sorted(root.rglob("*.rs")):
    rel = path.relative_to(root)
    if rel.parts[0] in ("pg", "tests") or path.name == "flag.rs":
        continue
    lines = path.read_text().split("\n")
    out, in_struct, pending_derive, depth_indent, edited = [], False, False, None, False
    for i, line in enumerate(lines):
        if re.search(r"derive\(.*\bFromRow\b", line):
            pending_derive = True
        elif pending_derive and re.match(r"^\s*(pub(\([a-z]+\))? )?struct \w+.*\{\s*$", line):
            in_struct, pending_derive = True, False
            depth_indent = re.match(r"^(\s*)", line).group(1)
        elif pending_derive and not re.match(r"^\s*(#\[|///|//)", line):
            pending_derive = False
        if in_struct:
            if line == depth_indent + "}":
                in_struct = False
            else:
                m = field.match(line)
                if m:
                    kind = "OptFlag" if m.group(4).startswith("Option") else "Flag"
                    attr = f'{m.group(1)}#[sqlx(try_from = "{kind}")]'
                    # skip when the previous non-doc line already has it
                    if not (out and out[-1].strip() == attr.strip()):
                        out.append(attr)
                        edited = True
        out.append(line)
    if edited:
        text = "\n".join(out)
        need = [n for n in ("Flag", "OptFlag") if f'"{n}"' in text]
        imp = "use crate::flag::{" + ", ".join(need) + "};" if len(need) > 1 else f"use crate::flag::{need[0]};"
        if not re.search(r"^use crate::flag::", text, re.M):
            m = re.search(r"^use [^\n]*;\n", text, re.M)
            pos = m.start() if m else 0
            text = text[:pos] + imp + "\n" + text[pos:]
        path.write_text(text)
        changed += 1
print(f"{changed} files changed", file=sys.stderr)
