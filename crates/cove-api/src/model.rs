//! Gitea's JSON shapes, built from what the services return.
//!
//! Conventions (as in Gitea's output): times are RFC 3339 to the second (UTC `Z`, or the offset of a
//! commit's own time zone); a time that is not known is `null`; text fields that are not known are the empty
//! string, never `null`; lists are arrays, never `null`. Fields of Gitea's description the server has no
//! data for (forks, mirrors, a wiki, topics) are left out when Gitea's own output omits them and are the
//! neutral value (`false`, `0`, `[]`) when Gitea always writes them.

use cove_core::repos::{RepoAccess, Repository, Visibility};
use cove_core::users::{Profile, User, UserState};
use cove_core::{Timestamp, UserId};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{API_PREFIX, Api};

/// Builds URLs of the instance.
#[derive(Clone, Debug)]
pub(crate) struct Urls {
    base: String,
}

impl Urls {
    pub(crate) fn new(api: &Api) -> Self {
        Self { base: api.base() }
    }

    /// A page of the web UI: `path` starts with `/`.
    pub(crate) fn html(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    /// An API URL: `path` starts with `/` and is relative to `/api/v1`.
    pub(crate) fn api(&self, path: &str) -> String {
        format!("{}{API_PREFIX}{path}", self.base)
    }

    pub(crate) fn avatar(&self, name: &str) -> String {
        format!("{}/-/avatar/{name}", self.base)
    }
}

/// RFC 3339 to the second, UTC.
pub(crate) fn time(at: Timestamp) -> String {
    let full = at.to_string();
    match full.split_once('.') {
        Some((head, _)) => format!("{head}Z"),
        None => full,
    }
}

/// [`time`] of a time that may be unknown.
pub(crate) fn time_opt(at: Option<Timestamp>) -> Option<String> {
    at.map(time)
}

/// A commit's own time: Unix seconds and the zone's offset in minutes, as `2026-12-16T13:00:00+01:00`.
pub(crate) fn commit_time(seconds: Option<i64>, offset_minutes: i32) -> String {
    let seconds = seconds.unwrap_or(0);
    let local = Timestamp::from_unix_millis((seconds + i64::from(offset_minutes) * 60) * 1000);
    let head = time(local);
    let head = head.trim_end_matches('Z');
    if offset_minutes == 0 {
        return format!("{head}Z");
    }
    let sign = if offset_minutes < 0 { '-' } else { '+' };
    let minutes = offset_minutes.unsigned_abs();
    format!("{head}{sign}{:02}:{:02}", minutes / 60, minutes % 60)
}

/// Gitea's `User`.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct GUser {
    pub(crate) id: i64,
    pub(crate) login: String,
    pub(crate) login_name: String,
    pub(crate) source_id: i64,
    pub(crate) full_name: String,
    pub(crate) email: String,
    pub(crate) avatar_url: String,
    pub(crate) html_url: String,
    pub(crate) language: String,
    pub(crate) is_admin: bool,
    pub(crate) last_login: Option<String>,
    pub(crate) created: Option<String>,
    pub(crate) restricted: bool,
    pub(crate) active: bool,
    pub(crate) prohibit_login: bool,
    pub(crate) location: String,
    pub(crate) website: String,
    pub(crate) description: String,
    pub(crate) visibility: &'static str,
    pub(crate) followers_count: i64,
    pub(crate) following_count: i64,
    pub(crate) starred_repos_count: i64,
}

impl GUser {
    /// A user known by id and name only (the owner of a repository, an author).
    pub(crate) fn basic(urls: &Urls, id: UserId, name: &str) -> Self {
        Self {
            id: id.get(),
            login: name.to_owned(),
            login_name: String::new(),
            source_id: 0,
            full_name: String::new(),
            email: String::new(),
            avatar_url: urls.avatar(name),
            html_url: urls.html(&format!("/{name}")),
            language: String::new(),
            is_admin: false,
            last_login: None,
            created: None,
            restricted: false,
            active: true,
            prohibit_login: false,
            location: String::new(),
            website: String::new(),
            description: String::new(),
            visibility: "public",
            followers_count: 0,
            following_count: 0,
            starred_repos_count: 0,
        }
    }

    /// A user known by id, name and display name (a member, an assignee).
    pub(crate) fn named(urls: &Urls, id: UserId, name: &str, display_name: &str) -> Self {
        let mut out = Self::basic(urls, id, name);
        out.full_name = display_name.to_owned();
        out
    }

    /// From an account the actor may see; the private fields are there when the service gave them.
    pub(crate) fn of(urls: &Urls, user: &User, profile: Option<&Profile>) -> Self {
        let mut out = Self::basic(urls, user.id, &user.name);
        out.full_name = user.display_name.clone();
        out.created = Some(time(user.created_at));
        if let Some(private) = &user.private {
            out.email = private.email.clone();
            out.is_admin = private.is_admin;
            out.active = private.state == UserState::Active;
            out.prohibit_login = private.state == UserState::Disabled;
        }
        if let Some(profile) = profile {
            out.website = profile.website.clone();
            out.description = profile.biography.clone();
        }
        out
    }
}

/// Gitea's `Repository`.
pub(crate) fn repository(urls: &Urls, repo: &Repository) -> Value {
    let path = &repo.full_name;
    let admin = repo.permission == RepoAccess::Admin;
    let push = repo.permission >= RepoAccess::Write;
    json!({
        "id": repo.id.get(),
        "owner": GUser::basic(urls, repo.owner.id, &repo.owner.name),
        "name": repo.name,
        "full_name": repo.full_name,
        "description": repo.description,
        "empty": repo.empty,
        "private": repo.visibility == Visibility::Private,
        "internal": repo.visibility == Visibility::Internal,
        "fork": repo.is_fork,
        "template": false,
        "mirror": repo.is_mirror,
        "size": repo.git_size / 1024,
        "language": "",
        "languages_url": urls.api(&format!("/repos/{path}/languages")),
        "html_url": urls.html(&format!("/{path}")),
        "url": urls.api(&format!("/repos/{path}")),
        "link": "",
        "ssh_url": repo.clone_urls.ssh,
        "clone_url": repo.clone_urls.http,
        "original_url": "",
        "website": repo.website,
        "stars_count": repo.star_count,
        "forks_count": 0,
        "watchers_count": 0,
        "open_issues_count": 0,
        "open_pr_counter": 0,
        "release_counter": 0,
        "default_branch": repo.default_branch,
        "archived": repo.archived,
        "created_at": time(repo.created_at),
        "updated_at": time(repo.updated_at),
        "archived_at": time_opt(repo.archived_at),
        "permissions": {"admin": admin, "push": push, "pull": true},
        "has_issues": true,
        "internal_tracker": {
            "enable_time_tracker": true,
            "allow_only_contributors_to_track_time": true,
            "enable_issue_dependencies": true,
        },
        "has_wiki": repo.wiki_enabled,
        "has_pull_requests": repo.pull_requests_enabled,
        "has_projects": true,
        "projects_mode": "all",
        "has_releases": false,
        "has_packages": false,
        "has_actions": false,
        "ignore_whitespace_conflicts": false,
        "allow_merge_commits": true,
        "allow_rebase": true,
        "allow_rebase_explicit": true,
        "allow_squash_merge": true,
        "allow_fast_forward_only_merge": false,
        "allow_rebase_update": true,
        "default_delete_branch_after_merge": false,
        "default_merge_style": "merge",
        "default_allow_maintainer_edit": false,
        "avatar_url": "",
        "mirror_interval": "",
        "object_format_name": match repo.object_format {
            cove_core::repos::ObjectFormat::Sha1 => "sha1",
            cove_core::repos::ObjectFormat::Sha256 => "sha256",
        },
        "topics": [],
        "licenses": [],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_whole_seconds() {
        let at = Timestamp::from_unix_millis(1_700_000_000_123);
        assert_eq!(time(at), "2023-11-14T22:13:20Z");
        assert_eq!(time_opt(None), None);
    }

    #[test]
    fn commit_times_keep_their_zone() {
        assert_eq!(commit_time(Some(1_700_000_000), 0), "2023-11-14T22:13:20Z");
        assert_eq!(commit_time(Some(1_700_000_000), 60), "2023-11-14T23:13:20+01:00");
        assert_eq!(
            commit_time(Some(1_700_000_000), -330),
            "2023-11-14T16:43:20-05:30"
        );
    }
}
