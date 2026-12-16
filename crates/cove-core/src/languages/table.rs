//! The language table (E07.19): extensions and file names to a language, its kind and a colour. A small
//! table of the common languages, not the whole of linguist's; names and colours follow the usual ones.
//! Detection is by name only (no content heuristics): the first language that lists an extension wins.

use std::collections::HashMap;
use std::sync::LazyLock;

/// What a language is for: only programming and markup languages count in the statistics (as in
/// linguist), unless an attribute says otherwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Programming,
    Markup,
    Data,
    Prose,
}

pub(crate) struct Language {
    pub(crate) name: &'static str,
    /// `rrggbb`.
    pub(crate) color: &'static str,
    pub(crate) kind: Kind,
    /// Extensions without the dot, lower case.
    pub(crate) extensions: &'static [&'static str],
    /// Whole file names (case sensitive).
    pub(crate) file_names: &'static [&'static str],
}

use Kind::{Data, Markup, Programming, Prose};

const fn lang(
    name: &'static str,
    color: &'static str,
    kind: Kind,
    extensions: &'static [&'static str],
    file_names: &'static [&'static str],
) -> Language {
    Language {
        name,
        color,
        kind,
        extensions,
        file_names,
    }
}

pub(crate) static LANGUAGES: &[Language] = &[
    lang("Rust", "dea584", Programming, &["rs"], &[]),
    lang(
        "Python",
        "3572a5",
        Programming,
        &["py", "pyw", "pyi", "pyx"],
        &["SConstruct", "SConscript"],
    ),
    lang(
        "JavaScript",
        "f1e05a",
        Programming,
        &["js", "mjs", "cjs", "jsx"],
        &[],
    ),
    lang(
        "TypeScript",
        "3178c6",
        Programming,
        &["ts", "mts", "cts", "tsx"],
        &[],
    ),
    lang("Go", "00add8", Programming, &["go"], &[]),
    lang("C", "555555", Programming, &["c", "h"], &[]),
    lang(
        "C++",
        "f34b7d",
        Programming,
        &["cc", "cpp", "cxx", "hpp", "hh", "hxx", "ipp", "inl"],
        &[],
    ),
    lang("C#", "178600", Programming, &["cs", "csx"], &[]),
    lang("Java", "b07219", Programming, &["java"], &[]),
    lang("Kotlin", "a97bff", Programming, &["kt", "kts"], &[]),
    lang("Scala", "c22d40", Programming, &["scala", "sbt", "sc"], &[]),
    lang("Swift", "f05138", Programming, &["swift"], &[]),
    lang("Objective-C", "438eff", Programming, &["m", "mm"], &[]),
    lang(
        "Ruby",
        "701516",
        Programming,
        &["rb", "rake", "gemspec", "ru"],
        &["Rakefile", "Gemfile", "Guardfile", "Vagrantfile", "Podfile"],
    ),
    lang(
        "PHP",
        "4f5d95",
        Programming,
        &["php", "phtml", "php5", "php7"],
        &[],
    ),
    lang("Perl", "0298c3", Programming, &["pl", "pm", "t"], &[]),
    lang("Lua", "000080", Programming, &["lua"], &[]),
    lang("R", "198ce7", Programming, &["r", "rmd"], &[]),
    lang("Julia", "a270ba", Programming, &["jl"], &[]),
    lang("Dart", "00b4ab", Programming, &["dart"], &[]),
    lang("Elixir", "6e4a7e", Programming, &["ex", "exs"], &[]),
    lang("Erlang", "b83998", Programming, &["erl", "hrl"], &[]),
    lang("Haskell", "5e5086", Programming, &["hs", "lhs"], &[]),
    lang("OCaml", "ef7a08", Programming, &["ml", "mli"], &[]),
    lang(
        "Clojure",
        "db5855",
        Programming,
        &["clj", "cljs", "cljc", "edn"],
        &[],
    ),
    lang("F#", "b845fc", Programming, &["fs", "fsi", "fsx"], &[]),
    lang("Zig", "ec915c", Programming, &["zig"], &[]),
    lang("Nim", "ffc200", Programming, &["nim"], &[]),
    lang(
        "Shell",
        "89e051",
        Programming,
        &["sh", "bash", "zsh", "ksh"],
        &[".bashrc", ".bash_profile", ".zshrc", ".profile"],
    ),
    lang("PowerShell", "012456", Programming, &["ps1", "psm1", "psd1"], &[]),
    lang("Batchfile", "c1f12e", Programming, &["bat", "cmd"], &[]),
    lang(
        "Makefile",
        "427819",
        Programming,
        &["mk", "mak"],
        &["Makefile", "makefile", "GNUmakefile"],
    ),
    lang("CMake", "da3434", Programming, &["cmake"], &["CMakeLists.txt"]),
    lang(
        "Dockerfile",
        "384d54",
        Programming,
        &["dockerfile"],
        &["Dockerfile", "Containerfile"],
    ),
    lang("Nix", "7e7eff", Programming, &["nix"], &[]),
    lang("Just", "384d54", Programming, &[], &["justfile", "Justfile"]),
    lang("SQL", "e38c00", Programming, &["sql"], &[]),
    lang("GLSL", "5686a5", Programming, &["glsl", "vert", "frag"], &[]),
    lang("WGSL", "1a5e9a", Programming, &["wgsl"], &[]),
    lang("GDScript", "355570", Programming, &["gd"], &[]),
    lang("Assembly", "6e4c13", Programming, &["asm", "s"], &[]),
    lang("Vim Script", "199f4b", Programming, &["vim"], &[]),
    lang("Emacs Lisp", "c065db", Programming, &["el"], &[]),
    lang("Solidity", "aa6746", Programming, &["sol"], &[]),
    lang("WebAssembly", "04133b", Programming, &["wat"], &[]),
    lang("Svelte", "ff3e00", Markup, &["svelte"], &[]),
    lang("Vue", "41b883", Markup, &["vue"], &[]),
    lang("HTML", "e34c26", Markup, &["html", "htm", "xhtml"], &[]),
    lang("CSS", "563d7c", Markup, &["css"], &[]),
    lang("SCSS", "c6538c", Markup, &["scss"], &[]),
    lang("Sass", "a53b70", Markup, &["sass"], &[]),
    lang("Less", "1d365d", Markup, &["less"], &[]),
    lang("TeX", "3d6117", Markup, &["tex", "sty", "cls"], &[]),
    lang(
        "XML",
        "0060ac",
        Markup,
        &["xml", "xsl", "xslt", "xsd", "plist"],
        &[],
    ),
    lang("Jinja", "a52a22", Markup, &["jinja", "jinja2", "j2"], &[]),
    lang("Handlebars", "f7931e", Markup, &["hbs", "handlebars"], &[]),
    lang("Protocol Buffer", "cccccc", Markup, &["proto"], &[]),
    lang("GraphQL", "e10098", Markup, &["graphql", "gql"], &[]),
    lang(
        "JSON",
        "292929",
        Data,
        &["json", "jsonc", "json5", "geojson"],
        &[".babelrc", ".eslintrc"],
    ),
    lang("YAML", "cb171e", Data, &["yml", "yaml"], &[]),
    lang("TOML", "9c4221", Data, &["toml"], &["Cargo.lock", "Pipfile"]),
    lang("INI", "d1dbe0", Data, &["ini", "cfg", "conf"], &[".editorconfig"]),
    lang("CSV", "237346", Data, &["csv", "tsv"], &[]),
    lang("Markdown", "083fa1", Prose, &["md", "markdown", "mdx"], &[]),
    lang("reStructuredText", "141414", Prose, &["rst"], &[]),
    lang("AsciiDoc", "73a0c5", Prose, &["adoc", "asciidoc"], &[]),
    lang("Text", "ededed", Prose, &["txt"], &[]),
];

static BY_EXTENSION: LazyLock<HashMap<&'static str, &'static Language>> = LazyLock::new(|| {
    let mut map = HashMap::new();
    for language in LANGUAGES {
        for extension in language.extensions {
            map.entry(*extension).or_insert(language);
        }
    }
    map
});

static BY_FILE_NAME: LazyLock<HashMap<&'static str, &'static Language>> = LazyLock::new(|| {
    let mut map = HashMap::new();
    for language in LANGUAGES {
        for name in language.file_names {
            map.entry(*name).or_insert(language);
        }
    }
    map
});

/// The language of a path: by the whole file name first, then by the extension.
pub(crate) fn detect(path: &str) -> Option<&'static Language> {
    let file_name = path.rsplit('/').next().unwrap_or(path);
    if let Some(language) = BY_FILE_NAME.get(file_name) {
        return Some(language);
    }
    let (stem, extension) = file_name.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    BY_EXTENSION.get(extension.to_ascii_lowercase().as_str()).copied()
}

/// A language by its name, ignoring case (for `linguist-language`).
pub(crate) fn by_name(name: &str) -> Option<&'static Language> {
    LANGUAGES.iter().find(|l| l.name.eq_ignore_ascii_case(name))
}

/// Directories nobody wrote for the repository.
const VENDORED_DIRECTORIES: &[&str] = &[
    "node_modules",
    "vendor",
    "vendors",
    "third_party",
    "thirdparty",
    "bower_components",
    "jspm_packages",
    "site-packages",
    "Pods",
    "Carthage",
    ".yarn",
];

/// Directories of documentation, examples and samples.
const DOCUMENTATION_DIRECTORIES: &[&str] = &["docs", "doc", "documentation", "examples", "samples"];

/// Whole file names of generated files.
const GENERATED_NAMES: &[&str] = &[
    "package-lock.json",
    "npm-shrinkwrap.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "Cargo.lock",
    "composer.lock",
    "Gemfile.lock",
    "poetry.lock",
    "go.sum",
    "Pipfile.lock",
];

/// Endings of generated files.
const GENERATED_SUFFIXES: &[&str] = &[
    ".min.js",
    ".min.css",
    ".pb.go",
    ".pb.cc",
    ".pb.h",
    "_pb2.py",
    ".designer.cs",
];

fn in_directory(path: &str, names: &[&str]) -> bool {
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_some() && names.iter().any(|n| n.eq_ignore_ascii_case(part)) {
            return true;
        }
    }
    false
}

/// Whether the path is vendored by default.
pub(crate) fn default_vendored(path: &str) -> bool {
    in_directory(path, VENDORED_DIRECTORIES)
}

/// Whether the path is documentation by default.
pub(crate) fn default_documentation(path: &str) -> bool {
    in_directory(path, DOCUMENTATION_DIRECTORIES)
}

/// Whether the path is generated by default.
pub(crate) fn default_generated(path: &str) -> bool {
    let file_name = path.rsplit('/').next().unwrap_or(path);
    GENERATED_NAMES.contains(&file_name) || GENERATED_SUFFIXES.iter().any(|s| file_name.ends_with(s))
}
