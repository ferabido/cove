//! The code search service (E07.5): permissions, validation, patterns, filters, context, cursors, caps.

use cove_git::code::TestEdit;
use cove_git::{GitRepo, repo_path};

use super::repos::{Fixture, user};
use super::repos_access::collaborate;
use crate::code::{self, SearchCode, SearchMode, SearchResults, SearchStatus};
use crate::repos::{RepoRef, Role, Visibility};
use crate::{Actor, Cursor, Error, codes};

const T: i64 = 1_767_225_600;

async fn repository(f: &Fixture, name: &str, visibility: Visibility) -> RepoRef {
    let repo = f.create(f.alice, name, visibility).await;
    let git = GitRepo::open(repo_path(f.storage().repos_dir(), repo.id.get())).unwrap();
    git.test_commit(
        "main",
        &[
            TestEdit::file("README.md", "# Demo\nUse the Widget here.\n"),
            TestEdit::file(
                "src/lib.rs",
                "pub fn widget() {}\npub fn other() {}\n// widget again\n",
            ),
            TestEdit::file("src/util/mod.rs", "fn widget_util() {}\n"),
            TestEdit::file("blob.bin", "\0widget\0"),
            TestEdit::file("notes.txt", "one\ntwo\nwidget three\nfour\nfive\n"),
        ],
        "first",
        T,
    )
    .unwrap();
    git.test_commit(
        "main",
        &[TestEdit::file("late.txt", "widget late\n")],
        "second",
        T + 10,
    )
    .unwrap();
    RepoRef::Id(repo.id)
}

fn search(repo: &RepoRef, query: &str) -> SearchCode {
    SearchCode {
        repo: repo.clone(),
        rev: None,
        query: query.into(),
        mode: SearchMode::Fixed,
        case_sensitive: false,
        whole_word: false,
        under: None,
        include: vec![],
        exclude: vec![],
        context: None,
        max_matches: None,
        max_files: None,
        max_bytes: None,
        cursor: None,
    }
}

fn paths(r: &SearchResults) -> Vec<&str> {
    r.files.iter().map(|f| f.path.as_str()).collect()
}

fn alice(f: &Fixture) -> Actor {
    user(f.alice, false)
}

#[tokio::test]
async fn private_repositories_are_not_found_and_readers_may_search() {
    let f = Fixture::new().await;
    let repo = repository(&f, "secret", Visibility::Private).await;
    let ctx = f.ctx();
    for actor in [Actor::Anonymous, user(f.bob, false)] {
        assert_eq!(
            code::search_code(ctx, &actor, search(&repo, "widget"))
                .await
                .unwrap_err(),
            Error::NotFound
        );
    }
    let RepoRef::Id(id) = repo else { unreachable!() };
    collaborate(&f, id, f.bob, Role::Read).await;
    let found = code::search_code(ctx, &user(f.bob, false), search(&RepoRef::Id(id), "widget"))
        .await
        .unwrap();
    assert_eq!(found.matches, 6);

    let public = repository(&f, "open", Visibility::Public).await;
    assert!(
        code::search_code(ctx, &Actor::Anonymous, search(&public, "widget"))
            .await
            .unwrap()
            .complete
    );
}

#[tokio::test]
async fn text_regex_case_and_filters() {
    let f = Fixture::new().await;
    let repo = repository(&f, "demo", Visibility::Public).await;
    let (ctx, actor) = (f.ctx(), alice(&f));

    let all = code::search_code(ctx, &actor, search(&repo, "widget"))
        .await
        .unwrap();
    assert_eq!(
        paths(&all),
        [
            "README.md",
            "late.txt",
            "notes.txt",
            "src/lib.rs",
            "src/util/mod.rs"
        ]
    );
    assert!(all.complete && all.next_cursor.is_none());
    assert_eq!(all.status, SearchStatus::Complete);
    assert_eq!(all.binary_files, ["blob.bin"]);
    assert_eq!(all.revision.name, "HEAD");

    let mut r = search(&repo, "Widget");
    r.case_sensitive = true;
    assert_eq!(
        paths(&code::search_code(ctx, &actor, r).await.unwrap()),
        ["README.md"]
    );

    let mut r = search(&repo, r"fn \w+\(\)");
    r.mode = SearchMode::Regex;
    r.include = vec!["*.rs".into()];
    r.exclude = vec!["src/util/**".into()];
    let found = code::search_code(ctx, &actor, r).await.unwrap();
    assert_eq!(paths(&found), ["src/lib.rs"]);
    assert_eq!(found.matches, 2);
    assert_eq!(found.files[0].lines[0].line, 1);
    assert_eq!(found.files[0].lines[0].column, Some(5));

    let mut r = search(&repo, "widget");
    r.under = Some("src".into());
    r.whole_word = true;
    assert_eq!(
        paths(&code::search_code(ctx, &actor, r).await.unwrap()),
        ["src/lib.rs"]
    );

    // Fixed text is not a regular expression.
    assert!(
        code::search_code(ctx, &actor, search(&repo, "wid.et"))
            .await
            .unwrap()
            .files
            .is_empty()
    );
}

#[tokio::test]
async fn context_lines() {
    let f = Fixture::new().await;
    let repo = repository(&f, "demo", Visibility::Public).await;
    let mut r = search(&repo, "three");
    r.context = Some(1);
    let found = code::search_code(f.ctx(), &alice(&f), r).await.unwrap();
    let lines: Vec<(u64, bool)> = found.files[0]
        .lines
        .iter()
        .map(|l| (l.line, l.is_match))
        .collect();
    assert_eq!(lines, [(2, false), (3, true), (4, false)]);
}

#[tokio::test]
async fn cursors_resume_on_the_same_commit() {
    let f = Fixture::new().await;
    let repo = repository(&f, "demo", Visibility::Public).await;
    let (ctx, actor) = (f.ctx(), alice(&f));
    let whole = code::search_code(ctx, &actor, search(&repo, "widget"))
        .await
        .unwrap();
    let expected: Vec<(String, u64)> = whole
        .files
        .iter()
        .flat_map(|file| file.lines.iter().map(|l| (file.path.clone(), l.line)))
        .collect();

    let mut seen = Vec::new();
    let mut cursor = None;
    let mut commit = None;
    let mut pages = 0;
    loop {
        let mut r = search(&repo, "widget");
        r.max_matches = Some(2);
        r.cursor = cursor.clone();
        let page = code::search_code(ctx, &actor, r).await.unwrap();
        pages += 1;
        assert!(page.matches <= 2);
        assert_eq!(
            *commit.get_or_insert(page.revision.commit.clone()),
            page.revision.commit
        );
        seen.extend(
            page.files
                .iter()
                .flat_map(|file| file.lines.iter().map(|l| (file.path.clone(), l.line))),
        );
        match page.next_cursor {
            Some(next) => {
                assert!(!page.complete);
                assert!(matches!(
                    page.status,
                    SearchStatus::MatchLimit | SearchStatus::FileLimit
                ));
                cursor = Some(next);
            }
            None => {
                assert!(page.complete);
                break;
            }
        }
    }
    assert_eq!(pages, 3);
    assert_eq!(seen, expected);

    // A cursor of another list or a damaged one is refused; the file cap stops with its own status.
    let mut r = search(&repo, "widget");
    r.cursor = Some(Cursor::from("nonsense".to_owned()));
    assert_eq!(
        code::search_code(ctx, &actor, r).await.unwrap_err(),
        Error::invalid("cursor", codes::INVALID)
    );
    let mut r = search(&repo, "widget");
    r.max_files = Some(1);
    let page = code::search_code(ctx, &actor, r).await.unwrap();
    assert_eq!(page.status, SearchStatus::FileLimit);
    assert_eq!(page.files.len(), 1);
}

#[tokio::test]
async fn size_cap_stops_the_search_and_says_so() {
    let f = Fixture::new().await;
    let repo = repository(&f, "demo", Visibility::Public).await;
    let mut r = search(&repo, "widget");
    r.max_bytes = Some(1);
    let page = code::search_code(f.ctx(), &alice(&f), r).await.unwrap();
    assert_eq!(page.status, SearchStatus::ByteLimit);
    assert_eq!(page.matches, 1);
    assert!(page.next_cursor.is_some());
}

#[tokio::test]
async fn validation() {
    let f = Fixture::new().await;
    let repo = repository(&f, "demo", Visibility::Public).await;
    let (ctx, actor) = (f.ctx(), alice(&f));
    let bad = |field: &str, code: &'static str| Error::invalid(field.to_owned(), code);

    let r = search(&repo, "");
    assert_eq!(
        code::search_code(ctx, &actor, r).await.unwrap_err(),
        bad("query", codes::REQUIRED)
    );
    let r = search(&repo, &"x".repeat(2000));
    assert_eq!(
        code::search_code(ctx, &actor, r).await.unwrap_err(),
        bad("query", codes::TOO_LONG)
    );
    let mut r = search(&repo, "(");
    r.mode = SearchMode::Regex;
    assert_eq!(
        code::search_code(ctx, &actor, r).await.unwrap_err(),
        bad("query", codes::INVALID)
    );
    let mut r = search(&repo, "a");
    r.rev = Some("nope".into());
    assert_eq!(
        code::search_code(ctx, &actor, r).await.unwrap_err(),
        bad("revision", codes::UNKNOWN)
    );
    let mut r = search(&repo, "a");
    r.under = Some("../x".into());
    assert_eq!(
        code::search_code(ctx, &actor, r).await.unwrap_err(),
        bad("path", codes::INVALID)
    );
    let mut r = search(&repo, "a");
    r.include = vec!["".into()];
    assert_eq!(
        code::search_code(ctx, &actor, r).await.unwrap_err(),
        bad("include", codes::INVALID)
    );
    let mut r = search(&repo, "a");
    r.exclude = vec!["x".into(); 30];
    assert_eq!(
        code::search_code(ctx, &actor, r).await.unwrap_err(),
        bad("exclude", codes::TOO_LONG)
    );
    let mut r = search(&repo, "a");
    r.context = Some(99);
    assert_eq!(
        code::search_code(ctx, &actor, r).await.unwrap_err(),
        bad("context", codes::OUT_OF_RANGE)
    );
    let mut r = search(&repo, "a");
    r.max_matches = Some(10_000);
    assert_eq!(
        code::search_code(ctx, &actor, r).await.unwrap_err(),
        bad("max_matches", codes::OUT_OF_RANGE)
    );
}
