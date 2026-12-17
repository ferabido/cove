#!/usr/bin/env python3
"""Mechanical step 3 of the PostgreSQL port (docs/dev/postgres.md): a `bool` bound to a query goes in as the
integer the schema stores (`flag(x)`), an `Option<bool>` as `x.map(flag)`. PostgreSQL does not coerce a BOOLEAN
parameter into a BIGINT column the way SQLite does.

The script collects the names of all `bool` and `Option<bool>` fields and parameters in cove-store and rewrites
`.bind(a.b.name)` / `.push_bind(name)` whose last path segment is such a name. A name that is a bool in one
place and another type elsewhere shows up as a compile error: fix those by hand. Idempotent."""
import pathlib, re, sys

root = pathlib.Path(__file__).resolve().parents[2] / "crates" / "cove-store" / "src"
files = [p for p in sorted(root.rglob("*.rs")) if p.relative_to(root).parts[0] not in ("pg", "tests") and p.name != "flag.rs"]
plain, option = set(), set()
decl = re.compile(r"\b([a-z_][a-z_0-9]*): (&?)(Option<bool>|bool)\b")
for p in files:
    for m in decl.finditer(p.read_text()):
        (option if m.group(3).startswith("Option") else plain).add(m.group(1))
# `flag` is generic over bool / &bool / Option<bool>; names that are both are handled the same way.
plain |= option
option = set()
bind = re.compile(r"\.(push_bind|bind)\((&|\*)?((?:[a-z_][a-z_0-9]*\.)*)([a-z_][a-z_0-9]*)\)")
expr_bind = re.compile(r"\.(push_bind|bind)\(((?:[a-z_][a-z_0-9]*\.)*[a-z_][a-z_0-9]*\.(?:is_some|is_none|is_empty)\(\))\)")
changed = 0
for p in files:
    orig = p.read_text()
    text = expr_bind.sub(lambda m: f".{m.group(1)}(flag({m.group(2)}))", orig)

    def fix(m):
        name = m.group(4)
        expr = f"{m.group(2) or ''}{m.group(3)}{name}"
        if name in plain:
            return f".{m.group(1)}(flag({expr}))"
        if name in option:
            return f".{m.group(1)}({expr}.map(flag))"
        return m.group(0)

    new = bind.sub(fix, text)
    if new != orig:
        if not re.search(r"use crate::flag::[^;]*\bflag\b", new):
            if re.search(r"^use crate::flag::\{", new, re.M):
                new = re.sub(r"^use crate::flag::\{", "use crate::flag::{flag, ", new, count=1, flags=re.M)
            elif re.search(r"^use crate::flag::(\w+);", new, re.M):
                new = re.sub(r"^use crate::flag::(\w+);", r"use crate::flag::{flag, \1};", new, count=1, flags=re.M)
            else:
                m = re.search(r"^use [^\n]*;\n", new, re.M)
                pos = m.start() if m else 0
                new = new[:pos] + "use crate::flag::flag;\n" + new[pos:]
        p.write_text(new)
        changed += 1
print(f"{changed} files changed; plain={sorted(plain)} option={sorted(option)}", file=sys.stderr)

# Second phase: where a name was a bool in one place and another type in another, `flag(x)` does not
# compile ("expected `bool`, found ..."). Undo exactly those, using the compiler's own diagnostics.
import json, subprocess

repo = pathlib.Path(__file__).resolve().parents[2]
for _ in range(8):
    out = subprocess.run(
        ["cargo", "check", "-p", "cove-store", "--tests", "-j", "4", "--message-format=json"],
        cwd=repo, capture_output=True, text=True,
    ).stdout
    todo = {}
    for line in out.splitlines():
        try:
            msg = json.loads(line)
        except ValueError:
            continue
        if msg.get("reason") != "compiler-message" or msg["message"]["level"] != "error":
            continue
        for span in msg["message"]["spans"]:
            if span["is_primary"] and ("AsFlag" in msg["message"]["message"] or "expected `bool`" in (span.get("label") or "")):
                todo.setdefault(span["file_name"], []).append((span["line_start"], span["column_start"], span["column_end"]))
    if not todo:
        break
    for name, spots in todo.items():
        path = repo / name
        lines = path.read_text().split("\n")
        for ln, c0, c1 in sorted(spots, reverse=True):
            row = lines[ln - 1]
            if row[c0 - 6:c0 - 1] == "flag(" and row[c1 - 1] == ")":
                lines[ln - 1] = row[: c0 - 6] + row[c0 - 1:c1 - 1] + row[c1:]
        path.write_text("\n".join(lines))
print("reverted the bindings the compiler rejected", file=sys.stderr)

# Third phase: drop the `flag` import from files that ended up not using it.
for p in files:
    text = p.read_text()
    if not re.search(r"\bflag\(", text):
        new = text.replace("use crate::flag::flag;\n", "")
        new = re.sub(r"^use crate::flag::\{flag, ", "use crate::flag::{", new, flags=re.M)
        new = re.sub(r"^use crate::flag::\{(\w+)\};", r"use crate::flag::\1;", new, flags=re.M)
        if new != text:
            p.write_text(new)
