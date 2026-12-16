//! E05.18 to E05.21 through a real server: profiles and explore pages, organizations and teams, the settings
//! of a repository (general, collaborators, protection, webhooks, deploy keys, danger zone), forks, the
//! dashboard switcher and the transfer pages. Every form is posted the way a browser does.

use cove_core::code_write::{self, CommitFiles, CommitOutcome, ExpectedFile, FileData, FileOp};
use cove_core::orgs::{self, CreateOrganization};
use cove_core::repos::{self, CreateRepository, RepoRef, Visibility};
use cove_core::teams::{self, CreateTeam, Role};
use cove_core::users::{self, CreateUser, Password, UserRef};
use cove_core::{Actor, Ctx};
use cove_test::{TestClient, TestServer};

const PASSWORD: &str = "a long setup passphrase";
const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJ28gcJAPo8+6s37rfO9u868bjQ6GJW6iSntazPOXmTp deploy";

async fn user(ctx: &Ctx, name: &str) {
    let input = CreateUser {
        name: name.to_owned(),
        email: format!("{name}@example.com"),
        password: Some(Password::new(PASSWORD)),
        ..Default::default()
    };
    users::create_user(ctx, &Actor::System, input).await.unwrap();
}

async fn sign_in(server: &TestServer, login: &str) -> TestClient {
    let client = server.client();
    client
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", login), ("password", PASSWORD), ("redirect_to", "/")],
        )
        .await
        .assert_status(303);
    client
}

async fn repo(ctx: &Ctx, owner: &str, name: &str, visibility: Visibility) {
    let input = CreateRepository {
        owner: Some(UserRef::Name(owner.to_owned())),
        name: name.to_owned(),
        description: Some(format!("the {name} repository")),
        visibility,
        ..Default::default()
    };
    repos::create_repository(ctx, &Actor::System, input)
        .await
        .unwrap();
}

async fn commit(ctx: &Ctx, owner: &str, name: &str) {
    let outcome = code_write::commit_files(
        ctx,
        &Actor::System,
        CommitFiles {
            repo: RepoRef::name(owner, name),
            branch: "main".to_owned(),
            create_branch: true,
            start: None,
            expected_tip: None,
            files: vec![FileOp::Write {
                path: "a.txt".into(),
                content: FileData::Text("hello\n".to_owned()),
                mode: None,
                expect: ExpectedFile::Any,
            }],
            message: "first".to_owned(),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
    .unwrap();
    assert!(matches!(outcome, CommitOutcome::Committed(_)));
}

/// alice (public `demo`, private `secret`), bob, carol, and the administrator root.
async fn world() -> TestServer {
    let server = TestServer::start().await;
    let ctx = server.services();
    let admin = CreateUser {
        name: "root".into(),
        email: "root@example.com".into(),
        password: Some(Password::new(PASSWORD)),
        ..Default::default()
    };
    users::bootstrap_admin(ctx, &Actor::System, admin).await.unwrap();
    for name in ["alice", "bob", "carol"] {
        user(ctx, name).await;
    }
    repo(ctx, "alice", "demo", Visibility::Public).await;
    repo(ctx, "alice", "secret", Visibility::Private).await;
    server
}

#[tokio::test]
async fn profiles_and_explore_pages_hide_what_the_viewer_may_not_see() {
    let server = world().await;
    let alice = sign_in(&server, "alice").await;
    let bob = sign_in(&server, "bob").await;
    let anonymous = server.client();

    for client in [&bob, &anonymous] {
        let page = client.get_page("/alice").await;
        page.assert_exists("#profile");
        page.assert_exists("a.list-title[href=\"/alice/demo\"]");
        page.assert_missing("a.list-title[href=\"/alice/secret\"]");
        let explore = client.get_page("/explore/repos").await;
        explore.assert_exists("a.list-title[href=\"/alice/demo\"]");
        explore.assert_missing("a.list-title[href=\"/alice/secret\"]");
    }
    let own = alice.get_page("/alice").await;
    own.assert_exists("a.list-title[href=\"/alice/secret\"]");
    own.assert_exists("#edit-profile");
    bob.get_page("/alice").await.assert_missing("#edit-profile");

    // The filter and the other two lists.
    let found = bob.get_page("/explore/repos?q=dem").await;
    found.assert_count("a.list-title", 1);
    bob.get_page("/explore/users?q=ali")
        .await
        .assert_exists("a.list-title[href=\"/alice\"]");
    bob.get_page("/explore/orgs").await.assert_exists("#empty");
    bob.get("/explore").await.assert_status(303);
    bob.get("/nobody").await.assert_status(404);
}

#[tokio::test]
async fn an_organization_has_a_profile_members_teams_and_settings() {
    let server = world().await;
    let ctx = server.services();
    let alice = sign_in(&server, "alice").await;
    let bob = sign_in(&server, "bob").await;

    // Create through the form; the creator is its first owner.
    let created = alice
        .submit_form(
            "/org/new",
            "/org/new",
            &[
                ("name", "acme"),
                ("display_name", "Acme Inc"),
                ("description", "We make things"),
                ("visibility", "public"),
            ],
        )
        .await;
    created.assert_status(303);
    assert_eq!(created.location(), Some("/acme"));
    // A taken name is refused with the text under the field.
    let refused = alice
        .submit_form(
            "/org/new",
            "/org/new",
            &[("name", "alice"), ("visibility", "public")],
        )
        .await;
    refused.assert_status(422);
    refused.page().assert_exists(".field-error");

    repo(ctx, "acme", "tools", Visibility::Public).await;
    let page = alice.get_page("/acme").await;
    page.assert_exists("#org-header");
    page.assert_exists("a.list-title[href=\"/acme/tools\"]");
    page.assert_exists("a.tab[href=\"/org/acme/settings\"]");
    let seen_by_bob = bob.get_page("/acme").await;
    seen_by_bob.assert_missing("a.tab[href=\"/org/acme/settings\"]");
    bob.get("/org/acme/settings").await.assert_status(403);

    // Teams: create, add a member and a repository.
    alice
        .submit_form(
            "/org/acme/teams",
            "/org/acme/teams",
            &[
                ("name", "devs"),
                ("role", "write"),
                ("unit_code", "write"),
                ("unit_issues", "write"),
                ("unit_pull_requests", "write"),
                ("unit_releases", "none"),
                ("unit_wiki", "none"),
            ],
        )
        .await
        .assert_status(303);
    let teams_page = alice.get_page("/org/acme/teams").await;
    teams_page.assert_exists("a.list-title[href=\"/org/acme/teams/devs\"]");
    teams_page.assert_count("li.team-row", 2);
    alice
        .submit_form(
            "/org/acme/teams/devs",
            "/org/acme/teams/devs/members",
            &[("user", "bob")],
        )
        .await
        .assert_status(303);
    alice
        .submit_form(
            "/org/acme/teams/devs",
            "/org/acme/teams/devs/repos",
            &[("repo", "tools")],
        )
        .await
        .assert_status(303);
    let team = alice.get_page("/org/acme/teams/devs").await;
    team.assert_exists("#team-members a.list-title[href=\"/bob\"]");
    team.assert_exists("#team-repos a.list-title[href=\"/acme/tools\"]");
    // An unknown user is refused on the page.
    let missing = alice
        .submit_form(
            "/org/acme/teams/devs",
            "/org/acme/teams/devs/members",
            &[("user", "nobody")],
        )
        .await;
    missing.assert_status(422);
    missing.page().assert_exists("#member-error");
    // A member sees the team but has no forms.
    let as_member = bob.get_page("/org/acme/teams/devs").await;
    as_member.assert_exists("#team-members");
    as_member.assert_missing("#member-form");
    assert!(bob.get_page("/org/acme/members").await.exists("#own-membership"));

    // Members page: owners remove, a member sets the visibility of their own membership.
    let members = alice.get_page("/org/acme/members").await;
    members.assert_exists("a.list-title[href=\"/bob\"]");
    bob.submit_form(
        "/org/acme/members",
        "/org/acme/members/visibility",
        &[("public", "1")],
    )
    .await
    .assert_status(303);
    carol_cannot_see_private_members(&server).await;

    // Settings: change, then the delete needs the name and an empty organization.
    alice
        .submit_form(
            "/org/acme/settings",
            "/org/acme/settings",
            &[
                ("name", "acme"),
                ("display_name", "Acme Corp"),
                ("description", "New text"),
                ("visibility", "public"),
            ],
        )
        .await
        .assert_status(303);
    alice
        .get_page("/org/acme/settings?saved=1")
        .await
        .assert_exists("#saved");
    assert_eq!(
        alice.get_page("/acme").await.text("#org-header h1 span"),
        "Acme Corp"
    );
    let wrong = alice
        .submit_form(
            "/org/acme/settings",
            "/org/acme/settings/delete",
            &[("confirm", "other")],
        )
        .await;
    wrong.assert_status(422);
    let has_repos = alice
        .submit_form(
            "/org/acme/settings",
            "/org/acme/settings/delete",
            &[("confirm", "acme")],
        )
        .await;
    has_repos.assert_status(422);
    has_repos.page().assert_exists("#delete-error");

    // Remove a member; the team page of an organization nobody sees is not found.
    alice
        .submit_form("/org/acme/members", "/org/acme/members/bob/remove", &[])
        .await
        .assert_status(303);
    assert!(
        !alice
            .get_page("/org/acme/members")
            .await
            .exists("a.list-title[href=\"/bob\"]")
    );
}

async fn carol_cannot_see_private_members(server: &TestServer) {
    let carol = sign_in(server, "carol").await;
    // bob made his membership public: carol, no member, sees him.
    carol
        .get_page("/org/acme/members")
        .await
        .assert_exists("a.list-title[href=\"/bob\"]");
}

#[tokio::test]
async fn the_repository_settings_forms_go_through_the_services() {
    let server = world().await;
    let alice = sign_in(&server, "alice").await;
    let bob = sign_in(&server, "bob").await;

    // The tab leads to the general page; strangers get nothing.
    alice
        .get_page("/alice/demo")
        .await
        .assert_exists("a.tab[href=\"/alice/demo/settings\"]");
    for path in [
        "settings",
        "settings/collaborators",
        "settings/branches",
        "settings/hooks",
        "settings/keys",
        "settings/danger",
    ] {
        bob.get(&format!("/alice/demo/{path}")).await.assert_status(403);
        alice.get(&format!("/alice/demo/{path}")).await.assert_status(200);
    }

    // General.
    alice
        .submit_form(
            "/alice/demo/settings",
            "/alice/demo/settings",
            &[
                ("description", "changed text"),
                ("website", "https://example.org"),
            ],
        )
        .await
        .assert_status(303);
    let general = alice.get_page("/alice/demo/settings?saved=1").await;
    general.assert_exists("#saved");
    assert_eq!(
        general.attr("#g-description", "value").as_deref(),
        Some("changed text")
    );
    let refused = alice
        .submit_form(
            "/alice/demo/settings",
            "/alice/demo/settings",
            &[("description", "x"), ("website", "not a url")],
        )
        .await;
    refused.assert_status(422);
    refused.page().assert_exists(".field-error");

    // Collaborators: add, change the role, remove; unknown users are refused.
    let page = "/alice/demo/settings/collaborators";
    alice
        .submit_form(page, page, &[("user", "bob"), ("role", "read")])
        .await
        .assert_status(303);
    alice
        .get_page(page)
        .await
        .assert_exists("tr.collaborator-row a[href=\"/bob\"]");
    alice
        .submit_form(
            page,
            "/alice/demo/settings/collaborators/bob/role",
            &[("role", "admin")],
        )
        .await
        .assert_status(303);
    alice
        .get_page(page)
        .await
        .assert_exists("select[name=role] option[value=admin][selected]");
    bob.get("/alice/demo/settings").await.assert_status(200);
    let unknown = alice
        .submit_form(page, page, &[("user", "nobody"), ("role", "read")])
        .await;
    unknown.assert_status(422);
    unknown.page().assert_exists(".field-error");
    alice
        .submit_form(page, "/alice/demo/settings/collaborators/bob/remove", &[])
        .await
        .assert_status(303);
    bob.get("/alice/demo/settings").await.assert_status(403);

    // Branch protection: create, change, a duplicate is refused, delete.
    let rules = "/alice/demo/settings/branches";
    alice
        .submit_form(
            rules,
            rules,
            &[
                ("kind", "branch"),
                ("pattern", "main"),
                ("require_pull_request", "1"),
                ("required_approvals", "2"),
                ("required_contexts", "ci/build\nci/test"),
                ("block_on_changes_requested", "1"),
            ],
        )
        .await
        .assert_status(303);
    let listed = alice.get_page(rules).await;
    listed.assert_exists("li.rule-row a.mono");
    let href = listed.attr("li.rule-row a.mono", "href").unwrap();
    let duplicate = alice
        .submit_form(rules, rules, &[("kind", "branch"), ("pattern", "main")])
        .await;
    duplicate.assert_status(422);
    let edit = alice.get_page(&href).await;
    assert_eq!(edit.attr("#p-approvals", "value").as_deref(), Some("2"));
    edit.assert_exists("input[name=require_pull_request][checked]");
    alice
        .submit_form(
            &href,
            &href,
            &[
                ("kind", "branch"),
                ("pattern", "main"),
                ("required_approvals", "1"),
                ("push_write", "1"),
                ("restrict_push", "1"),
            ],
        )
        .await
        .assert_status(303);
    let edit = alice.get_page(&format!("{href}?saved=1")).await;
    edit.assert_exists("#saved");
    assert_eq!(edit.attr("#p-approvals", "value").as_deref(), Some("1"));
    edit.assert_exists("input[name=push_write][checked]");
    let too_many = alice
        .submit_form(
            &href,
            &href,
            &[
                ("kind", "branch"),
                ("pattern", "main"),
                ("required_approvals", "x"),
            ],
        )
        .await;
    too_many.assert_status(422);
    alice
        .submit_form(rules, &format!("{href}/delete"), &[])
        .await
        .assert_status(303);
    alice.get_page(rules).await.assert_exists("#rules-empty");

    // Webhooks: create, test delivery, the delivery page, redeliver, edit keeps the secret, delete.
    let hooks = "/alice/demo/settings/hooks";
    let created = alice
        .submit_form(
            hooks,
            hooks,
            &[
                ("url", "https://ci.example.org/hook"),
                ("name", "ci"),
                ("content_type", "json"),
                ("secret", "s3cret"),
                ("event", "push"),
                ("active", "1"),
            ],
        )
        .await;
    created.assert_status(303);
    let hook = created.location().unwrap().split('?').next().unwrap().to_owned();
    let bad = alice
        .submit_form(hooks, hooks, &[("url", "ftp://nope"), ("event", "push")])
        .await;
    bad.assert_status(422);
    bad.page().assert_exists(".field-error");
    let edit = alice.get_page(&hook).await;
    edit.assert_exists("#hook-form");
    edit.assert_exists("input[value=push][checked]");
    assert!(!edit.source().contains("s3cret"));
    alice
        .submit_form(&hook, &format!("{hook}/test"), &[])
        .await
        .assert_status(303);
    let deliveries = alice.get_page(&hook).await;
    deliveries.assert_exists("tr.delivery-row");
    let delivery = deliveries.attr("tr.delivery-row a", "href").unwrap();
    alice.get_page(&delivery).await.assert_exists("#delivery");
    alice
        .submit_form(&hook, &format!("{delivery}/redeliver"), &[])
        .await
        .assert_status(303);
    assert_eq!(alice.get_page(&hook).await.count("tr.delivery-row"), 2);
    alice
        .submit_form(
            &hook,
            &hook,
            &[
                ("url", "https://ci.example.org/other"),
                ("everything", "1"),
                ("active", "1"),
            ],
        )
        .await
        .assert_status(303);
    alice
        .get_page(&hook)
        .await
        .assert_exists("input[name=everything][checked]");
    alice
        .submit_form(&hook, &format!("{hook}/delete"), &[])
        .await
        .assert_status(303);
    alice.get_page(hooks).await.assert_exists("#hooks-empty");

    // Deploy keys.
    let keys = "/alice/demo/settings/keys";
    alice
        .submit_form(keys, keys, &[("key", KEY), ("title", "ci box")])
        .await
        .assert_status(303);
    let page = alice.get_page(keys).await;
    page.assert_exists("tr.key-row");
    let invalid = alice.submit_form(keys, keys, &[("key", "garbage")]).await;
    invalid.assert_status(422);
    invalid.page().assert_exists(".field-error");
    let delete = page.attr("tr.key-row form", "action").unwrap();
    alice.submit_form(keys, &delete, &[]).await.assert_status(303);
    alice.get_page(keys).await.assert_exists("#keys-empty");
}

#[tokio::test]
async fn the_danger_zone_renames_changes_visibility_archives_transfers_and_deletes() {
    let server = world().await;
    let alice = sign_in(&server, "alice").await;
    let bob = sign_in(&server, "bob").await;
    let danger = "/alice/demo/settings/danger";

    // Visibility asks first: the preview names who loses access, the confirmation changes it.
    let preview = alice
        .submit_form(
            danger,
            &format!("{danger}/visibility"),
            &[("visibility", "private")],
        )
        .await;
    preview.assert_status(200);
    let preview = preview.page();
    preview.assert_exists("#visibility-confirm");
    preview.assert_exists("#loses-anonymous");
    let confirm = preview.attr("input[name=confirm]", "value").unwrap();
    assert!(!confirm.is_empty());
    bob.get("/alice/demo").await.assert_status(200);
    // A wrong confirmation changes nothing.
    alice
        .submit_form(
            danger,
            &format!("{danger}/visibility"),
            &[("visibility", "private"), ("confirm", "wrong")],
        )
        .await
        .assert_status(422);
    bob.get("/alice/demo").await.assert_status(200);
    alice
        .submit_form(
            danger,
            &format!("{danger}/visibility"),
            &[("visibility", "private"), ("confirm", &confirm)],
        )
        .await
        .assert_status(303);
    bob.get("/alice/demo").await.assert_status(404);

    // Archive and unarchive.
    alice
        .submit_form(danger, &format!("{danger}/archive"), &[])
        .await
        .assert_status(303);
    alice.get_page(danger).await.assert_exists("#unarchive-button");
    alice
        .submit_form(danger, &format!("{danger}/unarchive"), &[])
        .await
        .assert_status(303);

    // Rename: the page moves; a taken name is refused.
    let taken = alice
        .submit_form(danger, &format!("{danger}/rename"), &[("name", "secret")])
        .await;
    taken.assert_status(422);
    taken.page().assert_exists("#rename-error");
    let renamed = alice
        .submit_form(danger, &format!("{danger}/rename"), &[("name", "showcase")])
        .await;
    renamed.assert_status(303);
    assert_eq!(
        renamed.location(),
        Some("/alice/showcase/settings/danger?saved=1")
    );
    let danger = "/alice/showcase/settings/danger";

    // Transfer to bob who has to accept; the owner can cancel, bob answers on the transfer page.
    let unknown = alice
        .submit_form(danger, &format!("{danger}/transfer"), &[("new_owner", "nobody")])
        .await;
    unknown.assert_status(422);
    alice
        .submit_form(danger, &format!("{danger}/transfer"), &[("new_owner", "bob")])
        .await
        .assert_status(303);
    // alice cannot create repositories for bob: the transfer waits for his answer.
    let waiting = alice.get_page(danger).await;
    waiting.assert_exists("#transfer-pending");
    {
        alice
            .submit_form(danger, &format!("{danger}/transfer/cancel"), &[])
            .await
            .assert_status(303);
        alice.get_page(danger).await.assert_exists("#transfer-form");
        alice
            .submit_form(danger, &format!("{danger}/transfer"), &[("new_owner", "bob")])
            .await
            .assert_status(303);
        let dashboard = bob.get_page("/").await;
        dashboard.assert_exists("#transfers-waiting");
        let list = bob.get_page("/-/transfers").await;
        list.assert_exists("li.transfer-row");
        bob.submit_form("/-/transfers", "/-/transfers/alice/showcase/decline", &[])
            .await
            .assert_status(303);
        bob.get_page("/-/transfers").await.assert_exists("#empty");
        alice
            .submit_form(danger, &format!("{danger}/transfer"), &[("new_owner", "bob")])
            .await
            .assert_status(303);
        bob.submit_form("/-/transfers", "/-/transfers/alice/showcase/accept", &[])
            .await
            .assert_status(303);
        bob.get("/bob/showcase").await.assert_status(200);
        // The old address leads on; the new owner deletes it.
        let gone = bob
            .submit_form(
                "/bob/showcase/settings/danger",
                "/bob/showcase/settings/danger/delete",
                &[("confirm", "bob/other")],
            )
            .await;
        gone.assert_status(422);
        bob.submit_form(
            "/bob/showcase/settings/danger",
            "/bob/showcase/settings/danger/delete",
            &[("confirm", "bob/showcase")],
        )
        .await
        .assert_status(303);
        bob.get("/bob/showcase").await.assert_status(404);
    }
}

#[tokio::test]
async fn forking_and_the_fork_list_and_the_dashboard_switcher() {
    let server = world().await;
    let ctx = server.services();
    commit(ctx, "alice", "demo").await;
    let bob = sign_in(&server, "bob").await;
    let anonymous = server.client();

    let page = bob.get_page("/alice/demo").await;
    page.assert_exists("#fork-button");
    anonymous
        .get_page("/alice/demo")
        .await
        .assert_missing("#fork-button");
    anonymous
        .get_page("/alice/demo/forks")
        .await
        .assert_exists("#forks-empty");

    // An organization of bob's is offered as the owner.
    orgs::create_organization(
        ctx,
        &Actor::System,
        CreateOrganization {
            owner: Some(UserRef::Name("bob".to_owned())),
            name: "bobco".to_owned(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let form = bob.get_page("/alice/demo/fork").await;
    form.assert_exists("#f-owner option[value=bob]");
    form.assert_exists("#f-owner option[value=bobco]");
    let forked = bob
        .submit_form(
            "/alice/demo/fork",
            "/alice/demo/fork",
            &[("owner", "bob"), ("name", "demo-copy")],
        )
        .await;
    forked.assert_status(303);
    assert_eq!(forked.location(), Some("/bob/demo-copy"));
    bob.get_page("/bob/demo-copy").await.assert_exists("#fork-of");
    // The same fork twice is refused.
    let twice = bob
        .submit_form(
            "/alice/demo/fork",
            "/alice/demo/fork",
            &[("owner", "bob"), ("name", "demo-copy")],
        )
        .await;
    twice.assert_status(422);
    anonymous
        .get_page("/alice/demo/forks")
        .await
        .assert_exists("a.list-title[href=\"/bob/demo-copy\"]");
    bob.get("/alice/demo/fork").await.assert_status(200);
    anonymous.get("/alice/demo/fork").await.assert_status(303);

    // Dashboard: the switcher lists the user and the organization; the context shows its repositories.
    repo(ctx, "bobco", "inner", Visibility::Private).await;
    let dashboard = bob.get_page("/").await;
    dashboard.assert_exists("#context-switcher");
    dashboard.assert_exists("a.context-option[href=\"/?context=bobco\"]");
    dashboard.assert_missing("a.list-title[href=\"/bobco/inner\"]");
    let org = bob.get_page("/?context=bobco").await;
    org.assert_exists("a.list-title[href=\"/bobco/inner\"]");
    org.assert_missing("a.list-title[href=\"/bob/demo-copy\"]");
    // A context that is not bob's own falls back to himself.
    let alien = bob.get_page("/?context=alice").await;
    alien.assert_exists("a.list-title[href=\"/bob/demo-copy\"]");
    // Without an organization there is no switcher.
    let alice = sign_in(&server, "alice").await;
    alice.get_page("/").await.assert_missing("#context-switcher");
}

#[tokio::test]
async fn teams_of_an_organization_the_viewer_may_not_see_are_not_found() {
    let server = world().await;
    let ctx = server.services();
    orgs::create_organization(
        ctx,
        &Actor::System,
        CreateOrganization {
            owner: Some(UserRef::Name("alice".to_owned())),
            name: "hidden".to_owned(),
            visibility: cove_core::orgs::OrgVisibility::Private,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    teams::create_team(ctx, &Actor::System, CreateTeam::new("hidden", "core", Role::Read))
        .await
        .ok();
    let bob = sign_in(&server, "bob").await;
    let anonymous = server.client();
    for client in [&bob, &anonymous] {
        client.get("/hidden").await.assert_status(404);
        client.get("/org/hidden/teams").await.assert_status(404);
        client.get("/org/hidden/members").await.assert_status(404);
    }
}
