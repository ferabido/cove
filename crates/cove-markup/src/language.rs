//! Languages and their detection: modeline, file name, shebang, and the names used in code fences.

/// A language the highlighter has a grammar for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Language {
    Rust,
    Python,
    JavaScript,
    TypeScript,
    Tsx,
    Go,
    C,
    Cpp,
    Java,
    Ruby,
    Bash,
    Json,
    Toml,
    Yaml,
    Css,
    Html,
}

impl Language {
    /// Every supported language.
    pub const ALL: [Language; 16] = [
        Language::Rust,
        Language::Python,
        Language::JavaScript,
        Language::TypeScript,
        Language::Tsx,
        Language::Go,
        Language::C,
        Language::Cpp,
        Language::Java,
        Language::Ruby,
        Language::Bash,
        Language::Json,
        Language::Toml,
        Language::Yaml,
        Language::Css,
        Language::Html,
    ];

    /// The canonical lower-case name (also the `language-…` class of a code block).
    pub fn name(self) -> &'static str {
        match self {
            Language::Rust => "rust",
            Language::Python => "python",
            Language::JavaScript => "javascript",
            Language::TypeScript => "typescript",
            Language::Tsx => "tsx",
            Language::Go => "go",
            Language::C => "c",
            Language::Cpp => "cpp",
            Language::Java => "java",
            Language::Ruby => "ruby",
            Language::Bash => "bash",
            Language::Json => "json",
            Language::Toml => "toml",
            Language::Yaml => "yaml",
            Language::Css => "css",
            Language::Html => "html",
        }
    }

    /// The language a name or alias stands for (code fence info strings, modelines): `rs`, `py`, `js`,
    /// `shell`, … Case-insensitive.
    pub fn from_name(name: &str) -> Option<Language> {
        let lower = name.trim().to_ascii_lowercase();
        Some(match lower.as_str() {
            "rust" | "rs" => Language::Rust,
            "python" | "python2" | "python3" | "py" | "py3" => Language::Python,
            "javascript" | "js" | "jsx" | "node" | "mjs" | "cjs" | "ecmascript" => Language::JavaScript,
            "typescript" | "ts" | "mts" | "cts" => Language::TypeScript,
            "tsx" | "typescriptreact" => Language::Tsx,
            "go" | "golang" => Language::Go,
            "c" | "h" => Language::C,
            "cpp" | "c++" | "cxx" | "cc" | "hpp" | "hxx" => Language::Cpp,
            "java" => Language::Java,
            "ruby" | "rb" => Language::Ruby,
            "bash" | "sh" | "shell" | "zsh" | "console" | "shell-script" | "sh-mode" => Language::Bash,
            "json" => Language::Json,
            "toml" => Language::Toml,
            "yaml" | "yml" => Language::Yaml,
            "css" => Language::Css,
            "html" | "htm" | "xhtml" => Language::Html,
            _ => return None,
        })
    }

    /// The language of a file by its (base) name: well-known names first, then the extension.
    pub fn from_file_name(file_name: &str) -> Option<Language> {
        let base = file_name.rsplit('/').next().unwrap_or(file_name);
        match base {
            "Cargo.lock" | "Pipfile" | "poetry.lock" => return Some(Language::Toml),
            ".bashrc" | ".bash_profile" | ".bash_logout" | ".profile" | ".zshrc" | ".zshenv"
            | ".zprofile" | "PKGBUILD" | "APKBUILD" => return Some(Language::Bash),
            "Gemfile" | "Rakefile" | "Guardfile" | "Vagrantfile" | "Podfile" | "Brewfile" => {
                return Some(Language::Ruby);
            }
            _ => {}
        }
        let (stem, ext) = base.rsplit_once('.')?;
        if stem.is_empty() {
            return None;
        }
        Some(match ext.to_ascii_lowercase().as_str() {
            "rs" => Language::Rust,
            "py" | "pyw" | "pyi" | "pyx" => Language::Python,
            "js" | "mjs" | "cjs" | "jsx" => Language::JavaScript,
            "ts" | "mts" | "cts" => Language::TypeScript,
            "tsx" => Language::Tsx,
            "go" => Language::Go,
            "c" | "h" => Language::C,
            "cc" | "cpp" | "cxx" | "c++" | "hh" | "hpp" | "hxx" | "h++" | "ipp" => Language::Cpp,
            "java" => Language::Java,
            "rb" | "gemspec" | "rake" | "ru" => Language::Ruby,
            "sh" | "bash" | "zsh" | "ksh" => Language::Bash,
            "json" => Language::Json,
            "toml" => Language::Toml,
            "yaml" | "yml" => Language::Yaml,
            "css" => Language::Css,
            "html" | "htm" | "xhtml" => Language::Html,
            _ => return None,
        })
    }

    /// The language a `#!` line asks for: `#!/usr/bin/env python3`, `#!/bin/bash -e`, …
    pub fn from_shebang(content: &str) -> Option<Language> {
        let first = content.lines().next()?;
        let rest = first.strip_prefix("#!")?.trim();
        let mut words = rest.split_whitespace();
        let mut command = base_name(words.next()?);
        if command == "env" {
            // Skip options and `NAME=value` assignments: `env -S python3 -u`.
            command = base_name(words.find(|w| !w.starts_with('-') && !w.contains('='))?);
        }
        // `python3.12` -> `python`, `bash5` -> `bash`.
        let stem = command.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
        match stem {
            "python" | "pypy" => Some(Language::Python),
            "node" | "nodejs" | "deno" | "bun" => Some(Language::JavaScript),
            "ts-node" => Some(Language::TypeScript),
            "ruby" => Some(Language::Ruby),
            "sh" | "bash" | "zsh" | "dash" | "ash" | "ksh" | "mksh" => Some(Language::Bash),
            _ => None,
        }
    }

    /// The language a modeline names, looked for in the first and last five lines: Vim
    /// (`vim: set ft=python :`, `vi: syntax=sh`) and Emacs (`-*- mode: ruby -*-`, `-*- python -*-`).
    pub fn from_modeline(content: &str) -> Option<Language> {
        let lines: Vec<&str> = content.lines().collect();
        let head = lines.iter().take(5);
        let tail = lines.iter().skip(5).rev().take(5);
        for line in head.chain(tail) {
            // Modelines are short; do not scan megabyte-long minified lines.
            if line.len() > 500 {
                continue;
            }
            if let Some(language) = emacs_modeline(line).or_else(|| vim_modeline(line)) {
                return Some(language);
            }
        }
        None
    }
}

/// Detect a language from everything known: an explicit modeline wins, then the file name, then the
/// shebang line.
pub fn detect(file_name: Option<&str>, content: &str) -> Option<Language> {
    Language::from_modeline(content)
        .or_else(|| file_name.and_then(Language::from_file_name))
        .or_else(|| Language::from_shebang(content))
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn emacs_modeline(line: &str) -> Option<Language> {
    let start = line.find("-*-")? + 3;
    let end = start + line[start..].find("-*-")?;
    let body = line[start..end].trim();
    if !body.contains(':') {
        return Language::from_name(body);
    }
    body.split(';').find_map(|part| {
        let (key, value) = part.split_once(':')?;
        key.trim()
            .eq_ignore_ascii_case("mode")
            .then(|| Language::from_name(value))
            .flatten()
    })
}

fn vim_modeline(line: &str) -> Option<Language> {
    let at = ["vim:", "vi:", "ex:", "Vim:"]
        .iter()
        .filter_map(|marker| line.find(marker).map(|i| i + marker.len()))
        .min()?;
    line[at..]
        .split(|c: char| c.is_whitespace() || c == ':' || c == ',')
        .find_map(|option| {
            let (key, value) = option.split_once('=')?;
            matches!(key, "ft" | "filetype" | "syntax" | "syn")
                .then(|| Language::from_name(value))
                .flatten()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names() {
        assert_eq!(Language::from_file_name("src/main.rs"), Some(Language::Rust));
        assert_eq!(Language::from_file_name("A.PY"), Some(Language::Python));
        assert_eq!(Language::from_file_name("x.test.tsx"), Some(Language::Tsx));
        assert_eq!(Language::from_file_name("Cargo.lock"), Some(Language::Toml));
        assert_eq!(Language::from_file_name("dir/PKGBUILD"), Some(Language::Bash));
        assert_eq!(Language::from_file_name(".rs"), None);
        assert_eq!(Language::from_file_name("README"), None);
        assert_eq!(Language::from_file_name("a.unknown"), None);
    }

    #[test]
    fn shebangs() {
        let cases = [
            ("#!/usr/bin/env python3\nprint(1)", Some(Language::Python)),
            ("#!/usr/bin/python3.12", Some(Language::Python)),
            ("#!/bin/bash -e\n", Some(Language::Bash)),
            ("#!/usr/bin/env -S node --flag", Some(Language::JavaScript)),
            ("#!/usr/bin/env FOO=1 ruby", Some(Language::Ruby)),
            ("#!/bin/sh", Some(Language::Bash)),
            ("#!/usr/bin/perl", None),
            ("no shebang", None),
            ("\n#!/bin/sh", None),
        ];
        for (text, expected) in cases {
            assert_eq!(Language::from_shebang(text), expected, "{text:?}");
        }
    }

    #[test]
    fn modelines() {
        assert_eq!(
            Language::from_modeline("# vim: set ft=python sw=4:\n"),
            Some(Language::Python)
        );
        assert_eq!(Language::from_modeline("// vi: syntax=go"), Some(Language::Go));
        assert_eq!(
            Language::from_modeline("# -*- mode: ruby; coding: utf-8 -*-"),
            Some(Language::Ruby)
        );
        assert_eq!(
            Language::from_modeline("# -*- python -*-"),
            Some(Language::Python)
        );
        // In the last lines too.
        let text = format!("{}\n# vim: ft=yaml", "x\n".repeat(20));
        assert_eq!(Language::from_modeline(&text), Some(Language::Yaml));
        // Not in the middle of a long file.
        let middle = format!("{}# vim: ft=yaml\n{}", "x\n".repeat(20), "y\n".repeat(20));
        assert_eq!(Language::from_modeline(&middle), None);
        assert_eq!(Language::from_modeline("# vim: ft=nosuchlang"), None);
    }

    #[test]
    fn detection_order() {
        // Modeline beats the name, the name beats the shebang.
        assert_eq!(detect(Some("x.py"), "# vim: ft=ruby\n"), Some(Language::Ruby));
        assert_eq!(detect(Some("x.py"), "#!/bin/bash\n"), Some(Language::Python));
        assert_eq!(detect(Some("script"), "#!/bin/bash\n"), Some(Language::Bash));
        assert_eq!(detect(None, "plain"), None);
    }

    #[test]
    fn names_round_trip() {
        for language in Language::ALL {
            assert_eq!(Language::from_name(language.name()), Some(language));
        }
        assert_eq!(Language::from_name("RS"), Some(Language::Rust));
    }
}
