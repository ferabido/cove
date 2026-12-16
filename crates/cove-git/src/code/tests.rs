//! Unit tests of the code queries (E07.1, E07.2). History is written through the library
//! ([`GitRepo::test_commit`]); no git program runs.

use std::time::Duration;

use futures_core::Stream;

use super::*;
use crate::{ExecutorOptions, GitError, GitExecutor, GitRepo, ObjectId, RepoStorage, repo_path};

const LONG: Duration = Duration::from_secs(60);

struct Fixture {
    _dir: tempfile::TempDir,
    storage: RepoStorage,
    repo: GitRepo,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let storage = RepoStorage::new(
        GitExecutor::new(ExecutorOptions::new().max_in_flight(4)),
        dir.path().join("repos"),
        dir.path().join("trash"),
    );
    let repo = GitRepo::init_bare(repo_path(storage.repos_dir(), 1)).unwrap();
    repo.test_set_head("main").unwrap();
    Fixture {
        _dir: dir,
        storage,
        repo,
    }
}

const T: i64 = 1_767_225_600;

/// Three commits on main (`a.txt`, then `src/lib.rs` and a link, then a change of `a.txt`), a branch
/// `feature/deep/x` with two more commits off the first, tags `v1` (light) and `release/v2` (annotated).
fn history(f: &Fixture) -> [ObjectId; 3] {
    let c1 = f
        .repo
        .test_commit("main", &[TestEdit::file("a.txt", "one\n")], "first", T)
        .unwrap();
    let c2 = f
        .repo
        .test_commit(
            "main",
            &[
                TestEdit::file("src/lib.rs", "pub fn lib() {}\n"),
                TestEdit::file("src/main.rs", "fn main() {}\n"),
                TestEdit::Symlink("link".into(), "a.txt".into()),
                TestEdit::Executable("run.sh".into(), b"#!/bin/sh\n".to_vec()),
            ],
            "second: sources",
            T + 10,
        )
        .unwrap();
    let c3 = f
        .repo
        .test_commit("main", &[TestEdit::file("a.txt", "one\ntwo\n")], "third", T + 20)
        .unwrap();
    f.repo.set_reference("refs/heads/feature/deep/x", c1).unwrap();
    f.repo
        .test_commit("feature/deep/x", &[TestEdit::file("x.txt", "x\n")], "x1", T + 30)
        .unwrap();
    f.repo
        .test_commit("feature/deep/x", &[TestEdit::file("y.txt", "y\n")], "x2", T + 40)
        .unwrap();
    f.repo.set_reference("refs/tags/v1", c2).unwrap();
    f.repo
        .test_annotated_tag("release/v2", "main", "release two")
        .unwrap();
    [c1, c2, c3]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn revisions_resolve_names_with_slashes_tags_and_short_ids() {
    let f = fixture();
    let [c1, _c2, c3] = history(&f);
    let s = &f.storage;

    let head = s.resolve_revision(1, "HEAD", LONG).await.unwrap();
    assert_eq!((head.kind, head.commit), (RevisionKind::Head, c3));
    assert_eq!(head.ref_name.as_deref(), Some("refs/heads/main"));
    let branch = s.resolve_revision(1, "feature/deep/x", LONG).await.unwrap();
    assert_eq!(branch.kind, RevisionKind::Branch);
    assert_eq!(branch.ref_name.as_deref(), Some("refs/heads/feature/deep/x"));
    assert_ne!(branch.commit, c1);
    let full = s.resolve_revision(1, "refs/heads/main", LONG).await.unwrap();
    assert_eq!(full.commit, c3);
    // An annotated tag with a slash is peeled to the commit.
    let tag = s.resolve_revision(1, "release/v2", LONG).await.unwrap();
    assert_eq!((tag.kind, tag.commit), (RevisionKind::Tag, c3));
    let light = s.resolve_revision(1, "v1", LONG).await.unwrap();
    assert_eq!(light.kind, RevisionKind::Tag);
    // Full and short ids.
    let by_full = s.resolve_revision(1, &c1.to_hex(), LONG).await.unwrap();
    assert_eq!((by_full.kind, by_full.commit), (RevisionKind::Commit, c1));
    let by_short = s.resolve_revision(1, &c1.to_hex()[..8], LONG).await.unwrap();
    assert_eq!(by_short.commit, c1);
    assert_eq!(by_short.tree, by_full.tree);
    // Not found, expressions are not evaluated.
    for bad in ["nope", "main~1", "main^", "@{1}", ":/first", "", "ffff", "a..b"] {
        let err = s.resolve_revision(1, bad, LONG).await.unwrap_err();
        assert!(matches!(err, GitError::RevisionNotFound), "{bad:?}: {err}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unborn_head_has_no_revision() {
    let f = fixture();
    let err = f.storage.resolve_revision(1, "HEAD", LONG).await.unwrap_err();
    assert!(matches!(err, GitError::RevisionNotFound), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn references_list_in_pages_with_divergence() {
    let f = fixture();
    let [c1, ..] = history(&f);
    let s = &f.storage;

    let mut request = ListReferences::new(RefKind::Branch, 1);
    request.divergence = true;
    let first = s.list_references(1, request.clone(), LONG).await.unwrap();
    assert_eq!(first.items.len(), 1);
    assert!(first.has_more);
    assert_eq!(first.base.as_deref(), Some("main"));
    let feature = &first.items[0];
    assert_eq!(feature.name, "feature/deep/x");
    assert_eq!(feature.full_name, "refs/heads/feature/deep/x");
    // Two commits ahead of main, two behind (second and third of main).
    assert_eq!(feature.divergence, Some(Divergence { ahead: 2, behind: 2 }));
    assert_eq!(feature.summary, "x2");
    assert!(!feature.is_default);

    request.after = Some(feature.name.clone());
    let second = s.list_references(1, request.clone(), LONG).await.unwrap();
    assert!(!second.has_more);
    assert_eq!(second.items.len(), 1);
    let main = &second.items[0];
    assert_eq!((main.name.as_str(), main.is_default), ("main", true));
    assert_eq!(main.divergence, Some(Divergence { ahead: 0, behind: 0 }));
    assert_eq!(main.commit_time, Some(T + 20));

    // Filter and no divergence.
    let mut filtered = ListReferences::new(RefKind::Branch, 10);
    filtered.contains = Some("deep".into());
    let found = s.list_references(1, filtered, LONG).await.unwrap();
    assert_eq!(found.items.len(), 1);
    assert_eq!(found.items[0].divergence, None);

    let tags = s
        .list_references(1, ListReferences::new(RefKind::Tag, 10), LONG)
        .await
        .unwrap();
    let names: Vec<_> = tags.items.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["release/v2", "v1"]);
    assert!(tags.items[0].tag_object.is_some(), "annotated");
    assert!(tags.items[1].tag_object.is_none(), "lightweight");
    let note = tags.items[0]
        .annotation
        .as_ref()
        .expect("an annotated tag has its message");
    assert_eq!(note.message, "release two");
    assert!(!note.truncated);
    assert!(tags.items[1].annotation.is_none());
    let _ = c1;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn directories_list_kinds_sizes_and_last_commits() {
    let f = fixture();
    let [c1, c2, c3] = history(&f);
    f.repo
        .test_commit(
            "main",
            &[TestEdit::Submodule("vendor/dep".into(), c1.to_hex())],
            "fourth: submodule",
            T + 50,
        )
        .unwrap();
    let c4 = f.storage.resolve_revision(1, "main", LONG).await.unwrap().commit;
    let s = &f.storage;
    let mut request = ListDirectory {
        rev: "main".into(),
        path: String::new(),
        after: None,
        limit: 100,
    };
    let listing = s.list_directory(1, request.clone(), LONG).await.unwrap();
    assert_eq!(listing.total_entries, 5);
    let summary: Vec<_> = listing
        .entries
        .iter()
        .map(|e| (e.name.as_str(), e.kind, e.size))
        .collect();
    assert_eq!(
        summary,
        [
            ("src", EntryKind::Directory, None),
            ("vendor", EntryKind::Directory, None),
            ("a.txt", EntryKind::File, Some(8)),
            ("link", EntryKind::Symlink, Some(5)),
            ("run.sh", EntryKind::Executable, Some(10)),
        ]
    );

    // The last commit per entry, in one walk.
    let names: Vec<String> = listing.entries.iter().map(|e| e.name.clone()).collect();
    let last = s
        .entry_last_commits(
            1,
            LastCommitsRequest {
                commit: "main".into(),
                path: String::new(),
                names: names.clone(),
                budget: Duration::from_secs(10),
            },
            LONG,
        )
        .await
        .unwrap();
    assert!(last.complete);
    let commits: Vec<_> = last
        .entries
        .iter()
        .map(|(_, c)| c.as_ref().map(|c| c.commit))
        .collect();
    assert_eq!(commits, [Some(c2), Some(c4), Some(c3), Some(c2), Some(c2)]);
    assert_eq!(last.entries[2].1.as_ref().unwrap().summary, "third");

    // Paging by cursor: two entries at a time.
    request.limit = 2;
    let mut names = Vec::new();
    let mut pages = 0;
    loop {
        let page = s.list_directory(1, request.clone(), LONG).await.unwrap();
        pages += 1;
        names.extend(page.entries.iter().map(|e| e.name.clone()));
        if !page.has_more {
            break;
        }
        let last = page.entries.last().unwrap();
        request.after = Some(EntryPosition {
            directory: last.kind == EntryKind::Directory,
            name: last.name.clone(),
        });
    }
    assert_eq!(pages, 3);
    assert_eq!(names, ["src", "vendor", "a.txt", "link", "run.sh"]);

    // A subdirectory, with the submodule in a nested one.
    let sub = s
        .list_directory(
            1,
            ListDirectory {
                rev: "main".into(),
                path: "/vendor/".into(),
                after: None,
                limit: 10,
            },
            LONG,
        )
        .await
        .unwrap();
    assert_eq!(sub.path, "vendor");
    assert_eq!(sub.entries[0].kind, EntryKind::Submodule);
    assert_eq!(sub.entries[0].id, c1);
    assert_eq!(sub.entries[0].path, "vendor/dep");

    // Errors.
    let list = |path: &str| ListDirectory {
        rev: "main".into(),
        path: path.into(),
        after: None,
        limit: 10,
    };
    let err = s.list_directory(1, list("a.txt"), LONG).await.unwrap_err();
    assert!(matches!(err, GitError::NotADirectory), "{err}");
    let err = s.list_directory(1, list("nope"), LONG).await.unwrap_err();
    assert!(matches!(err, GitError::PathNotFound), "{err}");
    let err = s.list_directory(1, list("link/x"), LONG).await.unwrap_err();
    assert!(matches!(err, GitError::PathNotFound), "{err}");
    let err = s.list_directory(1, list("../x"), LONG).await.unwrap_err();
    assert!(matches!(err, GitError::InvalidPath), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_exhausted_budget_leaves_entries_without_a_commit() {
    let f = fixture();
    history(&f);
    let last = f
        .storage
        .entry_last_commits(
            1,
            LastCommitsRequest {
                commit: "main".into(),
                path: String::new(),
                names: vec!["a.txt".into(), "src".into(), "missing".into()],
                budget: Duration::ZERO,
            },
            LONG,
        )
        .await
        .unwrap();
    assert!(!last.complete);
    assert_eq!(last.entries.len(), 3);
    assert!(last.entries[2].1.is_none(), "not an entry");
    let err = f
        .storage
        .entry_last_commits(
            1,
            LastCommitsRequest {
                commit: "main".into(),
                path: "a.txt".into(),
                names: vec![],
                budget: Duration::from_secs(1),
            },
            LONG,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, GitError::PathNotFound), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_are_found_by_fuzzy_path_within_limits() {
    let f = fixture();
    history(&f);
    let s = &f.storage;
    let find = |query: &str, limit: usize, max_visited: usize| FindFiles {
        rev: "main".into(),
        query: query.into(),
        under: String::new(),
        limit,
        max_visited,
    };
    let found = s.find_files(1, find("srcmain", 10, 1000), LONG).await.unwrap();
    assert_eq!(
        found.matches.first().map(|m| m.path.as_str()),
        Some("src/main.rs")
    );
    assert!(!found.truncated);
    let found = s.find_files(1, find("rs", 10, 1000), LONG).await.unwrap();
    let paths: Vec<_> = found.matches.iter().map(|m| m.path.as_str()).collect();
    assert!(
        paths.contains(&"src/lib.rs") && paths.contains(&"run.sh"),
        "{paths:?}"
    );
    // The limit keeps the best.
    let found = s.find_files(1, find("a", 1, 1000), LONG).await.unwrap();
    assert_eq!(found.matches.len(), 1);
    // The walk limit.
    let found = s.find_files(1, find("a", 10, 2), LONG).await.unwrap();
    assert!(found.truncated);
    // Below a directory, and a query without match.
    let mut under = find("main", 10, 1000);
    under.under = "src".into();
    let found = s.find_files(1, under, LONG).await.unwrap();
    assert_eq!(found.matches[0].path, "src/main.rs");
    let found = s.find_files(1, find("zzz", 10, 1000), LONG).await.unwrap();
    assert!(found.matches.is_empty());
}

#[test]
fn the_fuzzy_score_prefers_file_names_and_word_starts() {
    let q = |s: &str| s.chars().collect::<Vec<_>>();
    let score = |query: &str, path: &str| fuzzy_score(&q(query), path);
    assert!(score("main", "src/main.rs") > score("main", "src/domain/models.rs"));
    assert!(score("fb", "foo_bar.rs") > score("fb", "fabulous.rs"));
    assert!(score("readme", "README.md").is_some());
    assert_eq!(score("xyz", "src/main.rs"), None);
    assert!(score("lib", "lib.rs") > score("lib", "a/b/c/d/e/f/g/h/lib.rs"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_report_kind_content_and_special_cases() {
    let f = fixture();
    let [c1, ..] = history(&f);
    let pointer = "version https://git-lfs.github.com/spec/v1\noid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\nsize 12345\n";
    f.repo
        .test_commit(
            "main",
            &[
                TestEdit::file("big.bin", pointer),
                TestEdit::Submodule("sub".into(), c1.to_hex()),
                TestEdit::file("data.txt", "0123456789"),
            ],
            "specials",
            T + 60,
        )
        .unwrap();
    let s = &f.storage;
    let info = async |path: &str| s.path_info(1, "main", path, LONG).await;

    let link = info("link").await.unwrap();
    assert_eq!(
        (link.kind, link.symlink_target.as_deref()),
        (EntryKind::Symlink, Some("a.txt"))
    );
    let lfs = info("big.bin").await.unwrap();
    assert_eq!(lfs.lfs.as_ref().map(|p| p.size), Some(12345));
    let sub = info("sub").await.unwrap();
    assert_eq!((sub.kind, sub.id), (EntryKind::Submodule, c1));
    let dir = info("src").await.unwrap();
    assert_eq!(dir.kind, EntryKind::Directory);
    let root = info("").await.unwrap();
    assert_eq!(root.kind, EntryKind::Directory);
    let exec = info("run.sh").await.unwrap();
    assert_eq!((exec.kind, exec.size), (EntryKind::Executable, 10));
    assert!(matches!(info("zzz").await.unwrap_err(), GitError::PathNotFound));

    let read = |offset, max_bytes| ReadFile {
        rev: "main".into(),
        path: "data.txt".into(),
        offset,
        max_bytes,
    };
    let all = s.read_file(1, read(0, 100), LONG).await.unwrap();
    assert_eq!((all.data.as_slice(), all.eof), (&b"0123456789"[..], true));
    let part = s.read_file(1, read(3, 4), LONG).await.unwrap();
    assert_eq!((part.data.as_slice(), part.eof), (&b"3456"[..], false));
    let tail = s.read_file(1, read(8, 100), LONG).await.unwrap();
    assert_eq!((tail.data.as_slice(), tail.eof), (&b"89"[..], true));
    let past = s.read_file(1, read(50, 10), LONG).await.unwrap();
    assert!(past.data.is_empty() && past.eof);
    for path in ["src", "sub"] {
        let err = s
            .read_file(
                1,
                ReadFile {
                    path: path.into(),
                    ..read(0, 1)
                },
                LONG,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, GitError::NotAFile), "{path}: {err}");
    }
}

async fn collect(mut stream: FileStream) -> Result<Vec<u8>, std::io::Error> {
    let mut out = Vec::new();
    while let Some(chunk) = std::future::poll_fn(|cx| std::pin::Pin::new(&mut stream).poll_next(cx)).await {
        out.extend_from_slice(&chunk?);
    }
    Ok(out)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_streams_in_chunks_with_offset_and_length() {
    let f = fixture();
    let content: Vec<u8> = (0..400_000u32).map(|i| (i % 251) as u8).collect();
    f.repo
        .test_commit(
            "main",
            &[TestEdit::File("blob.bin".into(), content.clone())],
            "blob",
            T,
        )
        .unwrap();
    let s = &f.storage;
    let request = |offset, length| StreamFile {
        rev: "main".into(),
        path: "blob.bin".into(),
        offset,
        length,
    };
    let stream = s.stream_file(1, request(0, None), LONG).await.unwrap();
    assert_eq!(stream.info.size, 400_000);
    assert_eq!(collect(stream).await.unwrap(), content);
    let stream = s
        .stream_file(1, request(70_000, Some(100_000)), LONG)
        .await
        .unwrap();
    assert_eq!(collect(stream).await.unwrap(), content[70_000..170_000]);

    let err = s
        .stream_file(
            1,
            StreamFile {
                path: "nope".into(),
                ..request(0, None)
            },
            LONG,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, GitError::PathNotFound), "{err}");
    let err = s
        .stream_file(
            1,
            StreamFile {
                path: String::new(),
                ..request(0, None)
            },
            LONG,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, GitError::NotAFile), "{err}");

    // Dropping a stream mid-way ends the library call (the permit comes back).
    let stream = s.stream_file(1, request(0, None), LONG).await.unwrap();
    drop(stream);
    for _ in 0..100 {
        if s.executor().stats().in_flight == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(s.executor().stats().in_flight, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stalled_consumer_ends_at_the_deadline() {
    let f = fixture();
    let content = vec![7u8; 2_000_000];
    f.repo
        .test_commit("main", &[TestEdit::File("blob.bin".into(), content)], "blob", T)
        .unwrap();
    let stream = f
        .storage
        .stream_file(
            1,
            StreamFile {
                rev: "main".into(),
                path: "blob.bin".into(),
                offset: 0,
                length: None,
            },
            Duration::from_millis(300),
        )
        .await
        .unwrap();
    // Never read: the job fills the channel, waits, and the deadline stops it.
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert_eq!(f.storage.executor().stats().in_flight, 0);
    let err = collect(stream).await.unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::TimedOut, "{err}");
}

#[test]
fn lfs_pointers_are_recognised_strictly() {
    let ok = "version https://git-lfs.github.com/spec/v1\noid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\nsize 5\nx-extra y\n";
    assert_eq!(parse_lfs_pointer(ok.as_bytes()).unwrap().size, 5);
    for bad in [
        "",
        "hello",
        "version https://git-lfs.github.com/spec/v1\noid sha256:abc\nsize 5\n",
        "version https://git-lfs.github.com/spec/v1\noid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\n",
        "version https://git-lfs.github.com/spec/v1\noid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\nsize x\n",
    ] {
        assert!(parse_lfs_pointer(bad.as_bytes()).is_none(), "{bad:?}");
    }
    let big = format!("{ok}{}", "k v\n".repeat(400));
    assert!(parse_lfs_pointer(big.as_bytes()).is_none());
}

/// The resident set of this process in bytes (Linux).
fn resident_bytes() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let kb: u64 = status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|l| l.trim().trim_end_matches("kB").trim().parse().ok())
        .unwrap();
    kb * 1024
}

static PATTERN: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();

/// A reader of `size` bytes of a repeating pattern, for blobs too large to build in memory.
struct Pattern {
    left: u64,
    at: u64,
}

impl std::io::Read for Pattern {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = usize::try_from(self.left.min(buf.len() as u64)).unwrap();
        // Copy from a table of whole periods instead of computing every byte (debug builds).
        let table = PATTERN.get_or_init(|| (0..251 * 1024).map(|i| (i % 251) as u8).collect::<Vec<u8>>());
        let mut done = 0;
        while done < n {
            let start = usize::try_from(self.at % 251).unwrap();
            let take = (n - done).min(table.len() - start);
            buf[done..done + take].copy_from_slice(&table[start..start + take]);
            done += take;
            self.at += take as u64;
        }
        self.left -= n as u64;
        Ok(n)
    }
}

/// E07.2: a 1 GiB blob is streamed in chunks with flat memory (the resident set grows by a few
/// megabytes at most, not by the size of the blob), and a range from the middle starts at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_one_gigabyte_blob_streams_with_flat_memory() {
    const SIZE: u64 = 1 << 30;
    let f = fixture();
    let blob = f
        .repo
        .test_write_blob_from(SIZE, &mut Pattern { left: SIZE, at: 0 })
        .unwrap();
    f.repo
        .test_commit("main", &[TestEdit::Blob("huge.bin".into(), blob)], "huge", T)
        .unwrap();
    let baseline = resident_bytes();
    let mut stream = f
        .storage
        .stream_file(
            1,
            StreamFile {
                rev: "main".into(),
                path: "huge.bin".into(),
                offset: 0,
                length: None,
            },
            LONG,
        )
        .await
        .unwrap();
    assert_eq!(stream.info.size, SIZE);
    let (mut total, mut peak_growth, mut check) = (0u64, 0u64, 0u64);
    while let Some(chunk) = std::future::poll_fn(|cx| std::pin::Pin::new(&mut stream).poll_next(cx)).await {
        let chunk = chunk.unwrap();
        assert!(chunk.len() <= 64 * 1024);
        // Spot-check the pattern at the start of every chunk.
        assert_eq!(chunk[0], (total % 251) as u8);
        total += chunk.len() as u64;
        check += 1;
        if check % 512 == 0 {
            peak_growth = peak_growth.max(resident_bytes().saturating_sub(baseline));
        }
    }
    assert_eq!(total, SIZE);
    assert!(
        peak_growth < 64 * 1024 * 1024,
        "the resident set grew by {} MiB while streaming 1 GiB",
        peak_growth / (1024 * 1024)
    );

    // A range from the middle of the blob.
    let mut tail = f
        .storage
        .stream_file(
            1,
            StreamFile {
                rev: "main".into(),
                path: "huge.bin".into(),
                offset: SIZE - 100,
                length: None,
            },
            LONG,
        )
        .await
        .unwrap();
    let mut got = Vec::new();
    while let Some(chunk) = std::future::poll_fn(|cx| std::pin::Pin::new(&mut tail).poll_next(cx)).await {
        got.extend_from_slice(&chunk.unwrap());
    }
    let expected: Vec<u8> = (SIZE - 100..SIZE).map(|i| (i % 251) as u8).collect();
    assert_eq!(got, expected);
}

#[tokio::test]
async fn scanning_files_reads_sizes_and_linguist_attributes_from_the_tree() {
    let f = fixture();
    f.repo
        .test_commit(
            "main",
            &[
                TestEdit::file(
                    ".gitattributes",
                    "third_party/** linguist-vendored\n*.gen.rs linguist-generated=true\n\
                     docs/** -linguist-documentation\n*.inc linguist-language=C\nkeep.rs linguist-vendored=false\n",
                ),
                TestEdit::file("src/main.rs", "fn main() {}\n"),
                TestEdit::file("src/api.gen.rs", "// generated\n"),
                TestEdit::file("third_party/lib.c", "int x;\n"),
                TestEdit::file("keep.rs", "x"),
                TestEdit::file("table.inc", "abc"),
                TestEdit::file("sub/.gitattributes", "*.md linguist-documentation\n"),
                TestEdit::file("sub/guide.md", "g"),
                TestEdit::Symlink("link".into(), "src/main.rs".into()),
            ],
            "all",
            T,
        )
        .unwrap();
    let scan = f
        .storage
        .scan_files(
            1,
            ScanFiles {
                rev: "main".into(),
                max_entries: 1000,
            },
            LONG,
        )
        .await
        .unwrap();
    assert!(!scan.truncated);
    let get = |path: &str| scan.files.iter().find(|file| file.path == path).unwrap();
    assert!(
        scan.files.iter().all(|file| file.path != "link"),
        "links are not files"
    );
    assert_eq!(get("src/main.rs").size, 13);
    assert_eq!(get("src/main.rs").attributes, LinguistAttributes::default());
    assert_eq!(get("src/api.gen.rs").attributes.generated, Some(true));
    assert_eq!(get("third_party/lib.c").attributes.vendored, Some(true));
    assert_eq!(get("keep.rs").attributes.vendored, Some(false));
    assert_eq!(get("table.inc").attributes.language.as_deref(), Some("C"));
    // A .gitattributes in a subdirectory applies below it.
    assert_eq!(get("sub/guide.md").attributes.documentation, Some(true));

    let cut = f
        .storage
        .scan_files(
            1,
            ScanFiles {
                rev: "main".into(),
                max_entries: 3,
            },
            LONG,
        )
        .await
        .unwrap();
    assert!(cut.truncated);
}
