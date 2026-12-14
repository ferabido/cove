//! The template tools (E10.14) through an MCP client, on a repository with templates in `.gitea` and
//! `.github` pushed by the git program (as a client).

mod support;

use cove_test::{GitClient, RepoFixture, TestServer};
use serde_json::json;
use support::{connect, create_token, create_user};

const BUG_FORM: &str = r#"name: Bug Report
about: File a bug report
title: "[Bug]: "
labels: ["bug"]
assignees: ["owner"]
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
        - label: I agree to follow this project's Code of Conduct
          required: true
"#;

const QUESTION_MD: &str = "---\nname: \"Question\"\nabout: \"Ask us anything\"\ntitle: \"[Q] \"\nlabels:\n  - question\nref: main\n---\nWhat do you want to know?\n";

const CONFIG: &str = "blank_issues_enabled: false\ncontact_links:\n  - name: Gitea\n    url: https://gitea.com\n    about: Visit the Gitea Website\n";

#[tokio::test]
async fn templates_are_listed_read_and_used() {
    let Some(git) = GitClient::find() else {
        return;
    };
    let server = TestServer::start().await;
    create_user(server.services(), "owner", None, false).await;
    let token = create_token(server.services(), "owner", "all").await;
    let client = connect(&server.url("/mcp?toolsets=all"), Some(&token)).await;
    let repo = client
        .call("create_repository", json!({"name": "site"}))
        .await
        .unwrap();
    let id = repo["id"].as_i64().unwrap();
    client
        .call(
            "create_label",
            json!({"repository": id, "name": "bug", "color": "#d73a4a"}),
        )
        .await
        .unwrap();

    // No commits, no templates.
    let none = client
        .call("list_issue_templates", json!({"repository": id}))
        .await
        .unwrap();
    assert!(none["templates"].as_array().unwrap().is_empty());
    assert_eq!(none["blank_issues_enabled"], true);

    let source = RepoFixture::new()
        .commit(
            "Templates",
            &[
                (".gitea/ISSUE_TEMPLATE/bug.yaml", BUG_FORM),
                (".gitea/ISSUE_TEMPLATE/question.md", QUESTION_MD),
                (".gitea/ISSUE_TEMPLATE/config.yml", CONFIG),
                (".gitea/ISSUE_TEMPLATE/broken.yml", "name: only a name\n"),
                (".github/PULL_REQUEST_TEMPLATE.md", "## What changed?\n"),
                ("ISSUE_TEMPLATE.md", "Describe the problem.\n"),
            ],
        )
        .build_bare(&git, git.env().root().join("source.git"));
    // The place of a repository: `repos/<id mod 256 in hex>/<id>.git`.
    let dir = server
        .data_dir()
        .join("repos")
        .join(format!("{:02x}", id.rem_euclid(256)))
        .join(format!("{id}.git"));
    git.run(source.path(), ["push", "-q", "--mirror", dir.to_str().unwrap()]);

    let list = client
        .call("list_issue_templates", json!({"repository": id}))
        .await
        .unwrap();
    assert_eq!(list["branch"], "main");
    assert_eq!(list["blank_issues_enabled"], false);
    assert_eq!(list["contact_links"][0]["url"]["untrusted"], true);
    assert_eq!(list["contact_links"][0]["url"]["text"], "https://gitea.com");
    let files: Vec<&str> = list["templates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["file"].as_str().unwrap())
        .collect();
    assert_eq!(
        files,
        [
            ".gitea/ISSUE_TEMPLATE/bug.yaml",
            ".gitea/ISSUE_TEMPLATE/question.md",
            "ISSUE_TEMPLATE.md"
        ]
    );
    assert_eq!(list["templates"][0]["kind"], "form");
    assert_eq!(list["templates"][0]["name"]["text"], "Bug Report");
    assert_eq!(list["invalid"][0]["file"], ".gitea/ISSUE_TEMPLATE/broken.yml");
    assert_eq!(list["invalid"][0]["code"], "required");
    assert_eq!(list["invalid"][0]["path"], "about");

    let form = client
        .call(
            "get_issue_template",
            json!({"repository": id, "file": ".gitea/ISSUE_TEMPLATE/bug.yaml"}),
        )
        .await
        .unwrap();
    let fields = form["fields"].as_array().unwrap();
    assert_eq!(fields.len(), 4);
    assert_eq!(fields[1]["key"], "what-happened");
    assert_eq!(fields[1]["required"], true);
    assert_eq!(fields[0]["in_body"], false);
    assert_eq!(fields[2]["options"][1]["label"]["text"], "1.0.3 (Edge)");
    let markdown = client
        .call(
            "get_issue_template",
            json!({"repository": id, "file": ".gitea/ISSUE_TEMPLATE/question.md"}),
        )
        .await
        .unwrap();
    assert_eq!(markdown["text"]["text"], "What do you want to know?\n");
    assert_eq!(markdown["git_ref"], "main");
    let missing = client
        .call("get_issue_template", json!({"repository": id, "file": "nope.md"}))
        .await
        .unwrap_err();
    assert_eq!(missing["code"], "not_found");

    let prs = client
        .call("list_pull_request_templates", json!({"repository": id}))
        .await
        .unwrap();
    assert_eq!(prs["templates"][0]["file"], ".github/PULL_REQUEST_TEMPLATE.md");
    assert_eq!(prs["templates"][0]["content"]["text"], "## What changed?\n");

    // A required answer is missing.
    let refused = client
        .call(
            "create_issue_from_template",
            json!({"repository": id, "file": ".gitea/ISSUE_TEMPLATE/bug.yaml", "title": "Crash",
                   "answers": {"version": "1.0.3 (Edge)"}}),
        )
        .await
        .unwrap_err();
    let refused = refused["fields"].as_array().unwrap();
    assert_eq!(refused[0]["field"], "answers.what-happened");
    assert_eq!(refused[0]["code"], "required");

    let created = client
        .call(
            "create_issue_from_template",
            json!({"repository": id, "file": ".gitea/ISSUE_TEMPLATE/bug.yaml",
                   "answers": {"what-happened": "It crashed", "version": "1.0.3 (Edge)",
                               "terms": ["I agree to follow this project's Code of Conduct"]}}),
        )
        .await
        .unwrap();
    assert_eq!(created["number"], 1);
    assert_eq!(created["title"]["text"], "[Bug]:");
    assert_eq!(created["labels_set"], json!(["bug"]));
    assert_eq!(created["assignees_set"], json!(["owner"]));
    let issue = client
        .call("get_issue", json!({"repository": id, "number": 1}))
        .await
        .unwrap();
    assert_eq!(
        issue["body"]["text"],
        "### What happened?\n\nIt crashed\n\n### Version\n\n1.0.3 (Edge)\n\n### Code of Conduct\n\n- [x] I agree to follow this project's Code of Conduct\n"
    );

    // A Markdown template starts the body with its text and sets its label (missing labels are skipped).
    let question = client
        .call(
            "create_issue_from_template",
            json!({"repository": id, "file": ".gitea/ISSUE_TEMPLATE/question.md", "title": "How?"}),
        )
        .await
        .unwrap();
    assert_eq!(question["skipped"], json!(["label question"]));
    let issue = client
        .call("get_issue", json!({"repository": id, "number": 2}))
        .await
        .unwrap();
    assert_eq!(issue["body"]["text"], "What do you want to know?\n");
    server.assert_no_child_processes();
}
