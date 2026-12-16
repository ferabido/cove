#!/usr/bin/env bash
# Rebuilds crates/cove-web/assets/vendor/codemirror.js (E07.28). Needs node and network; cargo build never
# runs this. The result is committed.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
work="$(mktemp -d)"
cp "$here/entry.js" "$work/"
cd "$work"
echo '{"name":"cmbundle","private":true}' > package.json
npm install --silent codemirror @codemirror/lang-markdown @codemirror/lang-javascript @codemirror/lang-json \
  @codemirror/lang-css @codemirror/lang-html @codemirror/lang-rust @codemirror/lang-python \
  @codemirror/lang-xml @codemirror/lang-yaml @codemirror/legacy-modes @codemirror/language esbuild
npx esbuild entry.js --bundle --minify --format=esm --outfile="$here/../../../crates/cove-web/assets/vendor/codemirror.js" --legal-comments=none
