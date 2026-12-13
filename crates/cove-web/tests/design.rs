//! Checks of the design system in `assets/` (E08.1): every custom property used is defined, the icon
//! sprite holds exactly the icons the gallery shows, the colour pairs meet WCAG AA in both themes and the
//! core style stays inside its budget.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn assets() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("assets")
}

fn read(rel: &str) -> String {
    let path = assets().join(rel);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// Every CSS file under `assets/css`, sorted by name.
fn css_files() -> Vec<(String, String)> {
    let mut files: Vec<(String, String)> = fs::read_dir(assets().join("css"))
        .expect("assets/css exists")
        .map(|entry| entry.expect("directory entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "css"))
        .map(|path| {
            let name = path
                .file_name()
                .expect("file name")
                .to_string_lossy()
                .into_owned();
            let text = fs::read_to_string(&path).expect("read css");
            (name, strip_comments(&text))
        })
        .collect();
    files.sort();
    files
}

fn strip_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        match rest[start + 2..].find("*/") {
            Some(end) => rest = &rest[start + 2 + end + 2..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

/// The custom property names (`--name`) used in `var(--name…)`.
fn used_properties(text: &str) -> BTreeSet<String> {
    let mut used = BTreeSet::new();
    let mut rest = text;
    while let Some(pos) = rest.find("var(") {
        let after = rest[pos + 4..].trim_start();
        let len = after.bytes().take_while(|&b| is_ident_byte(b)).count();
        let name = &after[..len];
        assert!(
            name.starts_with("--"),
            "var() without a custom property: var({after:.20}"
        );
        used.insert(name.to_owned());
        rest = &rest[pos + 4..];
    }
    used
}

/// The custom property names defined as `--name: value`.
fn defined_properties(text: &str) -> BTreeSet<String> {
    let bytes = text.as_bytes();
    let mut defined = BTreeSet::new();
    let mut i = 0;
    while let Some(pos) = text[i..].find("--") {
        let start = i + pos;
        let before_ok = start == 0 || matches!(bytes[start - 1], b'{' | b';' | b' ' | b'\n' | b'\t' | b'"');
        let len = bytes[start..].iter().take_while(|&&b| is_ident_byte(b)).count();
        let after = text[start + len..].trim_start();
        if before_ok && len > 2 && after.starts_with(':') {
            defined.insert(text[start..start + len].to_owned());
        }
        i = start + len.max(2);
    }
    defined
}

#[test]
fn every_custom_property_used_is_defined() {
    let files = css_files();
    assert!(
        files.iter().any(|(name, _)| name == "tokens.css"),
        "tokens.css exists"
    );
    let gallery = read("gallery.html");
    let defined: BTreeSet<String> = files
        .iter()
        .flat_map(|(_, text)| defined_properties(text))
        .chain(defined_properties(&gallery))
        .collect();
    let mut missing = Vec::new();
    for (name, text) in files
        .iter()
        .map(|(n, t)| (n.as_str(), t.as_str()))
        .chain([("gallery.html", gallery.as_str())])
    {
        for property in used_properties(text) {
            if !defined.contains(&property) {
                missing.push(format!("{name}: {property}"));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "custom properties used but never defined:\n{}",
        missing.join("\n")
    );
    // The design tokens themselves are only defined in tokens.css.
    let tokens = defined_properties(&files.iter().find(|(n, _)| n == "tokens.css").expect("tokens").1);
    for prefix in [
        "--color-",
        "--space-",
        "--text-",
        "--radius-",
        "--shadow-",
        "--duration-",
        "--font-",
    ] {
        assert!(
            tokens.iter().any(|t| t.starts_with(prefix)),
            "tokens.css defines {prefix}*"
        );
    }
}

/// Icon ids in `href="icons/sprite.svg#i-…"` of the gallery.
fn gallery_icons() -> BTreeSet<String> {
    let gallery = read("gallery.html");
    let marker = "icons/sprite.svg#";
    let mut icons = BTreeSet::new();
    let mut rest = gallery.as_str();
    while let Some(pos) = rest.find(marker) {
        let after = &rest[pos + marker.len()..];
        let len = after.bytes().take_while(|&b| is_ident_byte(b)).count();
        icons.insert(after[..len].to_owned());
        rest = &after[len..];
    }
    icons
}

/// Symbol ids of the sprite.
fn sprite_symbols() -> BTreeSet<String> {
    let sprite = read("icons/sprite.svg");
    let marker = "<symbol id=\"";
    let mut symbols = BTreeSet::new();
    let mut rest = sprite.as_str();
    while let Some(pos) = rest.find(marker) {
        let after = &rest[pos + marker.len()..];
        let end = after.find('"').expect("closing quote of the symbol id");
        assert!(
            symbols.insert(after[..end].to_owned()),
            "duplicate symbol {}",
            &after[..end]
        );
        rest = &after[end..];
    }
    symbols
}

#[test]
fn sprite_holds_every_icon_of_the_gallery_and_no_other() {
    let used = gallery_icons();
    let symbols = sprite_symbols();
    assert!(!used.is_empty(), "the gallery shows icons");
    let missing: Vec<_> = used.difference(&symbols).collect();
    assert!(
        missing.is_empty(),
        "icons referenced by the gallery but missing in the sprite: {missing:?}"
    );
    // The sprite holds only icons in use; the gallery's icon grid lists every one of them.
    let unshown: Vec<_> = symbols.difference(&used).collect();
    assert!(
        unshown.is_empty(),
        "sprite icons the gallery does not show: {unshown:?}"
    );
    for symbol in &symbols {
        assert!(symbol.starts_with("i-"), "symbol ids start with i-: {symbol}");
    }
}

#[test]
fn gallery_shows_both_themes_and_uses_the_styles() {
    let gallery = read("gallery.html");
    for needle in [
        "data-theme=\"light\"",
        "data-theme=\"dark\"",
        "href=\"css/tokens.css\"",
        "href=\"css/base.css\"",
        "href=\"css/components.css\"",
    ] {
        assert!(gallery.contains(needle), "gallery.html contains {needle}");
    }
    assert!(!gallery.contains("<script"), "the gallery needs no script");
    assert!(
        !gallery.contains("style=\""),
        "no inline styles (content security policy)"
    );
    // Every component class of the issue appears in the gallery.
    for class in [
        "app-header",
        "app-nav",
        "app-footer",
        "btn",
        "input",
        "select",
        "textarea",
        "check",
        "field-error",
        "table",
        "tabs",
        "menu-panel",
        "dialog",
        "toast",
        "avatar",
        "badge",
        "pagination",
        "empty",
        "code-block",
        "alert",
    ] {
        assert!(
            gallery.contains(&format!("class=\"{class}"))
                || gallery.contains(&format!(" {class}\""))
                || gallery.contains(&format!(" {class} ")),
            "gallery shows .{class}"
        );
    }
}

/// `--name: light-dark(#rrggbb, #rrggbb)` pairs of tokens.css.
fn colour_tokens() -> Vec<(String, [f64; 2])> {
    let tokens = strip_comments(&read("css/tokens.css"));
    let mut out = Vec::new();
    for line in tokens.lines() {
        let line = line.trim();
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let Some(args) = value
            .trim()
            .strip_prefix("light-dark(")
            .and_then(|v| v.strip_suffix(");"))
        else {
            continue;
        };
        let Some((light, dark)) = args.split_once(',') else {
            continue;
        };
        let (light, dark) = (light.trim(), dark.trim());
        if light.starts_with('#') && dark.starts_with('#') {
            out.push((name.trim().to_owned(), [luminance(light), luminance(dark)]));
        }
    }
    out
}

fn luminance(hex: &str) -> f64 {
    assert_eq!(hex.len(), 7, "colour as #rrggbb: {hex}");
    let channel = |i: usize| {
        let c = f64::from(u8::from_str_radix(&hex[i..i + 2], 16).expect("hex digit")) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5)
}

#[test]
fn colour_pairs_meet_wcag_aa_in_both_themes() {
    let tokens = colour_tokens();
    let get = |name: &str| {
        tokens
            .iter()
            .find(|(n, _)| n == &format!("--color-{name}"))
            .unwrap_or_else(|| panic!("--color-{name} is a light-dark() hex pair"))
            .1
    };
    // Text: 4.5:1. Non-text (focus ring, input borders, state fills next to text): 3:1.
    let mut pairs: Vec<(&str, &str, f64)> = Vec::new();
    for fg in [
        "text",
        "text-muted",
        "text-subtle",
        "accent-text",
        "success-text",
        "warning-text",
        "danger-text",
    ] {
        for bg in ["canvas", "surface", "surface-raised", "inset", "hover"] {
            pairs.push((fg, bg, 4.5));
        }
    }
    pairs.extend([
        ("accent-fg", "accent", 4.5),
        ("accent-fg", "accent-hover", 4.5),
        ("danger-fg", "danger", 4.5),
        ("danger-fg", "danger-hover", 4.5),
        ("accent-text", "accent-soft", 4.5),
        ("success-text", "success-soft", 4.5),
        ("warning-text", "warning-soft", 4.5),
        ("danger-text", "danger-soft", 4.5),
        ("done", "done-soft", 4.5),
        ("done", "surface", 4.5),
        ("text", "selected", 4.5),
        ("text", "code-bg", 4.5),
        ("text", "code-inline-bg", 4.5),
        ("text", "accent-soft", 4.5),
        ("text", "success-soft", 4.5),
        ("text", "warning-soft", 4.5),
        ("text", "danger-soft", 4.5),
        ("focus", "surface", 3.0),
        ("focus", "canvas", 3.0),
        ("border-input", "surface", 3.0),
        ("accent", "surface", 3.0),
        ("success", "surface", 3.0),
        ("warning", "surface", 3.0),
        ("danger", "surface", 3.0),
    ]);
    let mut failures = Vec::new();
    for (fg, bg, min) in pairs {
        for (theme, i) in [("light", 0), ("dark", 1)] {
            let (a, b) = (get(fg)[i], get(bg)[i]);
            let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
            if ratio < min {
                failures.push(format!("{theme}: {fg} on {bg} is {ratio:.2}:1, needs {min}:1"));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "contrast below WCAG AA:\n{}",
        failures.join("\n")
    );
}

#[test]
fn core_style_stays_inside_its_budget() {
    // Budget (docs/concept/05-web-ui.md): core style under 30 KB compressed. CSS compresses at least
    // fourfold, so 120 KB uncompressed is a safe bound without a compressor in the test.
    let size: usize = ["css/tokens.css", "css/base.css", "css/components.css"]
        .iter()
        .map(|f| read(f).len())
        .sum();
    assert!(size < 120 * 1024, "core CSS is {size} bytes");
    // Motion respects the user's choice.
    let tokens = read("css/tokens.css");
    assert!(tokens.contains("prefers-reduced-motion: reduce"));
    assert!(tokens.contains("[data-theme=\"dark\"]") && tokens.contains("[data-theme=\"light\"]"));
}
