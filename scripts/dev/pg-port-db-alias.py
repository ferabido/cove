#!/usr/bin/env python3
"""Mechanical step 1 of the PostgreSQL port (docs/dev/postgres.md): the store's query functions name the
database through the alias `crate::db::Db` instead of `sqlx::Sqlite`. Idempotent; re-run after a rebase
that brought in new queries:  python3 scripts/dev/pg-port-db-alias.py"""
import pathlib, re, sys

root = pathlib.Path(__file__).resolve().parents[2] / "crates" / "cove-store" / "src"
skip = {"store.rs", "id.rs", "time.rs", "migrate.rs", "db.rs"}
changed = 0
for path in sorted(root.rglob("*.rs")):
    rel = path.relative_to(root)
    if rel.parts[0] == "pg" or path.name in skip:
        continue
    text = path.read_text()
    new = text
    new = re.sub(r"Database = Sqlite\b", "Database = Db", new)
    new = re.sub(r"QueryBuilder::<Sqlite>", "QueryBuilder::<Db>", new)
    new = re.sub(r"QueryBuilder<Sqlite>", "QueryBuilder<Db>", new)
    if new != text:
        if "use sqlx::sqlite::Sqlite;" in new:
            new = new.replace("use sqlx::sqlite::Sqlite;", "use crate::db::Db;")
        elif not re.search(r"^use crate::db::Db;", new, re.M) and not re.search(r"^use crate::db::\{[^}]*\bDb\b", new, re.M):
            # insert after the last top-level `use` line of the first block
            m = list(re.finditer(r"^use [^\n]*;\n", new, re.M))
            pos = m[0].start() if m else 0
            new = new[:pos] + "use crate::db::Db;\n" + new[pos:]
        path.write_text(new)
        changed += 1
print(f"{changed} files changed", file=sys.stderr)
