#!/usr/bin/env python3
"""Documentation check (E24.10): every relative link in the Markdown files resolves, and every feature of
docs/concept/01-features.md has a row in docs/README.md whose pages exist. Standard library only."""
import re
import sys
from pathlib import Path

root = Path(__file__).resolve().parent.parent
LINK = re.compile(r"\[[^\]]*\]\(([^)\s]+)\)")
FENCE = re.compile(r"^```.*?^```", re.S | re.M)
failures = []

files = [root / "README.md", root / "SECURITY.md", root / "CHANGELOG.md", root / "fuzz" / "README.md"]
files += sorted((root / "docs").rglob("*.md"))
for md in files:
    text = FENCE.sub("", md.read_text(encoding="utf-8"))
    for target in LINK.findall(text):
        if re.match(r"[a-z]+:", target) or target.startswith("#"):
            continue
        path = target.split("#")[0]
        if path and not (md.parent / path).resolve().exists():
            failures.append(f"{md.relative_to(root)}: broken link {target}")

features = root / "docs" / "concept" / "01-features.md"
numbers = {int(m.group(1)) for m in re.finditer(r"^\|\s*(\d+)\s*\|", features.read_text(encoding="utf-8"), re.M)}
index = (root / "docs" / "README.md").read_text(encoding="utf-8")
rows = {int(m.group(1)): m.group(2) for m in re.finditer(r"^\|\s*(\d+)\s*\|[^|]*\|([^\n]*)\|\s*$", index, re.M)}
for n in sorted(numbers):
    if n not in rows or "](" not in rows[n]:
        failures.append(f"feature {n} has no documentation row in docs/README.md")

print("\n".join(failures) if failures else f"ok: {len(files)} files, {len(numbers)} features")
sys.exit(1 if failures else 0)
