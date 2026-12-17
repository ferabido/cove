//! Static catalogs and public facts about the instance (E09.16): the `.gitignore` and license templates and
//! the label sets a repository can start with (the same data the repository creation uses), and the
//! NodeInfo summary. Nothing here needs a permission: it is the same for everyone and holds no user data
//! except the counts of NodeInfo.

use serde::Serialize;

use crate::ctx::Ctx;
use crate::error::Error;

/// A label of a label set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct LabelTemplate {
    /// The name.
    pub name: &'static str,
    /// The color, six hex digits without `#`.
    pub color: &'static str,
    /// What it is for.
    pub description: &'static str,
    /// Only one label of the prefix before `/` may be set at a time.
    pub exclusive: bool,
}

const fn label(name: &'static str, color: &'static str, description: &'static str) -> LabelTemplate {
    LabelTemplate {
        name,
        color,
        description,
        exclusive: true,
    }
}

/// The small label set: kinds and priorities. Written for this project.
const DEFAULT_LABELS: &[LabelTemplate] = &[
    label("Kind/Bug", "ee0701", "Something does not work as intended"),
    label("Kind/Feature", "9c27b0", "A new capability"),
    label(
        "Kind/Enhancement",
        "84b6eb",
        "An improvement of something that exists",
    ),
    label(
        "Kind/Documentation",
        "37474f",
        "Documentation is missing or wrong",
    ),
    label("Priority/High", "e11d21", "Should be done soon"),
    label("Priority/Medium", "e6a700", "Normal priority"),
    label("Priority/Low", "0e8a16", "Can wait"),
];

/// The larger label set: kinds, priorities, the review state and the state of the work.
const ADVANCED_LABELS: &[LabelTemplate] = &[
    label("Kind/Bug", "ee0701", "Something does not work as intended"),
    label("Kind/Feature", "9c27b0", "A new capability"),
    label(
        "Kind/Enhancement",
        "84b6eb",
        "An improvement of something that exists",
    ),
    label(
        "Kind/Documentation",
        "37474f",
        "Documentation is missing or wrong",
    ),
    label("Kind/Security", "ee0701", "Concerns the security of the software"),
    label("Kind/Testing", "795548", "Concerns tests"),
    label("Priority/Critical", "b60205", "Needs to be fixed at once"),
    label("Priority/High", "e11d21", "Should be done soon"),
    label("Priority/Medium", "e6a700", "Normal priority"),
    label("Priority/Low", "0e8a16", "Can wait"),
    label("Reviewed/Confirmed", "795548", "The problem or idea is confirmed"),
    label("Reviewed/Duplicate", "616161", "Already reported elsewhere"),
    label("Reviewed/Invalid", "616161", "Not valid, or not reproducible"),
    label("Reviewed/Wont Fix", "616161", "Will not be worked on"),
    label("Status/Blocked", "880e4f", "Waits for something else"),
    label("Status/Need More Info", "424242", "More information is needed"),
    label("Status/Abandoned", "616161", "Nobody works on it any more"),
];

/// The names of the label sets.
#[must_use]
pub fn label_template_names() -> Vec<&'static str> {
    vec!["Default", "Advanced"]
}

/// A label set by name (case does not matter).
#[must_use]
pub fn label_template(name: &str) -> Option<&'static [LabelTemplate]> {
    match name.to_ascii_lowercase().as_str() {
        "default" => Some(DEFAULT_LABELS),
        "advanced" => Some(ADVANCED_LABELS),
        _ => None,
    }
}

/// The names of the `.gitignore` templates.
#[must_use]
pub fn gitignore_template_names() -> Vec<&'static str> {
    crate::code_write::init_templates().gitignore
}

/// A `.gitignore` template: its name and text.
#[must_use]
pub fn gitignore_template(name: &str) -> Option<(&'static str, &'static str)> {
    crate::code_write::gitignore_template(name)
}

/// A license template as listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct LicenseEntry {
    /// The SPDX id.
    pub key: &'static str,
    /// The name.
    pub name: &'static str,
}

/// The license templates.
#[must_use]
pub fn license_templates() -> Vec<LicenseEntry> {
    crate::code_write::init_templates()
        .licenses
        .into_iter()
        .map(|l| LicenseEntry {
            key: l.spdx,
            name: l.name,
        })
        .collect()
}

/// A license template with its text (`{year}` and `{holder}` are still in it).
#[must_use]
pub fn license_template(key: &str) -> Option<(LicenseEntry, &'static str)> {
    crate::code_write::license_template(key).map(|(key, name, text)| (LicenseEntry { key, name }, text))
}

/// What NodeInfo tells about the instance.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct NodeInfo {
    /// The version of the program.
    pub version: &'static str,
    /// Whether anyone may register without an administrator.
    pub open_registrations: bool,
    /// Accounts of people.
    pub users: u64,
    /// Repositories.
    pub repositories: u64,
    /// Issues and pull requests.
    pub issues: u64,
}

/// The NodeInfo summary: public by nature (as the version is).
///
/// Errors: `Internal` when the database fails.
pub async fn node_info(ctx: &Ctx) -> Result<NodeInfo, Error> {
    let counts = cove_store::system::counts(ctx.store()).await?;
    Ok(NodeInfo {
        version: crate::system::VERSION,
        open_registrations: crate::users::registration_policy(ctx) == crate::users::RegistrationPolicy::Open,
        users: counts.users,
        repositories: counts.repositories,
        issues: counts.issues,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_are_found_by_any_case() {
        assert!(gitignore_template("rust").is_some());
        assert!(license_template("mit").is_some());
        assert!(label_template("ADVANCED").unwrap().len() > label_template("default").unwrap().len());
        assert!(label_template("nope").is_none());
        assert!(license_templates().iter().any(|l| l.key == "MIT"));
    }

    #[test]
    fn exclusive_labels_have_a_scope() {
        for set in [DEFAULT_LABELS, ADVANCED_LABELS] {
            for l in set {
                assert!(l.name.contains('/'), "{}", l.name);
                assert_eq!(l.color.len(), 6);
            }
        }
    }
}
