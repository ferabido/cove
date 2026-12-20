//! The contract check (E09.2): every operation the API implements is called, and what it answers is
//! validated against the schemas of Gitea's API description; a second test keeps the progress counter in
//! the README up to date.
//!
//! The README block between the markers is written with `COVE_DEV_UPDATE_DOCS=1 cargo test -p cove-api
//! --test contract progress`.

#[path = "contract/actions.rs"]
mod actions;
#[path = "contract/activity.rs"]
mod activity;
#[path = "contract/ci.rs"]
mod ci;
#[path = "contract/extras.rs"]
mod extras;
#[path = "contract/issues.rs"]
mod issues;
#[path = "contract/mirrors.rs"]
mod mirrors;
#[path = "contract/more.rs"]
mod more;
#[path = "contract/orgs.rs"]
mod orgs;
#[path = "contract/packages.rs"]
mod packages;
#[path = "contract/pulls.rs"]
mod pulls;
#[path = "contract/releases.rs"]
mod releases;
#[path = "contract/repo_more.rs"]
mod repo_more;
#[path = "contract/social.rs"]
mod social;
mod support;
#[path = "contract/user_surface.rs"]
mod user_surface;
#[path = "contract/wiki.rs"]
mod wiki;

use std::collections::BTreeSet;

use base64ct::{Base64, Encoding};
use cove_test::contract::{Case, Contract};
use serde_json::json;
use support::{Auth, World, body};

/// Operations of Gitea's description that ferabido-cove does not implement on purpose: the reason, by path
/// prefix. Everything else that is missing is simply not done yet (M48 classifies it).
const NOT_APPLICABLE: &[(&str, &str)] = &[
    (
        "/repos/{owner}/{repo}/branch_protections/priority",
        "Protection rules have no priority: the most specific pattern that matches a branch applies (E06.1), so there is no order to change",
    ),
    (
        "/activitypub/",
        "Federation (ActivityPub) is a non-goal (ADR 0010, E17.11)",
    ),
    (
        "/repos/{owner}/{repo}/hooks/git",
        "Git hook scripts never run: the server starts no programs; push rules replace them (E06.13)",
    ),
    (
        "/admin/unadopted",
        "Adoption takes an explicit source path (`adopt_repositories`); the forge has no directory it scans for unadopted repositories (E09.16)",
    ),
    (
        "/repos/{owner}/{repo}/signing-key.gpg",
        "The instance signs with an SSH key (signing settings), there is no OpenPGP key to publish (E09.16)",
    ),
    (
        "/signing-key.gpg",
        "The instance signs with an SSH key (signing settings), there is no OpenPGP key to publish (E09.16)",
    ),
    (
        "/user/gpg_key_token",
        "A key counts as verified through the owner's verified e-mail addresses (E20.4); a token-signature proof of ownership is not part of the model (E09.16)",
    ),
    (
        "/user/gpg_key_verify",
        "See `/user/gpg_key_token`: no token-signature proof of ownership (E09.16)",
    ),
];

/// Operations whose answer deliberately differs from Gitea's description: `(method, path, what)`. The
/// contract check accepts the status named in [`extra_status`].
const DIFFERENT: &[(&str, &str, &str)] = &[
    (
        "post",
        "/repos/{owner}/{repo}/tags",
        "answers 201 Created like Gitea's code; its description says 200",
    ),
    (
        "get",
        "/repos/{owner}/{repo}/contents/{filepath}",
        "a directory is an array, as in Gitea's code; its description says object",
    ),
    (
        "get",
        "/repos/{owner}/{repo}/git/trees/{sha}",
        "takes a commit, branch or tag, not a bare tree id",
    ),
    (
        "get",
        "/repos/search",
        "q matches the start of the name; topics, templates, archived and team filters are not applied",
    ),
    ("get", "/users/search", "q matches the start of the name"),
    (
        "get",
        "/repos/issues/search",
        "`team` and `priority_repo_id` are not applied; `owner` filters the page it reads",
    ),
    (
        "post",
        "/user/repos",
        "without `private` the repository is private (Gitea: public)",
    ),
    (
        "get",
        "/repos/{owner}/{repo}/collaborators/{collaborator}/permission",
        "knows the owner and the direct collaborators only; access through teams shows as `none`",
    ),
    (
        "patch",
        "/orgs/{org}",
        "e-mail, location and `repo_admin_change_team_access` are ignored",
    ),
    (
        "post",
        "/repos/{owner}/{repo}/issues",
        "labels, assignees, milestone and deadline are applied after the issue, step by step, not in one transaction",
    ),
    (
        "get",
        "/repos/{owner}/{repo}/pulls/{index}",
        "`additions`, `deletions`, `changed_files` and `review_comments` are 0, `merged_by` is null",
    ),
    (
        "get",
        "/repos/{owner}/{repo}/pulls/{index}.{diffType}",
        "`.patch` is the same text as `.diff` (no mail headers); answers text, the description says string",
    ),
    (
        "post",
        "/repos/{owner}/{repo}/pulls/{index}/merge",
        "`rebase-merge` is a plain rebase; `merge_when_checks_succeed` and `manually-merged` are refused; \
         a merge that is not allowed answers 405, a conflict or a moved head 409",
    ),
    (
        "post",
        "/repos/{owner}/{repo}/hooks",
        "`type` is `gitea`, `forgejo` or `gogs`; Slack, Discord and the other kinds are refused",
    ),
    (
        "post",
        "/repos/{owner}/{repo}/branch_protections",
        "signed commits, file patterns, approval whitelists, official review requests and allow-lists of \
         deploy keys are refused (no counterpart); `priority` is always 0",
    ),
    (
        "post",
        "/repos/{owner}/{repo}/forks",
        "the fork is complete when the answer is written",
    ),
    (
        "post",
        "/repos/{owner}/{repo}/push_mirrors",
        "a refused address, interval or login answers 422 like the rest of the API, not 400; the remote password and the key pair of an ssh remote are never shown (the public key is not part of Gitea's model)",
    ),
    (
        "put",
        "/notifications",
        "marks everything unread before `last_read_at` and answers an empty list; `to-status` can only be `read`",
    ),
    (
        "post",
        "/repos/{owner}/{repo}/releases/{id}/assets",
        "only the multipart field `attachment` (no `external_url`); the first field must be the file",
    ),
    (
        "post",
        "/repos/{owner}/{repo}/releases",
        "a draft gets its tag when it is published; `target_commitish` shows the default branch when none was given",
    ),
    (
        "get",
        "/repos/{owner}/{repo}/wiki/pages",
        "the entries have no `last_commit` (it would cost a history walk per page)",
    ),
    (
        "patch",
        "/repos/{owner}/{repo}/wiki/page/{pageName}",
        "a new `title` renames the page after the text is saved (two commits); a folder in the name is sent as `%2F`",
    ),
    (
        "get",
        "/topics/search",
        "`id` is 0 and `created` and `updated` are the epoch (topics are not rows of their own)",
    ),
    (
        "get",
        "/users/{username}/activities/feeds",
        "`only-performed-by` changes nothing (the feed is the user's own actions); `comment` is absent and `comment_id` 0; \
         the feeds of organizations and repositories are the same kind of list",
    ),
    (
        "put",
        "/user/following/{username}",
        "following oneself answers 403 with a message, as Gitea's code does",
    ),
    (
        "get",
        "/repos/{owner}/{repo}/actions/artifacts/{artifact_id}/zip",
        "answers the file itself (200), not a redirect",
    ),
    (
        "get",
        "/repos/{owner}/{repo}/actions/runners/registration-token",
        "makes a new token like POST (an issued token's value is not kept); the id of a run is its number",
    ),
    (
        "get",
        "/repos/{owner}/{repo}/commits/{ref}/status",
        "`ref` is one path segment (a branch with a slash must be percent-encoded); `statuses` is not paged",
    ),
    (
        "get",
        "/user/settings",
        "answers one object like Gitea's code; its description says array. `location`, `diff_view_style` and `hide_email` are not stored: empty, empty and false",
    ),
    (
        "patch",
        "/user/settings",
        "answers one object (the description says array); `diff_view_style`, `hide_email` and `location` are accepted and not stored",
    ),
    (
        "get",
        "/user/times",
        "the entries of repositories the user can no longer read are left out",
    ),
    (
        "put",
        "/user/blocks/{username}",
        "a block ends the follows both ways and refuses new follows; other effects of Gitea (comments, mentions) are not applied",
    ),
    (
        "put",
        "/orgs/{org}/blocks/{username}",
        "as for the user: only following is refused, and an organization's block does not remove members",
    ),
    (
        "patch",
        "/admin/users/{username}",
        "applied as several service calls, not in one transaction; fields beyond e-mail, name, password, activity, admin flag, website and description are ignored",
    ),
    (
        "post",
        "/admin/users",
        "`login_name`, `source_id`, `must_change_password`, `restricted`, `send_notify` and `visibility` are ignored",
    ),
    (
        "delete",
        "/admin/users/{username}",
        "answers 422 for a user who owns repositories, is the last owner of an organization or the last administrator; `purge` deletes the repositories only",
    ),
    (
        "get",
        "/admin/cron",
        "`schedule` is empty and `exec_times` 0: the schedule is stored as the next run, not as an expression",
    ),
    (
        "get",
        "/admin/users/{username}/badges",
        "`description` and `image_url` are empty unless the slug was given with them",
    ),
    (
        "post",
        "/markup",
        "the modes are `markdown`, `comment`, `gfm` and `file` (rendered as Markdown only for `.md` names, otherwise as escaped text)",
    ),
    (
        "get",
        "/label/templates/{name}",
        "the sets are \"Default\" and \"Advanced\", not Gitea's files",
    ),
    (
        "get",
        "/nodeinfo",
        "`activeHalfyear`, `activeMonth` and `localComments` are 0",
    ),
    (
        "get",
        "/repos/{owner}/{repo}/subscribers",
        "the users who watch the repository at level `all`; users who only follow what concerns them are not listed",
    ),
    (
        "post",
        "/repos/{owner}/{repo}/merge-upstream",
        "only a fast-forward is made (`merge_type` is `fast-forward` or `none`); a branch with commits of its own answers 409",
    ),
    (
        "post",
        "/repos/{owner}/{repo}/transfer",
        "`team_ids` is ignored: a transferred repository keeps no team of the old owner",
    ),
    (
        "post",
        "/repos/{owner}/{repo}/diffpatch",
        "`sha` is not compared: the patch has to apply to the branch tip; `content` that does not apply answers 422",
    ),
    (
        "get",
        "/repos/{owner}/{repo}/licenses",
        "the SPDX ids of the license file found by comparing its text with the known licenses",
    ),
];

/// The marker lines of the README block.
const START: &str = "<!-- api-progress:start -->";
const END: &str = "<!-- api-progress:end -->";

pub(crate) fn ssh_key_line() -> String {
    let mut blob = Vec::new();
    blob.extend_from_slice(&11u32.to_be_bytes());
    blob.extend_from_slice(b"ssh-ed25519");
    blob.extend_from_slice(&32u32.to_be_bytes());
    blob.extend((0u8..32).map(|n| n.wrapping_mul(7).wrapping_add(3)));
    format!("ssh-ed25519 {} api-test", Base64::encode_string(&blob))
}

pub(crate) fn b64(text: &str) -> String {
    Base64::encode_string(text.as_bytes())
}

fn created_tag_case() -> Case {
    Case {
        extra_statuses: vec![201],
        ..Case::default()
    }
}

fn dir_case() -> Case {
    Case {
        schema: Some(json!({"type": "array", "items": {"$ref": "#/definitions/ContentsResponse"}})),
        ..Case::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_implemented_operation_answers_what_gitea_describes() {
    let mut w = World::start().await;
    let alice = w.alice.clone();
    let bob = w.bob.clone();
    let none = Auth::None;
    let a = Auth::Token(&alice);
    let c = Case::default;

    // Miscellaneous.
    let r = w.call("GET", "/version", &[], "", None, none, c()).await;
    assert_eq!(r.status(), 200);
    assert!(
        body(&r)["version"]
            .as_str()
            .unwrap()
            .starts_with("1.24.5+ferabido-cove-")
    );
    let r = w.call("GET", "/settings/api", &[], "", None, none, c()).await;
    assert_eq!(body(&r)["max_response_items"], 50);

    // Users.
    let r = w.call("GET", "/user", &[], "", None, a, c()).await;
    assert_eq!(r.status(), 200);
    let me = body(&r);
    assert_eq!(me["login"], "alice");
    assert_eq!(me["email"], "alice@example.org");
    assert_eq!(me["full_name"], "ALICE Tester");
    let r = w
        .call(
            "GET",
            "/users/{username}",
            &[("username", "bob")],
            "",
            None,
            a,
            c(),
        )
        .await;
    assert_eq!(r.status(), 200);
    // Another user's e-mail address is private.
    assert_eq!(body(&r)["email"], "");
    let r = w.call("GET", "/users/search", &[], "q=ali", None, a, c()).await;
    assert_eq!(body(&r)["data"][0]["login"], "alice");

    // SSH keys.
    let key = json!({"title": "laptop", "key": ssh_key_line(), "read_only": false});
    let r = w.call("POST", "/user/keys", &[], "", Some(key), a, c()).await;
    assert_eq!(r.status(), 201, "{}", r.text());
    let key_id = body(&r)["id"].as_i64().unwrap().to_string();
    let r = w.call("GET", "/user/keys", &[], "", None, a, c()).await;
    assert_eq!(r.header("x-total-count"), Some("1"));
    let r = w
        .call("GET", "/user/keys/{id}", &[("id", &key_id)], "", None, a, c())
        .await;
    assert_eq!(body(&r)["title"], "laptop");
    let r = w
        .call(
            "GET",
            "/users/{username}/keys",
            &[("username", "alice")],
            "",
            None,
            a,
            c(),
        )
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    let r = w
        .call("DELETE", "/user/keys/{id}", &[("id", &key_id)], "", None, a, c())
        .await;
    assert_eq!(r.status(), 204);

    // Signing keys: an SSH signing key registered through the GPG key endpoints.
    let option = json!({"armored_public_key": ssh_key_line()});
    let r = w
        .call("POST", "/user/gpg_keys", &[], "", Some(option), a, c())
        .await;
    assert_eq!(r.status(), 201, "{}", r.text());
    let gpg_id = body(&r)["id"].as_i64().unwrap().to_string();
    let r = w.call("GET", "/user/gpg_keys", &[], "", None, a, c()).await;
    assert_eq!(r.header("x-total-count"), Some("1"));
    let r = w
        .call("GET", "/user/gpg_keys/{id}", &[("id", &gpg_id)], "", None, a, c())
        .await;
    assert_eq!(body(&r)["can_sign"], true);
    let r = w
        .call(
            "GET",
            "/users/{username}/gpg_keys",
            &[("username", "alice")],
            "",
            None,
            a,
            c(),
        )
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    let r = w
        .call(
            "DELETE",
            "/user/gpg_keys/{id}",
            &[("id", &gpg_id)],
            "",
            None,
            a,
            c(),
        )
        .await;
    assert_eq!(r.status(), 204);

    // Tokens (Gitea takes basic authentication here).
    let basic = Auth::Basic("alice", support::PASSWORD);
    let option = json!({"name": "ci", "scopes": ["write:repository", "read:user"]});
    let r = w
        .call(
            "POST",
            "/users/{username}/tokens",
            &[("username", "alice")],
            "",
            Some(option),
            basic,
            c(),
        )
        .await;
    assert_eq!(r.status(), 201, "{}", r.text());
    let made = body(&r);
    let secret = made["sha1"].as_str().unwrap().to_owned();
    assert!(secret.starts_with("cove_"));
    assert_eq!(made["scopes"], json!(["write:repository", "read:user"]));
    // The new token works, with its scopes.
    let r = w.send("GET", "/user", &[], "", None, Auth::Token(&secret)).await;
    assert_eq!(r.status(), 200);
    let r = w
        .call(
            "GET",
            "/users/{username}/tokens",
            &[("username", "alice")],
            "",
            None,
            basic,
            c(),
        )
        .await;
    assert!(
        body(&r)
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "ci" && t["sha1"] == "")
    );
    let r = w
        .call(
            "DELETE",
            "/users/{username}/tokens/{token}",
            &[("username", "alice"), ("token", "ci")],
            "",
            None,
            basic,
            c(),
        )
        .await;
    assert_eq!(r.status(), 204);
    assert_eq!(
        w.send("GET", "/user", &[], "", None, Auth::Token(&secret))
            .await
            .status(),
        401
    );

    // Repositories.
    let create = json!({"name": "demo", "description": "a demo", "private": false, "auto_init": true,
        "license": "MIT", "gitignores": "Rust"});
    let r = w
        .call("POST", "/user/repos", &[], "", Some(create.clone()), a, c())
        .await;
    assert_eq!(r.status(), 201, "{}", r.text());
    let repo = body(&r);
    assert_eq!(repo["full_name"], "alice/demo");
    assert_eq!(repo["private"], false);
    assert_eq!(repo["empty"], false);
    assert_eq!(repo["default_branch"], "main");
    assert_eq!(
        repo["permissions"],
        json!({"admin": true, "push": true, "pull": true})
    );
    assert!(repo["clone_url"].as_str().unwrap().ends_with("/alice/demo.git"));
    let r = w.call("POST", "/user/repos", &[], "", Some(create), a, c()).await;
    assert_eq!(r.status(), 409);
    let r = w
        .call(
            "POST",
            "/user/repos",
            &[],
            "",
            Some(json!({"name": "secret"})),
            a,
            c(),
        )
        .await;
    assert_eq!(r.status(), 201);
    assert_eq!(
        body(&r)["private"],
        true,
        "without `private` a repository is private"
    );
    let r = w
        .call(
            "POST",
            "/orgs/{org}/repos",
            &[("org", "acme")],
            "",
            Some(json!({"name": "tools", "private": true})),
            a,
            c(),
        )
        .await;
    assert_eq!(r.status(), 201, "{}", r.text());
    let r = w.call("GET", "/user/repos", &[], "", None, a, c()).await;
    assert_eq!(body(&r).as_array().unwrap().len(), 2);
    let r = w
        .call(
            "GET",
            "/users/{username}/repos",
            &[("username", "alice")],
            "",
            None,
            none,
            c(),
        )
        .await;
    assert_eq!(
        body(&r).as_array().unwrap().len(),
        1,
        "an anonymous visitor sees the public one"
    );
    let r = w
        .call("GET", "/orgs/{org}/repos", &[("org", "acme")], "", None, a, c())
        .await;
    assert_eq!(body(&r)[0]["full_name"], "acme/tools", "{}", r.text());
    let r = w.call("GET", "/repos/search", &[], "q=de", None, none, c()).await;
    assert_eq!(body(&r)["ok"], true);
    assert_eq!(body(&r)["data"][0]["name"], "demo");
    let r = w
        .call(
            "GET",
            "/repos/{owner}/{repo}",
            &[("owner", "alice"), ("repo", "demo")],
            "",
            None,
            none,
            c(),
        )
        .await;
    assert_eq!(r.status(), 200);
    assert_eq!(
        body(&r)["permissions"],
        json!({"admin": false, "push": false, "pull": true})
    );
    let r = w
        .call(
            "GET",
            "/repos/{owner}/{repo}/topics",
            &[("owner", "alice"), ("repo", "demo")],
            "",
            None,
            none,
            c(),
        )
        .await;
    assert_eq!(body(&r)["topics"], json!([]), "{}", r.text());
    // A private repository does not exist for others.
    let r = w
        .call(
            "GET",
            "/repos/{owner}/{repo}",
            &[("owner", "alice"), ("repo", "secret")],
            "",
            None,
            Auth::Token(&bob),
            c(),
        )
        .await;
    assert_eq!(r.status(), 404);
    assert!(body(&r)["url"].as_str().unwrap().ends_with("/api/swagger"));
    let r = w
        .call(
            "PATCH",
            "/repos/{owner}/{repo}",
            &[("owner", "alice"), ("repo", "demo")],
            "",
            Some(json!({"description": "changed", "website": "https://example.org"})),
            a,
            c(),
        )
        .await;
    assert_eq!(body(&r)["description"], "changed");
    assert_eq!(body(&r)["website"], "https://example.org");
    let r = w
        .call(
            "PATCH",
            "/repos/{owner}/{repo}",
            &[("owner", "alice"), ("repo", "secret")],
            "",
            Some(json!({"private": false})),
            a,
            c(),
        )
        .await;
    assert_eq!(r.status(), 200, "{}", r.text());
    assert_eq!(body(&r)["private"], false);
    let r = w
        .call(
            "DELETE",
            "/repos/{owner}/{repo}",
            &[("owner", "alice"), ("repo", "secret")],
            "",
            None,
            a,
            c(),
        )
        .await;
    assert_eq!(r.status(), 204);
    assert_eq!(
        w.send(
            "GET",
            "/repos/{owner}/{repo}",
            &[("owner", "alice"), ("repo", "secret")],
            "",
            None,
            a
        )
        .await
        .status(),
        404
    );

    // Contents.
    let demo = [("owner", "alice"), ("repo", "demo")];
    let r = w
        .call(
            "GET",
            "/repos/{owner}/{repo}/contents",
            &demo,
            "",
            None,
            none,
            c(),
        )
        .await;
    let root = body(&r);
    let names: BTreeSet<&str> = root
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, BTreeSet::from([".gitignore", "LICENSE", "README.md"]));
    let readme = [("owner", "alice"), ("repo", "demo"), ("filepath", "README.md")];
    let r = w
        .call(
            "GET",
            "/repos/{owner}/{repo}/contents/{filepath}",
            &readme,
            "",
            None,
            none,
            c(),
        )
        .await;
    let file = body(&r);
    assert_eq!(file["type"], "file");
    assert_eq!(file["encoding"], "base64");
    let text = Base64::decode_vec(file["content"].as_str().unwrap()).unwrap();
    assert!(String::from_utf8(text).unwrap().starts_with("# demo"));
    let new_file = [("owner", "alice"), ("repo", "demo"), ("filepath", "docs/a.txt")];
    let r = w
        .call(
            "POST",
            "/repos/{owner}/{repo}/contents/{filepath}",
            &new_file,
            "",
            Some(json!({"content": b64("hello\n"), "message": "Add a.txt"})),
            a,
            c(),
        )
        .await;
    assert_eq!(r.status(), 201, "{}", r.text());
    let blob = body(&r)["content"]["sha"].as_str().unwrap().to_owned();
    assert_eq!(body(&r)["commit"]["message"], "Add a.txt\n");
    // A file that exists cannot be created again.
    let r = w
        .call(
            "POST",
            "/repos/{owner}/{repo}/contents/{filepath}",
            &new_file,
            "",
            Some(json!({"content": b64("again\n")})),
            a,
            c(),
        )
        .await;
    assert_eq!(r.status(), 422);
    let docs = [("owner", "alice"), ("repo", "demo"), ("filepath", "docs")];
    let r = w
        .call(
            "GET",
            "/repos/{owner}/{repo}/contents/{filepath}",
            &docs,
            "",
            None,
            none,
            dir_case(),
        )
        .await;
    assert_eq!(body(&r)[0]["path"], "docs/a.txt");
    let r = w
        .call(
            "PUT",
            "/repos/{owner}/{repo}/contents/{filepath}",
            &new_file,
            "",
            Some(json!({"content": b64("hello world\n"), "sha": blob, "message": "Update a.txt"})),
            a,
            c(),
        )
        .await;
    assert_eq!(r.status(), 200, "{}", r.text());
    let blob2 = body(&r)["content"]["sha"].as_str().unwrap().to_owned();
    assert_ne!(blob, blob2);
    // The old blob id no longer matches.
    let r = w
        .call(
            "PUT",
            "/repos/{owner}/{repo}/contents/{filepath}",
            &new_file,
            "",
            Some(json!({"content": b64("x\n"), "sha": blob})),
            a,
            c(),
        )
        .await;
    assert_eq!(r.status(), 409);
    let r = w
        .call(
            "POST",
            "/repos/{owner}/{repo}/contents",
            &demo,
            "",
            Some(json!({"message": "Several files", "files": [
                {"operation": "create", "path": "src/lib.rs", "content": b64("pub fn f() {}\n")},
                {"operation": "update", "path": "docs/a.txt", "content": b64("hello again\n"), "sha": blob2},
            ]})),
            a,
            c(),
        )
        .await;
    assert_eq!(r.status(), 201, "{}", r.text());
    assert_eq!(body(&r)["files"].as_array().unwrap().len(), 2);
    let r = w
        .call(
            "GET",
            "/repos/{owner}/{repo}/raw/{filepath}",
            &new_file,
            "",
            None,
            none,
            Case::default(),
        )
        .await;
    assert_eq!(r.text(), "hello again\n");
    assert_eq!(r.header("content-type"), Some("text/plain; charset=utf-8"));
    let lib = [("owner", "alice"), ("repo", "demo"), ("filepath", "src/lib.rs")];
    let lib_sha = body(
        &w.send(
            "GET",
            "/repos/{owner}/{repo}/contents/{filepath}",
            &lib,
            "",
            None,
            none,
        )
        .await,
    )["sha"]
        .as_str()
        .unwrap()
        .to_owned();
    let r = w
        .call(
            "DELETE",
            "/repos/{owner}/{repo}/contents/{filepath}",
            &lib,
            "",
            Some(json!({"sha": lib_sha, "message": "Remove lib"})),
            a,
            c(),
        )
        .await;
    assert_eq!(r.status(), 200, "{}", r.text());
    assert_eq!(
        w.send(
            "GET",
            "/repos/{owner}/{repo}/contents/{filepath}",
            &lib,
            "",
            None,
            none
        )
        .await
        .status(),
        404
    );

    // Branches, tags, commits, references, trees.
    let r = w
        .call(
            "POST",
            "/repos/{owner}/{repo}/branches",
            &demo,
            "",
            Some(json!({"new_branch_name": "dev", "old_branch_name": "main"})),
            a,
            c(),
        )
        .await;
    assert_eq!(r.status(), 201, "{}", r.text());
    let r = w
        .call(
            "GET",
            "/repos/{owner}/{repo}/branches",
            &demo,
            "",
            None,
            none,
            c(),
        )
        .await;
    let branches: Vec<String> = body(&r)
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(branches, ["dev", "main"]);
    let dev = [("owner", "alice"), ("repo", "demo"), ("branch", "dev")];
    let r = w
        .call(
            "GET",
            "/repos/{owner}/{repo}/branches/{branch}",
            &dev,
            "",
            None,
            none,
            c(),
        )
        .await;
    assert_eq!(body(&r)["name"], "dev");
    let r = w
        .call(
            "DELETE",
            "/repos/{owner}/{repo}/branches/{branch}",
            &dev,
            "",
            None,
            a,
            c(),
        )
        .await;
    assert_eq!(r.status(), 204);

    let r = w
        .call(
            "POST",
            "/repos/{owner}/{repo}/tags",
            &demo,
            "",
            Some(json!({"tag_name": "v1", "target": "main", "message": "release one"})),
            a,
            created_tag_case(),
        )
        .await;
    assert_eq!(r.status(), 201, "{}", r.text());
    let r = w
        .call("GET", "/repos/{owner}/{repo}/tags", &demo, "", None, none, c())
        .await;
    assert_eq!(body(&r)[0]["name"], "v1");
    let v1 = [("owner", "alice"), ("repo", "demo"), ("tag", "v1")];
    let r = w
        .call(
            "GET",
            "/repos/{owner}/{repo}/tags/{tag}",
            &v1,
            "",
            None,
            none,
            c(),
        )
        .await;
    assert_eq!(body(&r)["message"], "release one");
    let r = w
        .call(
            "DELETE",
            "/repos/{owner}/{repo}/tags/{tag}",
            &v1,
            "",
            None,
            a,
            c(),
        )
        .await;
    assert_eq!(r.status(), 204);

    let r = w
        .call("GET", "/repos/{owner}/{repo}/commits", &demo, "", None, none, c())
        .await;
    let commits = body(&r);
    let log: Vec<&str> = commits
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["commit"]["message"].as_str().unwrap())
        .collect();
    assert_eq!(log.len(), 5, "{log:?}");
    assert_eq!(commits[0]["commit"]["message"], "Remove lib");
    assert_eq!(r.header("x-total-count"), Some("5"));
    let sha = commits[1]["sha"].as_str().unwrap().to_owned();
    let r = w
        .call(
            "GET",
            "/repos/{owner}/{repo}/commits",
            &demo,
            "path=docs/a.txt&limit=1",
            None,
            none,
            c(),
        )
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    assert!(r.header("link").unwrap().contains("rel=\"next\""));
    let one = [("owner", "alice"), ("repo", "demo"), ("sha", &sha)];
    let r = w
        .call(
            "GET",
            "/repos/{owner}/{repo}/git/commits/{sha}",
            &one,
            "",
            None,
            none,
            c(),
        )
        .await;
    assert_eq!(body(&r)["sha"], sha.as_str());
    let r = w
        .call(
            "GET",
            "/repos/{owner}/{repo}/git/refs",
            &demo,
            "",
            None,
            none,
            c(),
        )
        .await;
    assert_eq!(body(&r)[0]["ref"], "refs/heads/main");
    let heads = [("owner", "alice"), ("repo", "demo"), ("ref", "heads")];
    let r = w
        .call(
            "GET",
            "/repos/{owner}/{repo}/git/refs/{ref}",
            &heads,
            "",
            None,
            none,
            c(),
        )
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    let main = [("owner", "alice"), ("repo", "demo"), ("sha", "main")];
    let r = w
        .call(
            "GET",
            "/repos/{owner}/{repo}/git/trees/{sha}",
            &main,
            "recursive=true",
            None,
            none,
            c(),
        )
        .await;
    let paths: BTreeSet<String> = body(&r)["tree"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap().to_owned())
        .collect();
    assert!(
        paths.contains("docs/a.txt") && paths.contains("docs") && paths.contains("README.md"),
        "{paths:?}"
    );

    orgs::run(&mut w).await;
    issues::run(&mut w).await;
    pulls::run(&mut w).await;
    ci::run(&mut w).await;
    activity::run(&mut w).await;
    social::run(&mut w).await;
    extras::run(&mut w).await;
    more::run(&mut w).await;
    repo_more::run(&mut w).await;
    releases::run(&mut w).await;
    mirrors::run(&mut w).await;
    wiki::run(&mut w).await;
    packages::run(&mut w).await;
    actions::run(&mut w).await;
    user_surface::run(&mut w).await;

    // The organization's repository goes last.
    let tools = [("owner", "acme"), ("repo", "tools")];
    let r = w
        .call("DELETE", "/repos/{owner}/{repo}", &tools, "", None, a, c())
        .await;
    assert_eq!(r.status(), 204);

    w.contract.assert_clean();

    // Every operation the router serves was called, and nothing else.
    let served: BTreeSet<(String, String)> = cove_api::operations()
        .into_iter()
        .map(|op| (op.method.to_owned(), op.path.to_owned()))
        .collect();
    let called = w.contract.exercised().clone();
    let never: Vec<_> = served.difference(&called).collect();
    let unknown: Vec<_> = called.difference(&served).collect();
    assert!(never.is_empty(), "implemented but not exercised: {never:?}");
    assert!(unknown.is_empty(), "exercised but not registered: {unknown:?}");
    for (method, path, _) in DIFFERENT {
        assert!(
            served.contains(&((*method).to_owned(), (*path).to_owned())),
            "{method} {path}"
        );
    }
    w.server.shutdown().await;
}

/// What the progress counter says.
fn progress() -> String {
    let contract = Contract::new(serde_json::from_str(cove_api::gitea::SWAGGER_JSON).unwrap());
    let all = contract.all_operations();
    let served: BTreeSet<(String, String)> = cove_api::operations()
        .into_iter()
        .map(|op| (op.method.to_owned(), op.path.to_owned()))
        .collect();
    let not_applicable = |path: &str| NOT_APPLICABLE.iter().any(|(prefix, _)| path.starts_with(prefix));
    let implemented = all
        .iter()
        .filter(|op| served.contains(&(op.method.clone(), op.path.clone())))
        .count();
    let n_a = all.iter().filter(|op| not_applicable(&op.path)).count();
    let missing = all.len() - implemented - n_a;
    let different = DIFFERENT.len();
    let mut text = String::new();
    text.push_str(&format!(
        "Gitea API {} (`{}`), checked by `cargo test -p cove-api --test contract`:\n\n",
        cove_api::GITEA_VERSION,
        "crates/cove-api/gitea/swagger.v1.json"
    ));
    text.push_str("| Operations of Gitea's description | Count |\n|---|---|\n");
    text.push_str(&format!(
        "| Implemented and checked against the schemas | {implemented} |\n"
    ));
    text.push_str(&format!(
        "| of these, deliberately different (see `DIFFERENT` in the test) | {different} |\n"
    ));
    text.push_str(&format!("| Not applicable on purpose | {n_a} |\n"));
    text.push_str(&format!("| Missing (not done yet) | {missing} |\n"));
    text.push_str(&format!("| Total | {} |\n", all.len()));
    text
}

#[test]
fn progress_counter_in_the_readme() {
    let readme = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../README.md");
    let current = std::fs::read_to_string(&readme).expect("README.md");
    let (Some(start), Some(end)) = (current.find(START), current.find(END)) else {
        panic!("README.md has no {START} ... {END} block");
    };
    let wanted = format!("{START}\n{}{END}", progress());
    let existing = &current[start..end + END.len()];
    if existing == wanted {
        return;
    }
    if std::env::var_os("COVE_DEV_UPDATE_DOCS").is_some() {
        let updated = format!("{}{wanted}{}", &current[..start], &current[end + END.len()..]);
        std::fs::write(&readme, updated).expect("write README.md");
        return;
    }
    panic!("the progress counter in README.md is out of date; run with COVE_DEV_UPDATE_DOCS=1:\n{wanted}\n");
}
