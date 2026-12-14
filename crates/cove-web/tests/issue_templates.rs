//! E10.14 through a real server: the chooser, the new issue page from a Markdown template and from a YAML
//! form (answers become the body, required fields are checked), `config.yml` and the redirect when a
//! repository has no templates.

use cove_core::repos::{self, CreateRepository, Visibility};
use cove_core::users::{self, CreateUser, Password, UserRef};
use cove_core::{Actor, Ctx};
use cove_test::{GitClient, RepoFixture, TestClient, TestServer};

const PASSWORD: &str = "a long setup passphrase";

const BUG_FORM: &str = r#"name: Bug Report
about: File a **bug** report
title: "[Bug]: "
labels: ["bug"]
body:
  - type: markdown
    attributes:
      value: Thanks for taking the time!
  - type: textarea
    id: what-happened
    attributes:
      label: What happened?
    validations:
      required: true
  - type: dropdown
    id: version
    attributes:
      label: Version
      options: [1.0.2 (Default), 1.0.3 (Edge)]
      default: 0
  - type: checkboxes
    id: terms
    attributes:
      label: Code of Conduct
      options:
        - label: I agree
          required: true
"#;

const QUESTION_MD: &str = "---\nname: Question\nabout: Ask us anything\ntitle: \"[Q] \"\nlabels: [question]\nassignees: [alice]\n---\nWhat do you want to know?\n";

const CONFIG: &str = "blank_issues_enabled: false\ncontact_links:\n  - name: Chat\n    url: https://chat.example.com\n    about: Ask in the chat\n";

async fn user(ctx: &Ctx, name: &str) {
    let input = CreateUser {
        name: name.to_owned(),
        email: format!("{name}@example.com"),
        password: Some(Password::new(PASSWORD)),
        ..Default::default()
    };
    users::create_user(ctx, &Actor::System, input).await.unwrap();
}

async fn sign_in(client: &TestClient, login: &str) {
    client
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", login), ("password", PASSWORD), ("redirect_to", "/")],
        )
        .await
        .assert_status(303);
}

async fn repo(ctx: &Ctx, name: &str) -> i64 {
    let created = repos::create_repository(
        ctx,
        &Actor::System,
        CreateRepository {
            owner: Some(UserRef::Name("alice".to_owned())),
            name: name.to_owned(),
            visibility: Visibility::Public,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    created.id.get()
}

fn push(git: &GitClient, server: &TestServer, id: i64, fixture: &RepoFixture, name: &str) {
    let source = fixture.build_bare(git, git.env().root().join(format!("{name}.git")));
    let dir = server
        .data_dir()
        .join("repos")
        .join(format!("{:02x}", id.rem_euclid(256)))
        .join(format!("{id}.git"));
    git.run(source.path(), ["push", "-q", "--mirror", dir.to_str().unwrap()]);
}

#[tokio::test]
async fn the_chooser_and_the_new_issue_pages_use_the_templates() {
    let Some(git) = GitClient::find() else {
        return;
    };
    let server = TestServer::start().await;
    let ctx = server.services();
    let admin = CreateUser {
        name: "root".into(),
        email: "root@example.com".into(),
        password: Some(Password::new(PASSWORD)),
        ..Default::default()
    };
    users::bootstrap_admin(ctx, &Actor::System, admin).await.unwrap();
    user(ctx, "alice").await;
    user(ctx, "bob").await;
    repo(ctx, "plain").await;
    let demo = repo(ctx, "demo").await;
    push(
        &git,
        &server,
        demo,
        &RepoFixture::new().commit(
            "Templates",
            &[
                (".gitea/ISSUE_TEMPLATE/bug.yaml", BUG_FORM),
                (".gitea/ISSUE_TEMPLATE/question.md", QUESTION_MD),
                (".gitea/ISSUE_TEMPLATE/config.yml", CONFIG),
            ],
        ),
        "demo",
    );
    let bob = server.client();
    sign_in(&bob, "bob").await;

    // No templates: the chooser leads straight to the ordinary form.
    let response = bob.get("/alice/plain/issues/new/choose").await;
    response.assert_status(303);
    assert_eq!(response.location(), Some("/alice/plain/issues/new"));
    // The list's button goes through the chooser.
    bob.get_page("/alice/demo/issues")
        .await
        .assert_exists("#new-issue[href=\"/alice/demo/issues/new/choose\"]");

    // The chooser: two templates, no blank issue (config.yml), the contact link.
    let page = bob.get_page("/alice/demo/issues/new/choose").await;
    page.assert_count("#template-list .choose-item", 3);
    page.assert_missing("#blank-issue");
    page.assert_exists(
        "#template-list a[href=\"/alice/demo/issues/new?template=.gitea/ISSUE_TEMPLATE/bug.yaml\"]",
    );
    page.assert_exists("#template-list a[href=\"https://chat.example.com\"][rel~=nofollow]");

    // A Markdown template pre-fills the ordinary form.
    let page = bob
        .get_page("/alice/demo/issues/new?template=.gitea/ISSUE_TEMPLATE/question.md")
        .await;
    page.assert_exists("#new-issue-form input[name=title][value=\"[Q] \"]");
    assert!(
        page.text("#new-issue-form textarea[name=body]")
            .contains("What do you want to know?")
    );

    // A form template has its fields; markdown shows, the first option is chosen.
    let url = "/alice/demo/issues/new?template=.gitea/ISSUE_TEMPLATE/bug.yaml";
    let page = bob.get_page(url).await;
    page.assert_exists("#issue-form input[name=title][value=\"[Bug]: \"]");
    page.assert_exists("#issue-form textarea[name=form-field-what-happened][required]");
    page.assert_exists("#issue-form select[name=form-field-version] option[selected][value=\"0\"]");
    page.assert_exists("#issue-form input[type=checkbox][name=form-field-terms-0]");
    page.assert_exists("#issue-form input[name=template][value=\".gitea/ISSUE_TEMPLATE/bug.yaml\"]");

    // A required answer missing: the form again, with what was typed.
    let refused = bob
        .submit_form(
            url,
            "/alice/demo/issues/new",
            &[
                ("template", ".gitea/ISSUE_TEMPLATE/bug.yaml"),
                ("title", "Crash"),
                ("form-field-version", "1"),
            ],
        )
        .await;
    refused.assert_status(422);
    let page = refused.page();
    page.assert_exists("#field-form-field-what-happened .field-error");
    page.assert_exists("#field-form-field-terms .field-error");
    page.assert_exists("#issue-form input[name=title][value=\"Crash\"]");
    page.assert_exists("#issue-form select option[selected][value=\"1\"]");

    // A complete form opens the issue with the body from the answers.
    let done = bob
        .submit_form(
            url,
            "/alice/demo/issues/new",
            &[
                ("template", ".gitea/ISSUE_TEMPLATE/bug.yaml"),
                ("title", "Crash"),
                ("form-field-what-happened", "It crashed"),
                ("form-field-version", "1"),
                ("form-field-terms-0", "on"),
            ],
        )
        .await;
    done.assert_status(303);
    assert_eq!(done.location(), Some("/alice/demo/issues/1"));
    let issue = bob.get_page("/alice/demo/issues/1").await;
    assert_eq!(issue.text("#issue-heading"), "Crash");
    let body = issue.text("#issue-body .markdown");
    for part in ["What happened?", "It crashed", "1.0.3 (Edge)", "I agree"] {
        assert!(body.contains(part), "{part} in {body}");
    }

    // An unknown template leaves the blank form.
    bob.get_page("/alice/demo/issues/new?template=nope.md")
        .await
        .assert_exists("#new-issue-form");
}
