//! Repository initialization (E07.10): the first commit of an empty repository with a README, `.gitignore`
//! templates, a license and a chosen default branch name.

use serde::Serialize;

use super::commit::{CommitFiles, CommitOutcome, CommitResult, ExpectedFile, FileData, FileOp, commit_files};
use super::{GIT_TIMEOUT, authorize_write, commit_identity};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, FieldError, codes as base_codes};
use crate::repos::{self, RepoRef, UpdateRepository};

/// The `.gitignore` templates: a name and the text. Written for this project.
const GITIGNORE: &[(&str, &str)] = &[
    ("C", include_str!("templates/gitignore/C.gitignore")),
    ("C++", include_str!("templates/gitignore/C++.gitignore")),
    ("CSharp", include_str!("templates/gitignore/CSharp.gitignore")),
    ("Godot", include_str!("templates/gitignore/Godot.gitignore")),
    ("Go", include_str!("templates/gitignore/Go.gitignore")),
    ("Java", include_str!("templates/gitignore/Java.gitignore")),
    (
        "JetBrains",
        include_str!("templates/gitignore/JetBrains.gitignore"),
    ),
    ("Linux", include_str!("templates/gitignore/Linux.gitignore")),
    ("macOS", include_str!("templates/gitignore/macOS.gitignore")),
    ("Node", include_str!("templates/gitignore/Node.gitignore")),
    ("Python", include_str!("templates/gitignore/Python.gitignore")),
    ("Rust", include_str!("templates/gitignore/Rust.gitignore")),
    ("Unity", include_str!("templates/gitignore/Unity.gitignore")),
    (
        "VisualStudioCode",
        include_str!("templates/gitignore/VisualStudioCode.gitignore"),
    ),
    ("Windows", include_str!("templates/gitignore/Windows.gitignore")),
];

/// The license templates: SPDX id, name, text. `{year}` and `{holder}` are replaced where they appear.
const LICENSES: &[(&str, &str, &str)] = &[
    (
        "Apache-2.0",
        "Apache License 2.0",
        include_str!("templates/license/Apache-2.0.txt"),
    ),
    (
        "BSD-2-Clause",
        "BSD 2-Clause License",
        include_str!("templates/license/BSD-2-Clause.txt"),
    ),
    (
        "BSD-3-Clause",
        "BSD 3-Clause License",
        include_str!("templates/license/BSD-3-Clause.txt"),
    ),
    (
        "CC0-1.0",
        "Creative Commons Zero v1.0 Universal",
        include_str!("templates/license/CC0-1.0.txt"),
    ),
    ("ISC", "ISC License", include_str!("templates/license/ISC.txt")),
    ("MIT", "MIT License", include_str!("templates/license/MIT.txt")),
    (
        "MPL-2.0",
        "Mozilla Public License 2.0",
        include_str!("templates/license/MPL-2.0.txt"),
    ),
    (
        "Unlicense",
        "The Unlicense",
        include_str!("templates/license/Unlicense.txt"),
    ),
];

/// The longest copyright holder accepted.
const MAX_HOLDER: usize = 200;

/// A license template.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LicenseTemplate {
    /// The SPDX identifier (`MIT`).
    pub spdx: &'static str,
    /// The name (`MIT License`).
    pub name: &'static str,
}

/// The templates [`initialize_repository`] knows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InitTemplates {
    /// The `.gitignore` template names.
    pub gitignore: Vec<&'static str>,
    /// The license templates.
    pub licenses: Vec<LicenseTemplate>,
}

/// The names of the embedded templates (static data: no permission needed).
#[must_use]
pub fn init_templates() -> InitTemplates {
    InitTemplates {
        gitignore: GITIGNORE.iter().map(|(name, _)| *name).collect(),
        licenses: LICENSES
            .iter()
            .map(|(spdx, name, _)| LicenseTemplate { spdx, name })
            .collect(),
    }
}

/// The text of a `.gitignore` template by name (exact, case does not matter).
#[must_use]
pub fn gitignore_template(name: &str) -> Option<(&'static str, &'static str)> {
    GITIGNORE
        .iter()
        .find(|(known, _)| known.eq_ignore_ascii_case(name))
        .map(|(known, text)| (*known, *text))
}

/// A license template by SPDX id (case does not matter): its id, name and text (`{year}` and `{holder}` are
/// still in it).
#[must_use]
pub fn license_template(spdx: &str) -> Option<(&'static str, &'static str, &'static str)> {
    LICENSES
        .iter()
        .find(|(known, _, _)| known.eq_ignore_ascii_case(spdx))
        .map(|(known, name, text)| (*known, *name, *text))
}

/// The first commit of a repository without commits.
#[derive(Clone, Debug)]
pub struct InitializeRepository {
    /// The repository.
    pub repo: RepoRef,
    /// Write a `README.md` with the repository's name and description.
    pub readme: bool,
    /// `.gitignore` templates by name (see [`init_templates`]); several are joined in the order given.
    pub gitignore: Vec<String>,
    /// A license template by SPDX id (case does not matter): written to `LICENSE`.
    pub license: Option<String>,
    /// The holder named in the license (default: the acting user's name).
    pub copyright_holder: Option<String>,
    /// The name of the default branch to start (default: the repository's default branch). A different one
    /// changes the repository's default branch and needs admin access.
    pub default_branch: Option<String>,
    /// The commit message (default: `Initial commit`).
    pub message: Option<String>,
}

/// The initial commit and the default branch it made.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InitializeResult {
    /// The commit.
    pub commit: CommitResult,
    /// The files it holds, in the order written.
    pub files: Vec<String>,
}

/// Makes the first commit of an empty repository: `README.md`, `.gitignore`, `LICENSE`. At least one of
/// them is needed. The commit is a root commit on the default branch, authored by the actor, and counts as
/// the first push.
///
/// Errors: the access check as for [`commit_files`]; `Conflict` [`NOT_EMPTY`](super::codes::NOT_EMPTY)
/// when the repository has commits; `Invalid` on `readme` (`required`: nothing to write), `gitignore`
/// (`unknown`), `license` (`unknown`), `copyright_holder` (`too_long`, `invalid`), `default_branch`
/// (`invalid`), `message`; `Forbidden` when a different default branch is asked for without admin access.
pub async fn initialize_repository(
    ctx: &Ctx,
    actor: &Actor,
    input: InitializeRepository,
) -> Result<InitializeResult, Error> {
    let (repository, _) = authorize_write(ctx, actor, input.repo.clone()).await?;

    let mut fields: Vec<FieldError> = Vec::new();
    if !input.readme && input.gitignore.is_empty() && input.license.is_none() {
        fields.push(FieldError::new("readme", base_codes::REQUIRED));
    }
    let mut ignore_texts = Vec::new();
    for (n, name) in input.gitignore.iter().enumerate() {
        match GITIGNORE
            .iter()
            .find(|(known, _)| known.eq_ignore_ascii_case(name))
        {
            Some((known, text)) => ignore_texts.push((*known, *text)),
            None => fields.push(FieldError::new(format!("gitignore[{n}]"), base_codes::UNKNOWN)),
        }
    }
    let license = match &input.license {
        Some(spdx) => match LICENSES
            .iter()
            .find(|(known, ..)| known.eq_ignore_ascii_case(spdx))
        {
            Some(found) => Some(found),
            None => {
                fields.push(FieldError::new("license", base_codes::UNKNOWN));
                None
            }
        },
        None => None,
    };
    if let Some(holder) = &input.copyright_holder
        && (holder.trim().is_empty() || holder.chars().any(char::is_control))
    {
        fields.push(FieldError::new("copyright_holder", base_codes::INVALID));
    } else if let Some(holder) = &input.copyright_holder
        && holder.len() > MAX_HOLDER
    {
        fields.push(FieldError::new("copyright_holder", base_codes::TOO_LONG));
    }
    let branch = input
        .default_branch
        .clone()
        .unwrap_or_else(|| repository.default_branch.clone());
    if let Err(code) = crate::repos::rules::check_branch(&branch) {
        fields.push(FieldError::new("default_branch", code));
    }
    if !fields.is_empty() {
        return Err(Error::Invalid { fields });
    }

    let facts = ctx
        .repos()
        .facts(repository.id.get(), library_deadline(GIT_TIMEOUT))
        .await
        .map_err(|e| crate::code::git_error(repository.id, "initialize_repository", e))?;
    if !facts.empty {
        return Err(Error::conflict(super::codes::NOT_EMPTY));
    }

    // A different default branch is a repository setting: it needs admin access. The repository has no
    // branches, so any valid name is accepted.
    if branch != repository.default_branch {
        let mut change = UpdateRepository::of(input.repo.clone());
        change.default_branch = Some(branch.clone());
        repos::update_repository(ctx, actor, change).await?;
    }

    let identity = commit_identity(ctx, actor).await?;
    let year = year_of(identity.seconds);
    let holder = input
        .copyright_holder
        .as_deref()
        .map_or_else(|| identity.name.clone(), |h| h.trim().to_owned());

    let mut files = Vec::new();
    let mut ops = Vec::new();
    let mut add = |path: &str, text: String| {
        files.push(path.to_owned());
        ops.push(FileOp::Write {
            path: path.to_owned(),
            content: FileData::Text(text),
            mode: None,
            expect: ExpectedFile::Absent,
        });
    };
    if input.readme {
        add("README.md", readme(&repository.name, &repository.description));
    }
    if !ignore_texts.is_empty() {
        add(".gitignore", gitignore(&ignore_texts));
    }
    if let Some((_, _, text)) = license {
        add(
            "LICENSE",
            text.replace("{year}", &year.to_string())
                .replace("{holder}", &holder),
        );
    }

    let commit = CommitFiles {
        repo: input.repo,
        branch,
        create_branch: true,
        start: None,
        expected_tip: None,
        files: ops,
        message: input.message.unwrap_or_else(|| "Initial commit".to_owned()),
        signoff: false,
        allow_empty: false,
    };
    match commit_files(ctx, actor, commit).await? {
        CommitOutcome::Committed(commit) => Ok(InitializeResult { commit, files }),
        CommitOutcome::Conflicts(_) => Err(Error::conflict(super::codes::NOT_EMPTY)),
    }
}

/// What a new repository starts with (E07.30): the options of the "new repository" form and of
/// `auto_init` in the REST API.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepositoryInit {
    /// Write a `README.md`.
    pub readme: bool,
    /// `.gitignore` templates by name (see [`init_templates`]).
    pub gitignore: Vec<String>,
    /// A license template by SPDX id.
    pub license: Option<String>,
}

impl RepositoryInit {
    /// Nothing is asked for: the repository stays empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.readme && self.gitignore.is_empty() && self.license.is_none()
    }
}

/// Creates a repository and, when `init` asks for something, its first commit (E07.30). The options are
/// checked **before** the repository is created, so a mistake in them leaves nothing behind; when the
/// commit still fails, the new (empty) repository is deleted again. The default branch of `input` is the
/// branch of the first commit.
///
/// Errors: those of [`repos::create_repository`] and [`initialize_repository`] (`Invalid` on `gitignore[n]`
/// and `license`: `unknown`).
pub async fn create_initialized_repository(
    ctx: &Ctx,
    actor: &Actor,
    input: repos::CreateRepository,
    init: RepositoryInit,
) -> Result<repos::Repository, Error> {
    if init.is_empty() {
        return repos::create_repository(ctx, actor, input).await;
    }
    let mut fields = Vec::new();
    for (n, name) in init.gitignore.iter().enumerate() {
        if !GITIGNORE
            .iter()
            .any(|(known, _)| known.eq_ignore_ascii_case(name))
        {
            fields.push(FieldError::new(format!("gitignore[{n}]"), base_codes::UNKNOWN));
        }
    }
    if let Some(spdx) = &init.license
        && !LICENSES
            .iter()
            .any(|(known, ..)| known.eq_ignore_ascii_case(spdx))
    {
        fields.push(FieldError::new("license", base_codes::UNKNOWN));
    }
    if !fields.is_empty() {
        return Err(Error::Invalid { fields });
    }
    let made = repos::create_repository(ctx, actor, input).await?;
    let request = InitializeRepository {
        repo: RepoRef::Id(made.id),
        readme: init.readme,
        gitignore: init.gitignore,
        license: init.license,
        copyright_holder: None,
        default_branch: None,
        message: None,
    };
    if let Err(error) = initialize_repository(ctx, actor, request).await {
        // Nothing is left behind when the initial commit fails (as Gitea does).
        if let Err(cleanup) = repos::delete_repository(ctx, actor, RepoRef::Id(made.id)).await {
            tracing::warn!(%cleanup, repo = %made.id, "cannot remove the repository whose initial commit failed");
        }
        return Err(error);
    }
    repos::get_repository(ctx, actor, RepoRef::Id(made.id)).await
}

fn readme(name: &str, description: &str) -> String {
    let description = description.trim();
    if description.is_empty() {
        format!("# {name}\n")
    } else {
        format!("# {name}\n\n{description}\n")
    }
}

fn gitignore(templates: &[(&str, &str)]) -> String {
    let mut out = String::new();
    for (n, (name, text)) in templates.iter().enumerate() {
        if n > 0 {
            out.push('\n');
        }
        if templates.len() > 1 {
            out.push_str(&format!("# --- {name} ---\n"));
        }
        out.push_str(text);
        if !text.ends_with('\n') {
            out.push('\n');
        }
    }
    out
}

/// The calendar year (UTC) of a Unix time.
fn year_of(seconds: i64) -> i64 {
    // Days since 1970-01-01 to a civil year (Howard Hinnant's algorithm).
    let days = seconds.div_euclid(86_400) + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_part = (5 * day_of_year + 2) / 153;
    let month = if month_part < 10 {
        month_part + 3
    } else {
        month_part - 9
    };
    year_of_era + era * 400 + i64::from(month <= 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_year_is_computed_from_unix_time() {
        assert_eq!(year_of(0), 1970);
        assert_eq!(year_of(951_782_400), 2000); // 2000-02-29
        assert_eq!(year_of(1_735_689_599), 2024); // 2024-12-31T23:59:59Z
        assert_eq!(year_of(1_735_689_600), 2025);
        assert_eq!(year_of(1_797_163_200), 2026);
    }

    #[test]
    fn every_template_is_there_and_license_markers_resolve() {
        let templates = init_templates();
        assert!(templates.gitignore.contains(&"Rust"));
        assert_eq!(templates.licenses.len(), 8);
        for (spdx, _, text) in LICENSES {
            assert!(!text.trim().is_empty(), "{spdx}");
            if matches!(*spdx, "MIT" | "ISC" | "BSD-2-Clause" | "BSD-3-Clause") {
                assert!(text.contains("{year}") && text.contains("{holder}"), "{spdx}");
            }
        }
        for (name, text) in GITIGNORE {
            assert!(text.ends_with('\n') && !text.contains("\r"), "{name}");
        }
    }
}

/// The SPDX id and text of every license template, for the detection of a repository's license.
pub(crate) fn license_texts() -> impl Iterator<Item = (&'static str, &'static str)> {
    LICENSES.iter().map(|(spdx, _, text)| (*spdx, *text))
}
