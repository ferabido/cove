//! The built-in tools, by toolset. Each toolset module has a `register` function that adds its tools to
//! a [`Registry`]; [`registry`] is the registry the server serves.

pub mod actions;
pub mod activity;
pub mod admin;
pub mod applications;
pub mod attachments;
pub mod auth_sources;
pub mod code;
pub mod code_write;
pub mod collaborators;
pub mod deploy_keys;
pub mod discovery;
pub mod forks;
pub mod hooks;
pub mod instance;
pub mod issue_extras;
pub mod issue_history;
pub mod issue_planning;
pub mod issue_templates;
pub mod issues;
pub mod jobs;
pub mod lfs;
pub mod mail;
pub mod migrate;
pub mod mirrors;
pub mod notifications;
pub mod oidc;
pub mod operations;
pub mod orgs;
pub mod packages;
pub mod projects;
pub mod protection;
pub mod pull_extras;
pub mod pulls;
pub mod releases;
pub mod repositories;
pub mod reviews;
pub mod search;
pub mod security_log;
pub mod sessions;
pub mod settings;
mod shared;
pub mod signing;
pub mod social;
pub mod ssh_keys;
pub mod stars;
pub mod surface;
pub mod teams;
pub mod tokens;
pub mod transfers;
pub mod user_surface;
pub mod users;
pub mod wiki;

use crate::registry::{Registry, Toolset};

/// `instance`: who am I, what is this server, which toolsets exist (E03.5, E03.7). It holds the discovery
/// tools and is always enabled.
pub const INSTANCE: Toolset = Toolset {
    name: "instance",
    title: "Instance",
    description: "The instance and this connection: who you are, what the server offers, which toolsets exist and how to enable them.",
};

/// `users`: user accounts and access tokens (later SSH keys).
pub const USERS: Toolset = Toolset {
    name: "users",
    title: "Users",
    description: "User accounts and access tokens: look up users; create, list and revoke tokens; administrators create, change and disable users.",
};

/// `repositories`: repositories as a whole (E03.7).
pub const REPOSITORIES: Toolset = Toolset {
    name: "repositories",
    title: "Repositories",
    description: "Repositories: list, look up, create, change and delete them.",
};

/// `code`: reading the code of repositories (E07.7).
pub const CODE: Toolset = Toolset {
    name: "code",
    title: "Code",
    description: "Read the code of a repository: branches, tags, directories, files, search, commits, diffs, comparisons and blame, with results sized for a model's context.",
};

/// `releases`: releases, their files, tags without a release and release notes (E15.2).
pub const RELEASES: Toolset = Toolset {
    name: "releases",
    title: "Releases",
    description: "Create and manage releases of a repository: notes, files, drafts, tags without a release, and generated release notes.",
};

/// `wiki`: the wiki of a repository (E17.1).
pub const WIKI: Toolset = Toolset {
    name: "wiki",
    title: "Wiki",
    description: "Read and write the wiki of a repository: list, read, write, rename and delete pages, with checks against concurrent changes.",
};

/// `attachments`: files of issues, pull requests and comments (E15.5).
pub const ATTACHMENTS: Toolset = Toolset {
    name: "attachments",
    title: "Attachments",
    description: "Attach files to issues, pull requests and comments, and list them.",
};

/// `packages`: the package registry (E23.1).
pub const PACKAGES: Toolset = Toolset {
    name: "packages",
    title: "Packages",
    description: "The packages of users and organizations (container images, generic files): list and inspect them, delete versions, link a package to a repository, see storage and set cleanup rules and quotas.",
};

/// `stars`: starring repositories, stargazers and starred lists (E13.6).
pub const STARS: Toolset = Toolset {
    name: "stars",
    title: "Stars",
    description: "Star and unstar repositories, list who starred one and which repositories a user starred.",
};

/// `surface`: the rest of the repository operations of the Gitea surface (E09.16).
pub const SURFACE: Toolset = Toolset {
    name: "surface",
    title: "Repository extras",
    description: "Delete an issue, list who can be assigned or asked to review, the time tracked in a repository and take a review dismissal back.",
};

/// `social`: the activity of people and repositories, following, topics and insights (E17).
pub const SOCIAL: Toolset = Toolset {
    name: "social",
    title: "Activity and social",
    description: "What people do and what repositories show: activity feeds and summaries, the contribution heatmap, following users, topics of repositories and insights.",
};

/// `access`: who may do what with a repository, and its settings that change that (E05.9).
pub const ACCESS: Toolset = Toolset {
    name: "access",
    title: "Access",
    description: "Access to repositories: collaborators and their roles, deploy keys, leaving a repository, changing visibility with a preview of the consequences, archiving.",
};

/// `search`: ranked free-text discovery of repositories and users (E05.9).
pub const SEARCH: Toolset = Toolset {
    name: "search",
    title: "Search",
    description: "Search repositories and users by text, sorted and paged; shows only what you may see.",
};

/// `organizations`: organizations, teams, membership and transfers of repositories (E05.14).
pub const ORGANIZATIONS: Toolset = Toolset {
    name: "organizations",
    title: "Organizations",
    description: "Organizations and teams: create and change organizations, teams with their roles and units, members, the repositories of a team, and transfers of repositories between owners.",
};

/// `issues`: issues, comments, labels and milestones (E10.9).
pub const ISSUES: Toolset = Toolset {
    name: "issues",
    title: "Issues",
    description: "Issues: list, read, open and change them with labels, assignees, milestones and comments; react, pin, lock, set due dates; manage labels and milestones.",
};

/// `projects`: kanban projects of repositories, organizations and users (E21.2).
pub const PROJECTS: Toolset = Toolset {
    name: "projects",
    title: "Projects",
    description: "Kanban projects of repositories, organizations and users: list, read, create, change and delete projects; add, change, move and delete columns; put issues on a board, move and remove cards.",
};

/// `notifications`: the inbox and the watch and subscription controls (E13.2).
pub const NOTIFICATIONS: Toolset = Toolset {
    name: "notifications",
    title: "Notifications",
    description: "Your notification inbox and what you follow: list, count, mark as read and pin notifications; watch repositories at a level; subscribe to or mute issues.",
};

/// `applications`: OAuth clients and the grants users gave them (E03.17).
pub const APPLICATIONS: Toolset = Toolset {
    name: "applications",
    title: "Applications",
    description: "OAuth applications and connected applications: register, change and delete the OAuth clients of a user, an organization or the instance; list and revoke the grants users gave them.",
};

/// `admin`: tools for administrators of the instance; not enabled by default (E03.9).
pub const ADMIN: Toolset = Toolset {
    name: "admin",
    title: "Administration",
    description: "Administration of the instance, for administrators: the audit trail of tool calls and the security log of the instance.",
};

/// `code_write`: committing files, applying patches, branches and tags (E07.12).
pub const CODE_WRITE: Toolset = Toolset {
    name: "code_write",
    title: "Code (write)",
    description: "Write code: commit file changes, apply patches, create and delete branches and tags. Every change is one commit or one reference change authored by you.",
};

/// `pulls`: pull requests (E11.7).
pub const PULLS: Toolset = Toolset {
    name: "pulls",
    title: "Pull requests",
    description: "Pull requests: list and read them with mergeability, commits and diffs; open, change, close and reopen them; merge them with merge, squash, rebase or fast-forward.",
};

/// `reviews`: inline comments, reviews and review requests of pull requests (E11.13).
pub const REVIEWS: Toolset = Toolset {
    name: "reviews",
    title: "Pull request reviews",
    description: "Review pull requests: comment on lines of the diff, submit a review (approve, request changes, comment), answer and resolve threads, request reviewers, and update a pull request's branch.",
};

/// `pulls_advanced`: auto-merge, code owners, suggested changes, revert and cherry-pick, maintainer edits,
/// merge message templates and conflict resolution (E11.28 to E11.35).
pub const PULLS_ADVANCED: Toolset = Toolset {
    name: "pulls_advanced",
    title: "Pull request workflow",
    description: "Go further with pull requests: merge when ready (auto-merge), code owners, suggested changes in reviews, revert and cherry-pick into a new pull request, edits by maintainers and from a fork, default merge messages, and resolving conflicts.",
};

/// The budget of the default tool list, in estimated tokens (docs/concept/03-mcp.md): what `tools/list`
/// of a new session without a toolset choice costs a client with every scope, with the built-in default
/// toolsets (`instance`, `repositories`, `code`, `pulls`, [`cove_core::instance::MCP_DEFAULT_TOOLSETS`];
/// the owner chose them over a small list, E03.21). A test measures it ([`estimated_tokens`]); a new tool
/// in one of them that breaks it belongs in another toolset. Administrators may choose other defaults
/// (the instance setting `mcp_default_toolsets`), and then the size is theirs to watch.
pub const DEFAULT_TOOL_LIST_TOKENS: usize = 45_000;

/// `hooks`: webhooks, commit statuses and the event feed (E12.4, E03.13).
pub const HOOKS: Toolset = Toolset {
    name: "hooks",
    title: "Webhooks and statuses",
    description: "Webhooks and automation: create, change, test and delete webhooks, inspect and redeliver their deliveries; report and read commit statuses with the combined state; follow the event feed of what happens in repositories.",
};

/// `actions`: workflow runs, logs and secrets (E22.12).
pub const ACTIONS: Toolset = Toolset {
    name: "actions",
    title: "Workflows and CI",
    description: "Continuous integration: list and inspect workflow runs and jobs, read and search job logs to find the failing step, start workflows by hand with inputs, cancel and run again; manage the secrets and variables of a repository, an owner or the instance (secret values are never shown).",
};

/// `protection`: protected branches and tags (E11.20).
pub const PROTECTION: Toolset = Toolset {
    name: "protection",
    title: "Branch protection",
    description: "Protect branches and tags: rules by pattern for who may push, force pushes and deletion, approvals, status checks and who may merge; list, create, change and delete them, and explain why a push or merge would be refused.",
};

/// `mirrors`: import by URL, pull mirrors and push mirrors (E18).
pub const MIRRORS: Toolset = Toolset {
    name: "mirrors",
    title: "Mirrors and import",
    description: "Import a repository from a URL; migrate a project with its issues, pull requests and releases from Gitea, Forgejo, Gogs, GitHub or GitLab; keep a repository up to date with a remote (pull mirror: interval, synchronise now, end mirroring); copy a repository to other servers over http or ssh (push mirrors with their own deploy key).",
};

/// `lfs`: Git LFS locks and objects (E19).
pub const LFS: Toolset = Toolset {
    name: "lfs",
    title: "Git LFS",
    description: "Git LFS of a repository: the file locks (list, break a lock), and the stored large objects with their sizes and the quota.",
};

/// The bytes of serialized JSON per token in [`estimated_tokens`], the ratio the output budgets use too
/// (`Budget::DEFAULT`: 24 KiB, about 6,000 tokens).
pub const BYTES_PER_TOKEN: usize = 4;

/// The estimated tokens of `bytes` of serialized JSON (a tool list).
pub fn estimated_tokens(bytes: usize) -> usize {
    bytes.div_ceil(BYTES_PER_TOKEN)
}

/// The toolsets and tools of the server.
pub fn registry() -> Registry {
    let mut registry = Registry::new();
    registry
        .toolset(INSTANCE)
        .toolset(USERS)
        .toolset(REPOSITORIES)
        .toolset(CODE)
        .toolset(STARS)
        .toolset(RELEASES)
        .toolset(ATTACHMENTS)
        .toolset(PACKAGES)
        .toolset(ACCESS)
        .toolset(SEARCH)
        .toolset(ORGANIZATIONS)
        .toolset(ISSUES)
        .toolset(PROJECTS)
        .toolset(NOTIFICATIONS)
        .toolset(APPLICATIONS)
        .toolset(ADMIN)
        .toolset(CODE_WRITE)
        .toolset(PULLS)
        .toolset(REVIEWS)
        .toolset(HOOKS)
        .toolset(PROTECTION)
        .toolset(MIRRORS)
        .toolset(WIKI)
        .toolset(SOCIAL)
        .toolset(PULLS_ADVANCED)
        .toolset(LFS)
        .toolset(ACTIONS)
        .toolset(SURFACE);
    instance::register(&mut registry);
    discovery::register(&mut registry);
    users::register(&mut registry);
    tokens::register(&mut registry);
    sessions::register(&mut registry);
    ssh_keys::register(&mut registry);
    signing::register(&mut registry);
    repositories::register(&mut registry);
    forks::register(&mut registry);
    mirrors::register(&mut registry);
    migrate::register(&mut registry);
    lfs::register(&mut registry);
    code::register(&mut registry);
    stars::register(&mut registry);
    surface::register(&mut registry);
    releases::register(&mut registry);
    attachments::register(&mut registry);
    packages::register(&mut registry);
    collaborators::register(&mut registry);
    deploy_keys::register(&mut registry);
    settings::register(&mut registry);
    search::register(&mut registry);
    orgs::register(&mut registry);
    teams::register(&mut registry);
    transfers::register(&mut registry);
    issues::register(&mut registry);
    issue_planning::register(&mut registry);
    issue_history::register(&mut registry);
    issue_templates::register(&mut registry);
    issue_extras::register(&mut registry);
    projects::register(&mut registry);
    notifications::register(&mut registry);
    applications::register(&mut registry);
    admin::register(&mut registry);
    code_write::register(&mut registry);
    pulls::register(&mut registry);
    pull_extras::register(&mut registry);
    reviews::register(&mut registry);
    hooks::register(&mut registry);
    activity::register(&mut registry);
    social::register(&mut registry);
    protection::register(&mut registry);
    wiki::register(&mut registry);
    actions::register(&mut registry);
    security_log::register(&mut registry);
    jobs::register(&mut registry);
    operations::register(&mut registry);
    mail::register(&mut registry);
    oidc::register(&mut registry);
    auth_sources::register(&mut registry);
    user_surface::register(&mut registry);
    registry
}
