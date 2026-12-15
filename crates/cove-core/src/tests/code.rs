//! The code services (E07.1, E07.2): permission checks, validation, pagination, budgets and every kind
//! of file content. History is written through the library (`GitRepo::test_commit`).

use std::pin::Pin;

use bytes::Bytes;
use cove_git::code::TestEdit;
use cove_git::{GitRepo, repo_path};
use futures_core::Stream;

use super::repos::{Fixture, user};
use super::repos_access::collaborate;
use crate::code::{
    self, ContentKind, EntryKind, FindFiles, LastCommitsStatus, LineRange, ListBranches, ListDirectory,
    ListTags, ReadFile, ReadRaw, RevisionKind, TextEncoding,
};
use crate::repos::{RepoRef, Role, Visibility};
use crate::{Actor, Cursor, Error, PageRequest, codes};

const T: i64 = 1_767_225_600;

/// A repository `name` of alice with three commits on `main` and a branch `feature/x`.
async fn history(f: &Fixture, name: &str, visibility: Visibility) -> (RepoRef, GitRepo) {
    let repo = f.create(f.alice, name, visibility).await;
    let path = repo_path(f.storage().repos_dir(), repo.id.get());
    let git = GitRepo::open(path).unwrap();
    let c1 = git
        .test_commit("main", &[TestEdit::file("README.md", "# demo\n")], "first", T)
        .unwrap();
    git.test_commit(
        "main",
        &[
            TestEdit::file("src/lib.rs", "pub fn f() {}\n"),
            TestEdit::file("src/main.rs", "fn main() {}\n"),
        ],
        "second",
        T + 10,
    )
    .unwrap();
    git.test_commit(
        "main",
        &[TestEdit::file("README.md", "# demo\nmore\n")],
        "third",
        T + 20,
    )
    .unwrap();
    git.set_reference("refs/heads/feature/x", c1).unwrap();
    git.test_commit("feature/x", &[TestEdit::file("x.txt", "x\n")], "x1", T + 30)
        .unwrap();
    git.set_reference("refs/tags/v1", c1).unwrap();
    (RepoRef::Id(repo.id), git)
}

fn alice(f: &Fixture) -> Actor {
    user(f.alice, false)
}

fn rev(name: &str) -> Option<String> {
    Some(name.to_owned())
}

fn invalid(field: &str, code: &str) -> Error {
    Error::invalid(
        field.to_owned(),
        match code {
            "unknown" => codes::UNKNOWN,
            "invalid" => codes::INVALID,
            "ambiguous" => code::codes::AMBIGUOUS,
            "not_a_directory" => code::codes::NOT_A_DIRECTORY,
            "not_a_file" => code::codes::NOT_A_FILE,
            "too_large" => code::codes::TOO_LARGE,
            "out_of_range" => codes::OUT_OF_RANGE,
            "required" => codes::REQUIRED,
            "too_long" => codes::TOO_LONG,
            other => panic!("{other}"),
        },
    )
}

fn read(repo: &RepoRef, path: &str) -> ReadFile {
    ReadFile {
        repo: repo.clone(),
        rev: None,
        path: path.into(),
        lines: None,
        max_bytes: None,
    }
}

#[tokio::test]
async fn private_repositories_are_not_found_by_every_code_service() {
    let f = Fixture::new().await;
    let (repo, _git) = history(&f, "secret", Visibility::Private).await;
    let ctx = f.ctx();
    let readers = [Actor::Anonymous, user(f.bob, false)];
    for actor in &readers {
        assert_eq!(
            code::resolve_revision(ctx, actor, repo.clone(), None)
                .await
                .unwrap_err(),
            Error::NotFound
        );
        let branches = ListBranches {
            repo: repo.clone(),
            query: None,
            divergence: false,
            page: PageRequest::first(),
        };
        assert_eq!(
            code::list_branches(ctx, actor, branches).await.unwrap_err(),
            Error::NotFound
        );
        let tags = ListTags {
            repo: repo.clone(),
            query: None,
            divergence: false,
            page: PageRequest::first(),
        };
        assert_eq!(
            code::list_tags(ctx, actor, tags).await.unwrap_err(),
            Error::NotFound
        );
        let dir = ListDirectory {
            repo: repo.clone(),
            rev: None,
            path: String::new(),
            last_commits: false,
            page: PageRequest::first(),
        };
        assert_eq!(
            code::list_directory(ctx, actor, dir).await.unwrap_err(),
            Error::NotFound
        );
        let find = FindFiles {
            repo: repo.clone(),
            rev: None,
            query: "readme".into(),
            under: None,
            limit: None,
        };
        assert_eq!(
            code::find_files(ctx, actor, find).await.unwrap_err(),
            Error::NotFound
        );
        assert_eq!(
            code::stat_path(ctx, actor, repo.clone(), None, "README.md")
                .await
                .unwrap_err(),
            Error::NotFound
        );
        assert_eq!(
            code::read_file(ctx, actor, read(&repo, "README.md"))
                .await
                .unwrap_err(),
            Error::NotFound
        );
        let raw = ReadRaw {
            repo: repo.clone(),
            rev: None,
            path: "README.md".into(),
            offset: None,
            length: None,
        };
        assert_eq!(
            code::read_raw(ctx, actor, raw).await.unwrap_err(),
            Error::NotFound
        );
    }
    // The owner and a reader collaborator may.
    code::read_file(ctx, &alice(&f), read(&repo, "README.md"))
        .await
        .unwrap();
    let RepoRef::Id(id) = repo.clone() else {
        unreachable!()
    };
    collaborate(&f, id, f.bob, Role::Read).await;
    code::read_file(ctx, &user(f.bob, false), read(&repo, "README.md"))
        .await
        .unwrap();
}

#[tokio::test]
async fn public_repositories_are_readable_anonymously() {
    let f = Fixture::new().await;
    let (repo, _git) = history(&f, "open", Visibility::Public).await;
    let found = code::read_file(f.ctx(), &Actor::Anonymous, read(&repo, "README.md"))
        .await
        .unwrap();
    assert_eq!(found.text.as_deref(), Some("# demo\nmore\n"));
}

#[tokio::test]
async fn revisions_resolve_and_mistakes_become_invalid_fields() {
    let f = Fixture::new().await;
    let (repo, _git) = history(&f, "demo", Visibility::Public).await;
    let a = alice(&f);
    let head = code::resolve_revision(f.ctx(), &a, repo.clone(), None)
        .await
        .unwrap();
    assert_eq!((head.kind, head.name.as_str()), (RevisionKind::Head, "HEAD"));
    let feature = code::resolve_revision(f.ctx(), &a, repo.clone(), Some("feature/x"))
        .await
        .unwrap();
    assert_eq!(feature.ref_name.as_deref(), Some("refs/heads/feature/x"));
    let short = code::resolve_revision(f.ctx(), &a, repo.clone(), Some(&head.commit[..10]))
        .await
        .unwrap();
    assert_eq!(short.commit, head.commit);
    assert_eq!(
        code::resolve_revision(f.ctx(), &a, repo.clone(), Some("nope"))
            .await
            .unwrap_err(),
        invalid("revision", "unknown")
    );
    assert_eq!(
        code::resolve_revision(f.ctx(), &a, repo.clone(), Some(&"x".repeat(2000)))
            .await
            .unwrap_err(),
        invalid("revision", "too_long")
    );
    // A repository without commits has no HEAD.
    let empty = f.create(f.alice, "empty", Visibility::Public).await;
    assert_eq!(
        code::resolve_revision(f.ctx(), &a, RepoRef::Id(empty.id), None)
            .await
            .unwrap_err(),
        invalid("revision", "unknown")
    );
    let page = code::list_branches(
        f.ctx(),
        &a,
        ListBranches {
            repo: RepoRef::Id(empty.id),
            query: None,
            divergence: true,
            page: PageRequest::first(),
        },
    )
    .await
    .unwrap();
    assert!(page.items.is_empty() && page.next_cursor.is_none());
}

#[tokio::test]
async fn branches_and_tags_page_with_cursors_and_divergence() {
    let f = Fixture::new().await;
    let (repo, _git) = history(&f, "demo", Visibility::Public).await;
    let a = alice(&f);
    let input = |page| ListBranches {
        repo: repo.clone(),
        query: None,
        divergence: true,
        page,
    };
    let first = code::list_branches(f.ctx(), &a, input(PageRequest::first().with_limit(1)))
        .await
        .unwrap();
    assert_eq!(first.items[0].name, "feature/x");
    assert_eq!(
        first.items[0].divergence.map(|d| (d.ahead, d.behind)),
        Some((1, 2))
    );
    let cursor = first.next_cursor.clone().unwrap();
    let second = code::list_branches(
        f.ctx(),
        &a,
        input(PageRequest::after(cursor.clone()).with_limit(1)),
    )
    .await
    .unwrap();
    assert_eq!(second.items[0].name, "main");
    assert!(second.items[0].is_default);
    assert!(second.next_cursor.is_none());
    // A cursor of another list, or a made-up one, is refused.
    let tags_cursor = Cursor::from("garbage".to_owned());
    assert_eq!(
        code::list_branches(f.ctx(), &a, input(PageRequest::after(tags_cursor)))
            .await
            .unwrap_err(),
        invalid("cursor", "invalid")
    );

    let tags = code::list_tags(
        f.ctx(),
        &a,
        ListTags {
            repo: repo.clone(),
            query: Some("v".into()),
            divergence: false,
            page: PageRequest::first(),
        },
    )
    .await
    .unwrap();
    assert_eq!(tags.items.len(), 1);
    assert_eq!(tags.items[0].name, "v1");
    assert!(tags.items[0].tag_object.is_none());
    // The cursor of the tags list does not fit the branches list.
    let cut = code::list_tags(
        f.ctx(),
        &a,
        ListTags {
            repo: repo.clone(),
            query: None,
            divergence: false,
            page: PageRequest::first().with_limit(1),
        },
    )
    .await
    .unwrap();
    assert!(cut.next_cursor.is_none());
}

#[tokio::test]
async fn directories_page_and_report_last_commits() {
    let f = Fixture::new().await;
    let (repo, git) = history(&f, "demo", Visibility::Public).await;
    git.test_commit(
        "main",
        &[TestEdit::Executable("run.sh".into(), b"#!/bin/sh\n".to_vec())],
        "script",
        T + 40,
    )
    .unwrap();
    let a = alice(&f);
    let list = |page, last_commits| ListDirectory {
        repo: repo.clone(),
        rev: None,
        path: String::new(),
        last_commits,
        page,
    };
    let all = code::list_directory(f.ctx(), &a, list(PageRequest::first(), true))
        .await
        .unwrap();
    assert_eq!(all.last_commits, LastCommitsStatus::Complete);
    assert_eq!(all.total_entries, 3);
    let kinds: Vec<_> = all
        .entries
        .items
        .iter()
        .map(|e| (e.name.as_str(), e.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            ("src", EntryKind::Directory),
            ("README.md", EntryKind::File),
            ("run.sh", EntryKind::Executable)
        ]
    );
    let summaries: Vec<_> = all
        .entries
        .items
        .iter()
        .map(|e| e.last_commit.as_ref().unwrap().summary.as_str())
        .collect();
    assert_eq!(summaries, ["second", "third", "script"]);

    // Pages of one entry follow the cursor to the end.
    let mut names = Vec::new();
    let mut page = PageRequest::first().with_limit(1);
    loop {
        let got = code::list_directory(f.ctx(), &a, list(page.clone(), false))
            .await
            .unwrap();
        assert_eq!(got.last_commits, LastCommitsStatus::NotRequested);
        names.extend(got.entries.items.iter().map(|e| e.name.clone()));
        match got.entries.next_cursor {
            Some(cursor) => page = PageRequest::after(cursor).with_limit(1),
            None => break,
        }
    }
    assert_eq!(names, ["src", "README.md", "run.sh"]);

    let sub = ListDirectory {
        path: "/src/".into(),
        ..list(PageRequest::first(), false)
    };
    let sub = code::list_directory(f.ctx(), &a, sub).await.unwrap();
    assert_eq!(sub.path, "src");
    assert_eq!(sub.entries.items[0].path, "src/lib.rs");
    let at_tag = ListDirectory {
        rev: rev("v1"),
        ..list(PageRequest::first(), false)
    };
    let at_tag = code::list_directory(f.ctx(), &a, at_tag).await.unwrap();
    assert_eq!(at_tag.total_entries, 1);

    for (path, expected) in [
        ("README.md", invalid("path", "not_a_directory")),
        ("missing", invalid("path", "unknown")),
        ("a/../b", invalid("path", "invalid")),
    ] {
        let input = ListDirectory {
            path: path.into(),
            ..list(PageRequest::first(), false)
        };
        assert_eq!(
            code::list_directory(f.ctx(), &a, input).await.unwrap_err(),
            expected,
            "{path}"
        );
    }
}

#[tokio::test]
async fn files_are_found_by_fuzzy_path() {
    let f = Fixture::new().await;
    let (repo, _git) = history(&f, "demo", Visibility::Public).await;
    let a = alice(&f);
    let find = |query: &str| FindFiles {
        repo: repo.clone(),
        rev: None,
        query: query.into(),
        under: None,
        limit: Some(5),
    };
    let found = code::find_files(f.ctx(), &a, find("smain")).await.unwrap();
    assert_eq!(found.matches[0].path, "src/main.rs");
    assert!(!found.truncated);
    assert_eq!(found.revision.kind, RevisionKind::Head);
    assert_eq!(
        code::find_files(f.ctx(), &a, find("  ")).await.unwrap_err(),
        invalid("query", "required")
    );
    assert_eq!(
        code::find_files(f.ctx(), &a, find(&"q".repeat(300)))
            .await
            .unwrap_err(),
        invalid("query", "too_long")
    );
}

async fn commit_file(git: &GitRepo, path: &str, content: &[u8], at: i64) {
    git.test_commit(
        "main",
        &[TestEdit::File(path.into(), content.to_vec())],
        "file",
        at,
    )
    .unwrap();
}

#[tokio::test]
async fn text_files_are_read_with_line_ranges_and_caps() {
    let f = Fixture::new().await;
    let (repo, git) = history(&f, "demo", Visibility::Public).await;
    let numbered: String = (1..=100).map(|n| format!("line {n}\n")).collect();
    commit_file(&git, "lines.txt", numbered.as_bytes(), T + 50).await;
    let a = alice(&f);
    let ctx = f.ctx();

    let whole = code::read_file(ctx, &a, read(&repo, "lines.txt")).await.unwrap();
    assert_eq!(whole.kind, ContentKind::Text);
    assert_eq!(
        (whole.start_line, whole.end_line, whole.total_lines),
        (1, 100, Some(100))
    );
    assert!(!whole.truncated);
    assert_eq!(whole.text.as_deref(), Some(numbered.as_str()));
    assert_eq!(whole.encoding, Some(TextEncoding::Utf8));

    let range = ReadFile {
        lines: Some(LineRange {
            start: 10,
            end: Some(12),
        }),
        ..read(&repo, "lines.txt")
    };
    let part = code::read_file(ctx, &a, range).await.unwrap();
    assert_eq!(part.text.as_deref(), Some("line 10\nline 11\nline 12\n"));
    assert_eq!(
        (part.start_line, part.end_line, part.total_lines, part.truncated),
        (10, 12, Some(100), false)
    );

    let open_end = ReadFile {
        lines: Some(LineRange { start: 99, end: None }),
        ..read(&repo, "lines.txt")
    };
    let tail = code::read_file(ctx, &a, open_end).await.unwrap();
    assert_eq!(tail.text.as_deref(), Some("line 99\nline 100\n"));
    let past = ReadFile {
        lines: Some(LineRange {
            start: 101,
            end: None,
        }),
        ..read(&repo, "lines.txt")
    };
    assert_eq!(
        code::read_file(ctx, &a, past).await.unwrap_err(),
        invalid("lines", "out_of_range")
    );
    for bad in [
        LineRange { start: 0, end: None },
        LineRange {
            start: 5,
            end: Some(4),
        },
    ] {
        let input = ReadFile {
            lines: Some(bad),
            ..read(&repo, "lines.txt")
        };
        assert_eq!(
            code::read_file(ctx, &a, input).await.unwrap_err(),
            invalid("lines", "invalid")
        );
    }

    // The byte cap cuts at a line boundary and says where to go on.
    let capped = ReadFile {
        max_bytes: Some(30),
        ..read(&repo, "lines.txt")
    };
    let cut = code::read_file(ctx, &a, capped).await.unwrap();
    assert_eq!(cut.text.as_deref(), Some("line 1\nline 2\nline 3\nline 4\n"));
    assert_eq!((cut.end_line, cut.truncated, cut.next_line), (4, true, Some(5)));
    assert_eq!(cut.total_lines, Some(100), "a small file is read whole");
    let next = ReadFile {
        max_bytes: Some(30),
        lines: Some(LineRange { start: 5, end: None }),
        ..read(&repo, "lines.txt")
    };
    let next = code::read_file(ctx, &a, next).await.unwrap();
    assert_eq!(next.text.as_deref(), Some("line 5\nline 6\nline 7\nline 8\n"));
    assert_eq!(next.next_line, Some(9));

    // A line longer than the cap is cut inside.
    commit_file(&git, "long.txt", "é".repeat(100).as_bytes(), T + 60).await;
    let long = ReadFile {
        max_bytes: Some(11),
        ..read(&repo, "long.txt")
    };
    let long = code::read_file(ctx, &a, long).await.unwrap();
    assert_eq!(long.text.as_deref(), Some("ééééé"));
    assert!(long.truncated && long.next_line.is_none());
    let zero = ReadFile {
        max_bytes: Some(0),
        ..read(&repo, "lines.txt")
    };
    assert_eq!(
        code::read_file(ctx, &a, zero).await.unwrap_err(),
        invalid("max_bytes", "out_of_range")
    );

    // A file larger than 1 MiB, no range: a prefix without the total.
    let big: String = (1..=200_000).map(|n| format!("row {n}\n")).collect();
    commit_file(&git, "big.txt", big.as_bytes(), T + 70).await;
    let prefix = code::read_file(ctx, &a, read(&repo, "big.txt")).await.unwrap();
    assert!(prefix.truncated);
    assert_eq!(prefix.total_lines, None);
    assert!(prefix.text.as_ref().unwrap().len() <= 64 * 1024);
    assert!(prefix.text.as_ref().unwrap().ends_with('\n'));
    assert_eq!(prefix.next_line, Some(prefix.end_line + 1));
    // The same file with a range knows its total.
    let ranged = ReadFile {
        lines: Some(LineRange {
            start: 199_999,
            end: None,
        }),
        ..read(&repo, "big.txt")
    };
    let ranged = code::read_file(ctx, &a, ranged).await.unwrap();
    assert_eq!(ranged.text.as_deref(), Some("row 199999\nrow 200000\n"));
    assert_eq!(ranged.total_lines, Some(200_000));
}

#[tokio::test]
async fn encodings_binary_and_special_files_are_told_apart() {
    let f = Fixture::new().await;
    let (repo, git) = history(&f, "demo", Visibility::Public).await;
    let utf16le: Vec<u8> = [0xFF, 0xFE]
        .into_iter()
        .chain("hi\nthere\n".encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    let utf16be: Vec<u8> = [0xFE, 0xFF]
        .into_iter()
        .chain("hé\n".encode_utf16().flat_map(u16::to_be_bytes))
        .collect();
    let bom: Vec<u8> = [0xEF, 0xBB, 0xBF].into_iter().chain(*b"bom\n").collect();
    let latin1 = b"caf\xe9 au lait, un long texte en latin un pour qu'il reste du texte\n".to_vec();
    let mut binary = vec![0u8; 100];
    binary.extend_from_slice(b"PNG");
    let pointer = "version https://git-lfs.github.com/spec/v1\noid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\nsize 777\n";
    let sub_commit = git.references("refs/heads/main").unwrap();
    let RefTargetHex(sub) = RefTargetHex::of(&sub_commit[0].1);
    git.test_commit(
        "main",
        &[
            TestEdit::File("utf16le.txt".into(), utf16le),
            TestEdit::File("utf16be.txt".into(), utf16be),
            TestEdit::File("bom.txt".into(), bom),
            TestEdit::File("latin1.txt".into(), latin1),
            TestEdit::File("image.bin".into(), binary),
            TestEdit::file("model.bin", pointer),
            TestEdit::file("empty.txt", ""),
            TestEdit::Symlink("current".into(), "README.md".into()),
            TestEdit::Submodule("vendor".into(), sub),
        ],
        "kinds",
        T + 80,
    )
    .unwrap();
    let a = alice(&f);
    let ctx = f.ctx();
    let text = |path: &'static str| {
        let (a, repo) = (&a, &repo);
        async move {
            let got = code::read_file(ctx, a, read(repo, path)).await.unwrap();
            (got.encoding, got.text.unwrap_or_default(), got.kind)
        }
    };
    assert_eq!(
        text("utf16le.txt").await,
        (
            Some(TextEncoding::Utf16Le),
            "hi\nthere\n".into(),
            ContentKind::Text
        )
    );
    assert_eq!(
        text("utf16be.txt").await,
        (Some(TextEncoding::Utf16Be), "hé\n".into(), ContentKind::Text)
    );
    assert_eq!(
        text("bom.txt").await,
        (Some(TextEncoding::Utf8Bom), "bom\n".into(), ContentKind::Text)
    );
    let (encoding, decoded, _) = text("latin1.txt").await;
    assert_eq!(encoding, Some(TextEncoding::Utf8Lossy));
    assert!(decoded.starts_with("caf\u{FFFD} au lait"), "{decoded}");
    let (_, empty, _) = text("empty.txt").await;
    assert_eq!(empty, "");

    let image = code::read_file(ctx, &a, read(&repo, "image.bin")).await.unwrap();
    assert_eq!(
        (image.kind, image.size, image.text),
        (ContentKind::Binary, 103, None)
    );
    let lfs = code::read_file(ctx, &a, read(&repo, "model.bin")).await.unwrap();
    assert_eq!(lfs.kind, ContentKind::LfsPointer);
    assert_eq!(lfs.lfs.as_ref().map(|p| p.size), Some(777));
    assert!(lfs.text.is_none());
    let link = code::read_file(ctx, &a, read(&repo, "current")).await.unwrap();
    assert_eq!(
        (link.kind, link.symlink_target.as_deref()),
        (ContentKind::Symlink, Some("README.md"))
    );
    let sub = code::read_file(ctx, &a, read(&repo, "vendor")).await.unwrap();
    assert_eq!(sub.kind, ContentKind::Submodule);
    assert_eq!(sub.id.len(), 40);
    assert_eq!(
        code::read_file(ctx, &a, read(&repo, "src")).await.unwrap_err(),
        invalid("path", "not_a_file")
    );
    assert_eq!(
        code::read_file(ctx, &a, read(&repo, "nothing"))
            .await
            .unwrap_err(),
        invalid("path", "unknown")
    );

    let stat = code::stat_path(ctx, &a, repo.clone(), None, "src").await.unwrap();
    assert_eq!(stat.kind, EntryKind::Directory);
    let stat = code::stat_path(ctx, &a, repo.clone(), None, "model.bin")
        .await
        .unwrap();
    assert!(stat.lfs.is_some());
}

/// The hex id of a reference target (test helper).
struct RefTargetHex(String);

impl RefTargetHex {
    fn of(target: &cove_git::RefTarget) -> RefTargetHex {
        match target {
            cove_git::RefTarget::Object(id) => RefTargetHex(id.to_hex()),
            cove_git::RefTarget::Symbolic(name) => panic!("symbolic {name}"),
        }
    }
}

#[tokio::test]
async fn line_ranges_are_refused_for_files_too_large_to_scan() {
    let f = Fixture::new().await;
    let (repo, git) = history(&f, "demo", Visibility::Public).await;
    let big = vec![b'a'; 17 * 1024 * 1024];
    commit_file(&git, "huge.txt", &big, T + 90).await;
    let a = alice(&f);
    let input = ReadFile {
        lines: Some(LineRange {
            start: 1,
            end: Some(2),
        }),
        ..read(&repo, "huge.txt")
    };
    assert_eq!(
        code::read_file(f.ctx(), &a, input).await.unwrap_err(),
        invalid("lines", "too_large")
    );
    // Without a range the prefix is returned.
    let prefix = code::read_file(f.ctx(), &a, read(&repo, "huge.txt"))
        .await
        .unwrap();
    assert!(prefix.truncated);
    assert_eq!(prefix.text.as_ref().map(String::len), Some(64 * 1024));
}

async fn drain(mut stream: cove_git::code::FileStream) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(chunk) = std::future::poll_fn(|cx| Pin::new(&mut stream).poll_next(cx)).await {
        let chunk: Bytes = chunk?;
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

#[tokio::test]
async fn raw_reads_stream_ranges_and_refuse_what_is_not_a_file() {
    let f = Fixture::new().await;
    let (repo, git) = history(&f, "demo", Visibility::Public).await;
    let content: Vec<u8> = (0..300_000u32).map(|i| (i % 253) as u8).collect();
    commit_file(&git, "data.bin", &content, T + 100).await;
    git.test_commit(
        "main",
        &[TestEdit::Symlink("lnk".into(), "data.bin".into())],
        "link",
        T + 110,
    )
    .unwrap();
    let a = alice(&f);
    let raw = |path: &str, offset, length| ReadRaw {
        repo: repo.clone(),
        rev: None,
        path: path.into(),
        offset,
        length,
    };
    let whole = code::read_raw(f.ctx(), &a, raw("data.bin", None, None))
        .await
        .unwrap();
    assert_eq!(
        (whole.stat.size, whole.offset, whole.length),
        (300_000, 0, 300_000)
    );
    assert_eq!(drain(whole.stream).await.unwrap(), content);
    let part = code::read_raw(f.ctx(), &a, raw("data.bin", Some(1000), Some(70_000)))
        .await
        .unwrap();
    assert_eq!((part.offset, part.length), (1000, 70_000));
    assert_eq!(drain(part.stream).await.unwrap(), content[1000..71_000]);
    let tail = code::read_raw(f.ctx(), &a, raw("data.bin", Some(299_990), Some(1000)))
        .await
        .unwrap();
    assert_eq!(tail.length, 10);
    assert_eq!(
        code::read_raw(f.ctx(), &a, raw("data.bin", Some(300_001), None))
            .await
            .unwrap_err(),
        invalid("offset", "out_of_range")
    );
    for path in ["src", "lnk"] {
        assert_eq!(
            code::read_raw(f.ctx(), &a, raw(path, None, None))
                .await
                .unwrap_err(),
            invalid("path", "not_a_file"),
            "{path}"
        );
    }
}

#[test]
fn resource_uris_round_trip_with_slashes_in_revisions_and_paths() {
    let uri = code::resource_uri("alice", "demo", Some("feature/x"), "src/a b/ü.rs");
    assert_eq!(uri, "cove://alice/demo/feature%2Fx/src/a%20b/%C3%BC.rs");
    let parsed = code::parse_resource_uri(&uri).unwrap();
    assert_eq!(
        (
            parsed.owner.as_str(),
            parsed.repo.as_str(),
            parsed.rev.as_str(),
            parsed.path.as_str()
        ),
        ("alice", "demo", "feature/x", "src/a b/ü.rs")
    );
    let root = code::parse_resource_uri("cove://alice/demo").unwrap();
    assert_eq!((root.rev.as_str(), root.path.as_str()), ("HEAD", ""));
    let lines = code::parse_resource_uri("cove://alice/demo/HEAD/a.txt?lines=3-9#frag").unwrap();
    assert_eq!(
        lines.lines,
        Some(LineRange {
            start: 3,
            end: Some(9)
        })
    );
    let open = code::parse_resource_uri("cove://alice/demo/HEAD/a.txt?lines=3-").unwrap();
    assert_eq!(open.lines, Some(LineRange { start: 3, end: None }));
    let one = code::parse_resource_uri("cove://alice/demo/HEAD/a.txt?lines=4").unwrap();
    assert_eq!(
        one.lines,
        Some(LineRange {
            start: 4,
            end: Some(4)
        })
    );
    for bad in [
        "http://alice/demo",
        "cove://",
        "cove://alice",
        "cove://alice/demo/HEAD/%zz",
        "cove://alice/demo/HEAD/a/../b",
        "cove://alice/demo/HEAD/a?lines=x",
        "cove://alice/demo/HEAD/a?other=1",
    ] {
        assert_eq!(
            code::parse_resource_uri(bad).unwrap_err(),
            invalid("uri", "invalid"),
            "{bad}"
        );
    }
}

#[tokio::test]
async fn files_and_directories_are_read_as_resources_with_permission_checks() {
    use code::ResourceBody;
    let f = Fixture::new().await;
    let (repo, git) = history(&f, "demo", Visibility::Private).await;
    let numbered: String = (1..=10).map(|n| format!("line {n}\n")).collect();
    commit_file(&git, "doc/notes.md", numbered.as_bytes(), T + 50).await;
    git.test_commit(
        "main",
        &[
            TestEdit::File("logo.png".into(), vec![0x89, b'P', b'N', b'G', 0, 1, 2, 3]),
            TestEdit::Symlink("current".into(), "README.md".into()),
        ],
        "assets",
        T + 60,
    )
    .unwrap();
    let a = alice(&f);
    let ctx = f.ctx();

    let file = code::read_resource(ctx, &a, "cove://alice/demo/HEAD/doc/notes.md?lines=2-3")
        .await
        .unwrap();
    assert_eq!(file.uri, "cove://alice/demo/HEAD/doc/notes.md");
    assert_eq!(
        file.body,
        ResourceBody::Text {
            text: "line 2\nline 3\n".into(),
            mime_type: "text/markdown".into()
        }
    );
    assert_eq!(file.size, Some(numbered.len() as u64));
    assert!(!file.truncated, "a range that was served whole is not a cut");
    assert_eq!(file.next_line, None);
    assert_eq!(file.commit.len(), 40);

    // A revision with a slash, from the URI.
    let on_branch = code::read_resource(ctx, &a, "cove://alice/demo/feature%2Fx/x.txt")
        .await
        .unwrap();
    assert!(matches!(on_branch.body, ResourceBody::Text { ref text, .. } if text == "x\n"));

    // The root and a subdirectory, paged.
    let root = code::read_resource(ctx, &a, "cove://alice/demo").await.unwrap();
    let ResourceBody::Directory {
        entries, next_cursor, ..
    } = root.body
    else {
        panic!("{root:?}")
    };
    assert!(next_cursor.is_none());
    let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["doc", "src", "README.md", "current", "logo.png"]);
    assert_eq!(entries[0].uri, "cove://alice/demo/HEAD/doc");
    assert_eq!(entries[0].mime_type, "inode/directory");
    assert_eq!(entries[2].mime_type, "text/markdown");
    let inner = code::read_resource(ctx, &a, &entries[1].uri).await.unwrap();
    let ResourceBody::Directory { entries: inner, .. } = inner.body else {
        panic!()
    };
    assert_eq!(inner[0].uri, "cove://alice/demo/HEAD/src/lib.rs");
    let read_back = code::read_resource(ctx, &a, &inner[0].uri).await.unwrap();
    assert!(matches!(read_back.body, ResourceBody::Text { ref mime_type, .. } if mime_type == "text/x-rust"));

    // A large directory continues through the URI the listing hands out.
    let many: Vec<TestEdit> = (0..120)
        .map(|n| TestEdit::file(&format!("many/f{n:03}.txt"), "x"))
        .collect();
    git.test_commit("main", &many, "many files", T + 70).unwrap();
    let first = code::read_resource(ctx, &a, "cove://alice/demo/HEAD/many")
        .await
        .unwrap();
    let ResourceBody::Directory {
        entries: first_page,
        next_uri,
        ..
    } = first.body
    else {
        panic!()
    };
    assert_eq!(first_page.len(), 50);
    let next_uri = next_uri.expect("more entries follow");
    assert!(
        next_uri.starts_with("cove://alice/demo/HEAD/many?cursor="),
        "{next_uri}"
    );
    let second = code::read_resource(ctx, &a, &next_uri).await.unwrap();
    let ResourceBody::Directory {
        entries: second_page,
        next_uri: third,
        ..
    } = second.body
    else {
        panic!()
    };
    assert_eq!(
        (second_page[0].name.as_str(), second_page.len()),
        ("f050.txt", 50)
    );
    let third = code::read_resource(ctx, &a, &third.unwrap()).await.unwrap();
    let ResourceBody::Directory {
        entries: last_page,
        next_uri: end,
        ..
    } = third.body
    else {
        panic!()
    };
    assert_eq!((last_page.len(), end), (20, None));

    // Binary as a blob, a link as a description.
    let blob = code::read_resource(ctx, &a, "cove://alice/demo/HEAD/logo.png")
        .await
        .unwrap();
    assert_eq!(
        blob.body,
        ResourceBody::Blob {
            base64: "iVBORwABAgM=".into(),
            mime_type: "image/png".into()
        }
    );
    let link = code::read_resource(ctx, &a, "cove://alice/demo/HEAD/current")
        .await
        .unwrap();
    assert!(matches!(link.body, ResourceBody::Text { ref text, .. } if text == "symbolic link to README.md"));

    // Errors keep the fields of the services.
    assert_eq!(
        code::read_resource(ctx, &a, "cove://alice/demo/nope/README.md")
            .await
            .unwrap_err(),
        invalid("revision", "unknown")
    );
    assert_eq!(
        code::read_resource(ctx, &a, "cove://alice/demo/HEAD/missing")
            .await
            .unwrap_err(),
        invalid("path", "unknown")
    );
    // Private: not found without access; the same for a repository that does not exist.
    for actor in [Actor::Anonymous, user(f.bob, false)] {
        assert_eq!(
            code::read_resource(ctx, &actor, "cove://alice/demo/HEAD/README.md")
                .await
                .unwrap_err(),
            Error::NotFound
        );
    }
    assert_eq!(
        code::read_resource(ctx, &a, "cove://alice/none/HEAD/README.md")
            .await
            .unwrap_err(),
        Error::NotFound
    );
    let _ = repo;
}

#[tokio::test]
async fn the_accessible_repositories_are_the_roots_of_the_resource_tree() {
    let f = Fixture::new().await;
    history(&f, "alpha", Visibility::Public).await;
    history(&f, "hidden", Visibility::Private).await;
    let roots = |actor: Actor| {
        let ctx = f.ctx().clone();
        async move {
            code::list_repository_resources(&ctx, &actor, PageRequest::first())
                .await
                .unwrap()
                .items
                .into_iter()
                .map(|r| (r.uri, r.name))
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(
        roots(alice(&f)).await,
        [
            ("cove://alice/alpha/HEAD/".to_owned(), "alice/alpha".to_owned()),
            ("cove://alice/hidden/HEAD/".to_owned(), "alice/hidden".to_owned()),
        ]
    );
    assert_eq!(
        roots(user(f.bob, false)).await,
        [("cove://alice/alpha/HEAD/".to_owned(), "alice/alpha".to_owned())]
    );
}

#[tokio::test]
async fn directory_listings_use_the_last_commit_cache() {
    let f = Fixture::new().await;
    let (repo, git) = history(&f, "demo", Visibility::Public).await;
    let a = alice(&f);
    let list = ListDirectory {
        repo: repo.clone(),
        rev: None,
        path: String::new(),
        last_commits: true,
        page: PageRequest::first(),
    };
    let first = code::list_directory(f.ctx(), &a, list.clone()).await.unwrap();
    assert_eq!(first.last_commits, LastCommitsStatus::Complete);
    let before = f.ctx().last_commit_stats();
    assert_eq!((before.computed, before.hits), (1, 0));

    let calls = f.storage().executor().stats().calls;
    let second = code::list_directory(f.ctx(), &a, list.clone()).await.unwrap();
    assert_eq!(second.entries, first.entries);
    let after = f.ctx().last_commit_stats();
    assert_eq!(after.hits, 1, "the second listing is served from the cache");
    // The listing itself and the batch read of the summaries; no history walk.
    assert_eq!(f.storage().executor().stats().calls - calls, 2);

    // A commit that touches one file reuses the map of the unchanged directory `src`.
    let src = ListDirectory {
        path: "src".into(),
        ..list.clone()
    };
    code::list_directory(f.ctx(), &a, src.clone()).await.unwrap();
    git.test_commit(
        "main",
        &[TestEdit::file("README.md", "# demo\nagain\n")],
        "fourth",
        T + 50,
    )
    .unwrap();
    code::list_directory(f.ctx(), &a, src).await.unwrap();
    assert_eq!(f.ctx().last_commit_stats().reused, 1);
    let third = code::list_directory(f.ctx(), &a, list).await.unwrap();
    let readme = third
        .entries
        .items
        .iter()
        .find(|e| e.name == "README.md")
        .unwrap();
    assert_eq!(readme.last_commit.as_ref().unwrap().summary, "fourth");
    let src_entry = third.entries.items.iter().find(|e| e.name == "src").unwrap();
    assert_eq!(src_entry.last_commit.as_ref().unwrap().summary, "second");
}
