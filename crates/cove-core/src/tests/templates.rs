//! Template repositories (E17.10): generation with Gitea's variable names.

use super::repos::{Fixture, user};
use crate::code::{self, ListDirectory, ReadFile};
use crate::code_write::{self, CommitFiles, ExpectedFile, FileData, FileOp};
use crate::repos::{RepoRef, Visibility};
use crate::repos::{UpdateRepositoryFeatures, update_repository_features};
use crate::templates::{self, GenerateFromTemplate};
use crate::{Actor, Error, PageRequest};

fn write(path: &str, text: &str) -> FileOp {
    FileOp::Write {
        path: path.into(),
        content: FileData::Text(text.into()),
        mode: None,
        expect: ExpectedFile::Any,
    }
}

async fn text(f: &Fixture, actor: &Actor, repo: &str, path: &str) -> String {
    code::read_file(
        f.ctx(),
        actor,
        ReadFile {
            repo: RepoRef::name("alice", repo),
            rev: None,
            path: path.into(),
            lines: None,
            max_bytes: None,
        },
    )
    .await
    .unwrap()
    .text
    .unwrap()
}

async fn paths(f: &Fixture, actor: &Actor, repo: &str, dir: &str) -> Vec<String> {
    code::list_directory(
        f.ctx(),
        actor,
        ListDirectory {
            repo: RepoRef::name("alice", repo),
            rev: None,
            path: dir.into(),
            last_commits: false,
            page: PageRequest::first(),
        },
    )
    .await
    .unwrap()
    .entries
    .items
    .into_iter()
    .map(|e| e.path)
    .collect()
}

#[tokio::test]
async fn a_new_repository_is_generated_with_expanded_variables() {
    let f = Fixture::new().await;
    let (alice, bob) = (user(f.alice, false), user(f.bob, false));
    let tpl = f.create(f.alice, "base-template", Visibility::Public).await.id;
    code_write::commit_files(
        f.ctx(),
        &alice,
        CommitFiles {
            repo: RepoRef::Id(tpl),
            branch: "main".into(),
            create_branch: true,
            start: None,
            expected_tip: None,
            files: vec![
                write(
                    ".gitea/template",
                    "# expanded files\nREADME.md\nsrc/**\n$REPO_NAME_KEBAB.conf\n",
                ),
                write(
                    "README.md",
                    "# $REPO_NAME\n$REPO_DESCRIPTION by $REPO_OWNER (from $TEMPLATE_NAME, $TEMPLATE_OWNER)\n\
                     $REPO_NAME_UPPER $REPO_NAME_LOWER $REPO_NAME_CAMEL $REPO_NAME_PASCAL $REPO_NAME_SNAKE \
                     $REPO_NAME_KEBAB $REPO_NAME_TITLE\n${REPO_NAME}x $REPO_LINK $TEMPLATE_LINK\n",
                ),
                write("src/main.rs", "// $REPO_NAME_SNAKE\nfn main() {}\n"),
                write("src/$REPO_NAME_SNAKE.rs", "pub struct $REPO_NAME_PASCAL;\n"),
                write("notes.txt", "$REPO_NAME stays\n"),
            ],
            message: "template".into(),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
    .unwrap();
    let input = |name: &str| GenerateFromTemplate {
        template: RepoRef::Id(tpl),
        owner: None,
        name: name.into(),
        description: Some("A fresh one".into()),
        visibility: Some(Visibility::Public),
        git_content: true,
        topics: false,
    };

    // Not a template yet.
    assert!(matches!(
        templates::generate_from_template(f.ctx(), &bob, input("my-app")).await,
        Err(Error::Invalid { .. })
    ));
    update_repository_features(
        f.ctx(),
        &alice,
        RepoRef::Id(tpl),
        UpdateRepositoryFeatures {
            is_template: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    crate::topics::set_repository_topics(f.ctx(), &alice, RepoRef::Id(tpl), vec!["starter".into()])
        .await
        .unwrap();

    let generated = templates::generate_from_template(f.ctx(), &alice, input("My_App"))
        .await
        .unwrap();
    assert_eq!(generated.full_name, "alice/My_App");
    assert_eq!(generated.description, "A fresh one");
    assert!(!generated.empty);
    let readme = text(&f, &alice, "My_App", "README.md").await;
    assert!(
        readme.starts_with("# My_App\nA fresh one by alice (from base-template, alice)\n"),
        "{readme}"
    );
    assert!(
        readme.contains("MY_APP my_app myApp MyApp my_app my-app My_App\n"),
        "{readme}"
    );
    assert!(
        readme.contains("My_Appx /alice/My_App /alice/base-template"),
        "{readme}"
    );
    assert_eq!(
        text(&f, &alice, "My_App", "src/main.rs").await,
        "// my_app\nfn main() {}\n"
    );
    assert_eq!(
        text(&f, &alice, "My_App", "src/my_app.rs").await,
        "pub struct MyApp;\n"
    );
    assert_eq!(
        text(&f, &alice, "My_App", "notes.txt").await,
        "$REPO_NAME stays\n",
        "not listed: unchanged"
    );
    assert_eq!(
        paths(&f, &alice, "My_App", "").await,
        [".gitea", "src", "README.md", "notes.txt"]
    );

    // Another user may generate from a public template; topics are copied on request.
    let mut with_topics = input("copy");
    with_topics.topics = true;
    with_topics.owner = Some(crate::users::UserRef::Name("bob".into()));
    with_topics.git_content = false;
    let copy = templates::generate_from_template(f.ctx(), &bob, with_topics)
        .await
        .unwrap();
    assert_eq!(copy.owner.name, "bob");
    assert!(copy.empty, "no content was asked for");
    assert_eq!(
        crate::topics::list_repository_topics(f.ctx(), &bob, RepoRef::Id(copy.id))
            .await
            .unwrap(),
        ["starter"]
    );

    // A taken name leaves nothing behind; a template nobody may read does not exist.
    assert!(
        templates::generate_from_template(f.ctx(), &alice, input("My_App"))
            .await
            .is_err()
    );
    let hidden = f.create(f.alice, "hidden", Visibility::Private).await.id;
    update_repository_features(
        f.ctx(),
        &alice,
        RepoRef::Id(hidden),
        UpdateRepositoryFeatures {
            is_template: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut secret = input("stolen");
    secret.template = RepoRef::Id(hidden);
    assert!(matches!(
        templates::generate_from_template(f.ctx(), &bob, secret).await,
        Err(Error::NotFound)
    ));
}
