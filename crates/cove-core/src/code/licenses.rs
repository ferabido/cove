//! The license of a repository (E09.16), recognised from its license file against the license
//! templates the server knows (the ones `initialize_repository` writes).
//!
//! The words of the file and of each template are compared as five-word runs; a template is reported when
//! 80 % of its runs (the year and the holder left out) appear in the file.

use std::collections::HashSet;

use super::{ReadFile, read_file};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::repos::RepoRef;

/// The names looked at in the root of the default branch.
const CANDIDATES: &[&str] = &[
    "LICENSE",
    "LICENSE.md",
    "LICENSE.txt",
    "LICENCE",
    "LICENCE.md",
    "COPYING",
    "COPYING.md",
    "UNLICENSE",
    "license",
    "license.md",
    "license.txt",
    "copying",
];
const RUN: usize = 5;
/// The share of a template's runs that must be found.
const THRESHOLD: f64 = 0.8;
const MAX_BYTES: u64 = 256 * 1024;

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn runs(words: &[String]) -> HashSet<String> {
    words.windows(RUN).map(|w| w.join(" ")).collect()
}

/// The SPDX ids of the templates `text` matches.
pub(crate) fn recognise(text: &str) -> Vec<&'static str> {
    let file = runs(&words(text));
    let mut found = Vec::new();
    for (spdx, template) in crate::code_write::init::license_texts() {
        let template = words(&template.replace("{year}", "").replace("{holder}", ""));
        let wanted = runs(&template);
        if wanted.is_empty() {
            continue;
        }
        let hit = wanted.iter().filter(|run| file.contains(*run)).count();
        if hit as f64 / wanted.len() as f64 >= THRESHOLD {
            found.push(spdx);
        }
    }
    found
}

/// The licenses a repository's license file shows, as SPDX ids (empty: none found). Whoever may read the
/// code.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `DeadlineExceeded`.
pub async fn detect_licenses(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<Vec<String>, Error> {
    for name in CANDIDATES {
        let read = read_file(
            ctx,
            actor,
            ReadFile {
                repo: repo.clone(),
                rev: None,
                path: (*name).to_owned(),
                lines: None,
                max_bytes: Some(MAX_BYTES),
            },
        )
        .await;
        match read {
            Ok(content) => {
                if let Some(text) = content.text {
                    return Ok(recognise(&text).into_iter().map(str::to_owned).collect());
                }
            }
            // No such file, or an empty repository.
            Err(Error::Invalid { .. }) => {}
            Err(other) => return Err(other),
        }
    }
    Ok(Vec::new())
}

#[cfg(test)]
mod tests {
    use super::recognise;

    #[test]
    fn a_filled_in_template_is_recognised() {
        let text = crate::code_write::init::license_texts()
            .find(|(spdx, _)| *spdx == "MIT")
            .map(|(_, text)| text.replace("{year}", "2026").replace("{holder}", "Alice"))
            .unwrap();
        assert_eq!(recognise(&text), ["MIT"]);
        assert!(recognise("All rights reserved by nobody in particular.").is_empty());
    }
}
