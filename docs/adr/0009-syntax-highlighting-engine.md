# ADR 0009: Syntax highlighting engine

Status: accepted (E07.14, 2026-12-13)

## Decision

Syntax highlighting uses **tree-sitter** (`tree-sitter-highlight` 0.27 with one MIT grammar crate per
language), not syntect. It lives in the foundation crate `cove-markup`:

- Output is class-based HTML: `<span class="hl-keyword">…</span>`, escaped, no element across a newline
  (so a blob page can number lines). Punctuation is left unmarked. The classes are styled by
  `crates/cove-web/assets/css/highlight.css`, light and dark with `light-dark()`, every colour at least
  4.5:1 on the code background.
- 16 languages: Rust, Python, JavaScript (and JSX), TypeScript, TSX, Go, C, C++, Java, Ruby, Bash, JSON,
  TOML, YAML, CSS, HTML. Everything else, and everything over the budget, is shown as plain escaped text.
- The language comes from a modeline, then the file name (extension or well-known name), then the shebang.
  Code fences use the same names plus aliases (`rs`, `py`, `sh`, ...).
- Budget (`Limits`): content over 2 MiB is plain; highlighting is abandoned after 2 s (the parse and the
  event loop check a cancellation flag that a watchdog sets; the result is plain and not cached).
- Results are cached in memory by a caller-supplied content id and the language, bounded in bytes (32 MiB
  by default, least recently used out).

## Measurements

Workstation (release build, `lto = "fat"`), sources: `crates/cove-markup/benches/engine-comparison`
(both engines, one binary each) and `examples/highlight_file.rs` (the engine as shipped). Class-based HTML
in both cases; the syntect run used `default-fancy` (pure Rust regex engine), its 75 bundled syntaxes.

| Input | tree-sitter | syntect |
|---|---|---|
| 34 KB Rust | 4.9 ms | 16.8 ms (first call, lazy regex build included) |
| 1.04 MB Rust | 160-170 ms | 498 ms |
| 107 KB Python | 13 ms | 75 ms |
| 49 KB JavaScript | 5.3 ms | 26 ms |
| 113 KB TOML | 10 ms | no TOML syntax |
| HTML size, 1 MB Rust | 6.8 MB (bench renderer; 3.2 MB shipped, punctuation unmarked) | 12.3 MB |
| Release binary delta (baseline 0.39 MB) | +6.5 MB for 9 grammars; 15.5 MB for the 16 shipped | +1.2 MB for 75 syntaxes |
| Start | 20 ms for the first grammar (query compile) | < 1 ms (lazy), first file pays |

Coverage: syntect's bundled set lacks TypeScript, TSX, JSX, TOML, Kotlin, Swift, Dart, Zig, Elixir, Vue,
Svelte, Dockerfile, Terraform, Protobuf and CMake. Tree-sitter has grammars for all of them; we ship 16 and
add more by adding a crate and a line.

Licences (cargo-deny, permissive only): tree-sitter, tree-sitter-highlight, tree-sitter-language and every
grammar crate used are MIT; syntect is MIT too (and its dependencies fancy-regex MIT, plist MIT, bincode
MIT); no licence decides between them.

## Why

- Three to five times faster on every input, and linear: the parser is incremental C code with a
  cancellation flag, so the time budget is a hard bound. syntect's regex-based contexts can backtrack on
  adversarial input and cannot be cancelled mid-file.
- Coverage of the languages forge users write today (TypeScript, TOML above all) is much better, and the
  grammars are maintained by the language communities.
- Structure-aware: tokens come from a real parse, so multi-line constructs and nesting are right and the
  output is half the size.

## Costs

- The binary grows by about 15 MB for the 16 grammars (parser tables of C++, TypeScript x2 and Ruby are
  the biggest). A release of this forge is a single static binary, but not one that is shipped over a slow
  link per commit; accepted. The list can be shortened by removing grammar crates.
- The grammars are C code compiled by the grammar crates' build scripts: a C compiler is needed at build
  time (it already is, for the bundled SQLite). No C runs as a child process, and `unsafe` stays forbidden
  in our own code.
- Capture names differ a little between grammars; `highlight.css` maps the 25 recognized names to 12
  colours, so a language may show fewer kinds of token than another.

## Not chosen

- syntect: smaller binary and Sublime syntax breadth for old languages, but slower, uncancellable, without
  TypeScript and TOML, and its themes are not needed (we style by class).
- Highlighting in the browser (highlight.js, Prism): needs scripts (pages work without JavaScript) and
  re-parses on every view.
