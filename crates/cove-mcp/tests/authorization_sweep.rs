//! An authorization sweep over the whole tool list (E20.8): every tool, called with arguments made from
//! its input schema that name a private repository, as people with less and less access. What may succeed
//! for whom is written down here; anything else that succeeds fails the test. The sweep complements the
//! access matrix (`access_matrix.rs`), which checks the meaning of every cell for the repository tools,
//! with the one property that matters when tools are added: **a new tool is closed to those who may not
//! use it unless someone wrote an exception down**.
//!
//! `COVE_DEV_UPDATE_DOCS=1` rewrites `docs/dev/authorization-sweep.md`.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use cove_core::collaborators::Role;
use cove_core::repos::Visibility;
use cove_test::access_matrix::{Credential, Credentials, Persona, Who, World};
use cove_test::{McpClient, TestServer};
mod support;
use support::schema_args::arguments;

/// Tools that may succeed for a signed-in user without any role in the repository, because they act on
/// the user's own account or on the instance's public face (their arguments do not matter), or are
/// creations the instance allows to every user.
const OPEN_TO_SIGNED_IN: &[&str] = &[
    "whoami",
    "list_toolsets",
    "enable_toolset",
    "disable_toolset",
    "get_instance",
    "search",
    "search_users",
    "search_organizations",
    "search_repositories",
    "search_topics",
    "list_organizations",
    "list_users",
    "get_user",
    "get_organization",
    "list_repositories",
    "list_notifications",
    "get_notification_counts",
    "get_preferences",
    "update_preferences",
    "get_mail_preferences",
    "update_mail_preferences",
    "list_tokens",
    "create_token",
    "list_sessions",
    "list_ssh_keys",
    "add_ssh_key",
    "list_email_addresses",
    "list_signing_keys",
    "list_linked_accounts",
    "list_oauth_applications",
    "list_oauth_grants",
    "create_oauth_application",
    "list_starred_repositories",
    "list_watched_repositories",
    "list_following",
    "list_followers",
    "follow_user",
    "unfollow_user",
    "get_follow_state",
    "list_incoming_transfers",
    "create_repository",
    "create_organization",
    "set_activity_privacy",
    "set_email_address_visibility",
    "set_membership_visibility",
    "get_contribution_heatmap",
    "get_profile_readme",
    "list_activity",
    "get_event_feed",
    "list_instance_security_log",
    "list_security_log",
    "add_email_address",
    "add_signing_key",
    "get_ssh_key",
    "list_teams",
    "get_recent_log_entries",
    "list_stargazers",
    "list_forks",
    "list_pull_requests",
    "list_issues",
    "mark_notifications_read",
    "list_milestones",
    "list_labels",
    "list_org_labels",
    "get_team",
    "list_team_members",
    "list_organization_members",
    "list_team_repositories",
    "leave_organization",
    "leave_team",
    "revoke_session",
    "revoke_token",
    "revoke_oauth_grant",
    "delete_account",
    "get_issue_settings",
    "resend_email_verification",
    "remove_email_address",
    "set_primary_email_address",
    "delete_ssh_key",
    "delete_signing_key",
    "unlink_linked_account",
    "get_package_storage",
    "list_packages",
    "get_package",
    "list_package_versions",
    "get_lfs_usage",
    "list_tool_calls",
    "list_pinned_issues",
    "list_projects",
];

async fn client(world: &World, url: &str, who: Who) -> McpClient {
    let token = match world.credentials(&who) {
        Credentials::Anonymous => None,
        Credentials::User { token, .. } | Credentials::Token(token) => Some(token),
    };
    McpClient::connect(url, token).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_succeeds_for_those_who_may_not() {
    let server = TestServer::start().await;
    let world = World::build(&server).await;
    let target = world.target(Visibility::Private).clone();
    let url = server.url("/mcp?toolsets=all");
    let registry = cove_mcp::tools::registry();

    let personas = [
        ("anonymous", Persona::Anonymous),
        ("outsider", Persona::Other),
        ("reader", Persona::Collaborator(Role::Read)),
    ];
    let mut ok: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    let mut problems = Vec::new();
    for (label, persona) in personas {
        let who = Who {
            persona,
            credential: Credential::User,
        };
        let client = client(&world, &url, who).await;
        for tool in registry.tools() {
            let spec = tool.spec();
            let args = arguments(tool.input_schema(), &target.owner, &target.name);
            // A tool hidden from the caller answers with a protocol error: a refusal like any other.
            let succeeded = client
                .try_call_raw(spec.name, args)
                .await
                .is_ok_and(|result| !result.is_error.unwrap_or(false));
            if !succeeded {
                continue;
            }
            ok.entry(label).or_default().push(spec.name.to_owned());
            let takes_repository = tool
                .input_schema()
                .get("properties")
                .is_some_and(|p| p.get("repository").is_some());
            let admin_only = spec.toolset == "admin";
            match persona {
                Persona::Anonymous => {
                    // Anonymous reads only what is public: never a private repository, never a change.
                    if spec.effect.mutates() || takes_repository || admin_only {
                        problems.push(format!("{label}: {} succeeded", spec.name));
                    }
                }
                Persona::Other => {
                    if (takes_repository && !OPEN_TO_SIGNED_IN.contains(&spec.name)) || admin_only {
                        problems.push(format!(
                            "{label}: {} succeeded on a private repository",
                            spec.name
                        ));
                    }
                }
                _ => {
                    // A reader changes nothing in the repository and administers nothing.
                    let own = OPEN_TO_SIGNED_IN.contains(&spec.name) || READER_MAY.contains(&spec.name);
                    if (spec.effect.mutates() && takes_repository && !own) || admin_only {
                        problems.push(format!("{label}: {} succeeded", spec.name));
                    }
                }
            }
        }
        client.close().await;
    }
    if std::env::var_os("COVE_DEV_UPDATE_DOCS").is_some_and(|v| v == "1") {
        let mut text = String::from(
            "# Authorization sweep\n\n<!-- Generated by `COVE_DEV_UPDATE_DOCS=1 cargo test -p cove-mcp --test authorization_sweep`. Do not edit. -->\n\n\
Every tool of the registry called with schema-made arguments naming a private repository, as an anonymous caller, \
a signed-in user without a role in it and a read collaborator. The tools below answered with success; the test \
fails when a tool that mutates the repository or administers the instance is among them. The access matrix \
([access matrix](../../crates/cove-test/src/access_matrix.rs)) checks the repository cells in depth.\n\n",
        );
        for (label, names) in &ok {
            let _ = writeln!(
                text,
                "## {label}: {} tools succeed\n\n{}\n",
                names.len(),
                names
                    .iter()
                    .map(|n| format!("`{n}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        std::fs::write(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/dev/authorization-sweep.md"),
            text,
        )
        .unwrap();
    }
    assert!(
        problems.is_empty(),
        "the sweep found:\n  {}",
        problems.join("\n  ")
    );
    server.shutdown().await;
}

/// Changes a read collaborator may make to a repository they can see: taking part, not administering.
const READER_MAY: &[&str] = &[
    "star_repository",
    "unstar_repository",
    "watch_repository",
    "subscribe_issue",
    "unsubscribe_issue",
    "leave_repository",
    "fork_repository",
    "create_issue",
    "comment_on_issue",
    "add_reaction",
    "remove_reaction",
    "create_pull_request",
    "propose_change",
    "create_issue_from_template",
    "track_time",
    "mark_notifications_read",
    "pin_notification",
    "unpin_notification",
    "start_review",
    "submit_review",
    "add_review_comment",
    "reply_to_thread",
    "resolve_thread",
    // On what the reader wrote themselves in this very run: the issue and the comment they just made.
    "update_issue",
    "update_comment",
];
