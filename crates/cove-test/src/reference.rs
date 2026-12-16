//! Reference repositories (E24.3): deterministic repositories of three sizes that budget tests, benchmarks
//! and later code-service tests share (`docs/dev/budgets.md`).
//!
//! | Profile | Commits | Files | Use |
//! |---|---|---|---|
//! | [`RefSize::Small`] | 30 | 60 | quick checks, builds in well under a second |
//! | [`RefSize::Medium`] | 3,000 | 1,500 | CI budgets, builds in a few seconds |
//! | [`RefSize::Large`] | 100,000 | 50,000 | local budgets and benchmarks, builds in a few minutes |
//!
//! All of them hold renames, binary files, a few big files, deep directories, names with spaces and
//! non-ASCII characters, branches with slashes in their names, lightweight and annotated tags and one merge.
//! Authors, dates and contents come from a fixed generator, so object ids are stable for one
//! [`GENERATOR_VERSION`]. The repository is written with `git fast-import` through the isolated
//! [`GitClient`] (a client, never the server).
//!
//! Prepared repositories are cached: [`ensure`] builds one only when `<dir>/<name>.git` does not carry the
//! current version stamp. The directory is `COVE_TEST_REFERENCE_DIR` or `target/reference-repos`. The same code
//! runs as `cargo run -p cove-test --bin reference-repos` (see `scripts/reference-repos.sh`).

use std::fmt::Write as _;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::clients::{AUTHOR_EMAIL, FIXED_TIME, GitClient};

/// Version of the generator. Change it whenever the generated history changes; cached repositories with
/// another version are rebuilt.
pub const GENERATOR_VERSION: u32 = 1;

/// Environment variable naming the directory of the prepared repositories.
pub const DIR_VAR: &str = "COVE_TEST_REFERENCE_DIR";

/// File inside a prepared repository with its [`Manifest`].
pub const MANIFEST_FILE: &str = "cove-reference.json";

/// The size of a reference repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RefSize {
    /// 30 commits, 60 files.
    Small,
    /// 3,000 commits, 1,500 files.
    Medium,
    /// 100,000 commits, 50,000 files.
    Large,
}

struct Params {
    commits: usize,
    files: usize,
    big_files: usize,
    big_size: usize,
}

impl RefSize {
    /// `small`, `medium` or `large`.
    pub fn name(self) -> &'static str {
        match self {
            RefSize::Small => "small",
            RefSize::Medium => "medium",
            RefSize::Large => "large",
        }
    }

    /// Parses [`name`](Self::name).
    pub fn parse(name: &str) -> Option<RefSize> {
        [RefSize::Small, RefSize::Medium, RefSize::Large]
            .into_iter()
            .find(|s| s.name() == name)
    }

    fn params(self) -> Params {
        match self {
            RefSize::Small => Params {
                commits: 30,
                files: 60,
                big_files: 1,
                big_size: 64 << 10,
            },
            RefSize::Medium => Params {
                commits: 3_000,
                files: 1_500,
                big_files: 2,
                big_size: 2 << 20,
            },
            RefSize::Large => Params {
                commits: 100_000,
                files: 50_000,
                big_files: 4,
                big_size: 8 << 20,
            },
        }
    }

    fn stamp(self) -> String {
        let p = self.params();
        format!(
            "v{GENERATOR_VERSION} {} commits={} files={} big={}x{}",
            self.name(),
            p.commits,
            p.files,
            p.big_files,
            p.big_size
        )
    }
}

/// Facts about a prepared repository that tests assert against.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    /// Version stamp: generator version and parameters.
    pub stamp: String,
    /// The size.
    pub size: RefSize,
    /// Commits reachable from all branches.
    pub commits: usize,
    /// Files in the tip tree of `main`.
    pub files: usize,
    /// Tip of `main`.
    pub tip: String,
    /// The root commit.
    pub root: String,
    /// A commit in the middle of the first-parent history of `main`.
    pub middle: String,
    /// Branch names (short).
    pub branches: Vec<String>,
    /// Tag names (short).
    pub tags: Vec<String>,
    /// A text file changed by a large share of the commits, and how often it changed.
    pub hot_file: String,
    /// How many commits changed [`hot_file`](Self::hot_file).
    pub hot_file_commits: usize,
    /// A file in a directory 40 levels deep.
    pub deep_file: String,
    /// A file whose name contains spaces and non-ASCII characters.
    pub unicode_file: String,
    /// A binary file (contains NUL bytes).
    pub binary_file: String,
    /// The big files and their size in bytes.
    pub big_files: Vec<(String, usize)>,
    /// A rename: (old path, new path, index of the main commit that renamed it).
    pub rename: (String, String, usize),
}

/// A prepared reference repository: a bare repository on disk and its manifest.
#[derive(Clone, Debug)]
pub struct ReferenceRepo {
    /// The bare repository.
    pub path: PathBuf,
    /// What is in it.
    pub manifest: Manifest,
}

/// The directory of prepared repositories: `COVE_TEST_REFERENCE_DIR`, else `target/reference-repos` of the
/// workspace (below `CARGO_TARGET_DIR` when that is set).
pub fn default_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os(DIR_VAR) {
        return PathBuf::from(dir);
    }
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    target.join("reference-repos")
}

/// The prepared repository `size` in `dir` when its stamp is current.
pub fn cached(dir: &Path, size: RefSize) -> Option<ReferenceRepo> {
    let path = dir.join(format!("{}.git", size.name()));
    let text = std::fs::read_to_string(path.join(MANIFEST_FILE)).ok()?;
    let manifest: Manifest = serde_json::from_str(&text).ok()?;
    (manifest.stamp == size.stamp()).then_some(ReferenceRepo { path, manifest })
}

/// Returns the reference repository `size` in `dir`, building it first when it is missing or stale.
/// Safe against parallel callers: each builds on its own and renames into place; the first wins.
pub fn ensure(git: &GitClient, dir: &Path, size: RefSize) -> ReferenceRepo {
    // One build per process at a time; other processes are handled by the rename below.
    static BUILDING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = BUILDING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(found) = cached(dir, size) {
        return found;
    }
    std::fs::create_dir_all(dir).expect("create the reference directory");
    let target = dir.join(format!("{}.git", size.name()));
    let building = dir.join(format!("{}.building-{}", size.name(), std::process::id()));
    let _ = std::fs::remove_dir_all(&building);
    let manifest = build(git, &building, size);
    std::fs::write(
        building.join(MANIFEST_FILE),
        serde_json::to_string_pretty(&manifest).expect("serialize the manifest"),
    )
    .expect("write the manifest");
    if target.exists() {
        // Stale (or another process was faster; then `cached` below accepts it).
        if let Some(found) = cached(dir, size) {
            let _ = std::fs::remove_dir_all(&building);
            return found;
        }
        let _ = std::fs::remove_dir_all(&target);
    }
    if std::fs::rename(&building, &target).is_err() {
        let _ = std::fs::remove_dir_all(&building);
    }
    cached(dir, size).expect("the reference repository was prepared")
}

// ---------------------------------------------------------------------------------------------------------
// Generator

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }
}

const TOPS: [&str; 6] = ["src", "docs", "assets", "tests", "vendor", "lib"];
const EXTS: [&str; 5] = ["rs", "md", "txt", "json", "toml"];
const AUTHORS: [&str; 6] = [
    "Ada Lovelace",
    "Zo\u{eb} M\u{fc}ller",
    "Linus Example",
    "Grace Hopper",
    "\u{5c71}\u{7530} \u{592a}\u{90ce}",
    "Mallory O'Neil",
];

fn is_binary(n: usize) -> bool {
    n % 10 == 5
}

fn path_of(n: usize, big_files: usize) -> String {
    match n {
        0 => "README.md".into(),
        1 => "docs/\u{dc}n\u{ef}c\u{f6}de Ordner/gr\u{f6}\u{df}e \u{2713} \u{65e5}\u{672c}.md".into(),
        2 => "with spaces/a file  name.txt".into(),
        3 => {
            let mut p = String::from("deep");
            for level in 1..=40 {
                let _ = write!(p, "/level{level:02}");
            }
            p + "/leaf.txt"
        }
        _ if (10..10 + big_files).contains(&n) => format!("data/big_{}.bin", n - 10),
        _ => {
            let d = n / 40;
            let sub = ["a", "b/c", "b/d/e", "f"][n % 4];
            let ext = if is_binary(n) { "bin" } else { EXTS[n % 5] };
            format!("{}/pkg{:04}/{sub}/file_{n:05}.{ext}", TOPS[d % 6], d / 6)
        }
    }
}

fn text_content(n: usize, rev: u32) -> Vec<u8> {
    let mut rng = Rng(n as u64 * 7919 + 1);
    let lines = if n.is_multiple_of(25) { 400 } else { 5 + n % 40 };
    let mut s = format!("// file {n} revision {rev}\n");
    for l in 0..lines {
        let _ = writeln!(s, "line {l}: {:08x} {:08x}", rng.next(), rng.next());
    }
    s.into_bytes()
}

fn binary_content(n: usize, rev: u32, size: usize) -> Vec<u8> {
    let mut rng = Rng(n as u64 * 104_729 + 7);
    let mut out = b"\x89BIN\r\n\x1a\n\0\0".to_vec();
    out.extend_from_slice(&rev.to_be_bytes());
    let len = if size > 0 { size } else { 256 + (n % 1800) };
    while out.len() < len {
        out.extend_from_slice(&rng.next().to_le_bytes());
    }
    out
}

fn quote(path: &str) -> String {
    let mut q = String::with_capacity(path.len() + 2);
    q.push('"');
    for c in path.chars() {
        if c == '"' || c == '\\' {
            q.push('\\');
        }
        q.push(c);
    }
    q.push('"');
    q
}

struct Stream<W: Write> {
    out: W,
    mark: usize,
}

impl<W: Write> Stream<W> {
    fn data(&mut self, bytes: &[u8]) {
        writeln!(self.out, "data {}", bytes.len()).unwrap();
        self.out.write_all(bytes).unwrap();
        self.out.write_all(b"\n").unwrap();
    }

    /// Starts a commit and returns its mark.
    fn commit(
        &mut self,
        branch: &str,
        index: usize,
        message: &str,
        from: Option<usize>,
        merge: Option<usize>,
    ) -> usize {
        self.mark += 1;
        let name = AUTHORS[index % AUTHORS.len()];
        let time = FIXED_TIME + index as i64 * 600;
        writeln!(self.out, "commit refs/heads/{branch}\nmark :{}", self.mark).unwrap();
        writeln!(self.out, "author {name} <{AUTHOR_EMAIL}> {time} +0000").unwrap();
        writeln!(self.out, "committer {name} <{AUTHOR_EMAIL}> {time} +0000").unwrap();
        self.data(message.as_bytes());
        if let Some(from) = from {
            writeln!(self.out, "from :{from}").unwrap();
        }
        if let Some(merge) = merge {
            writeln!(self.out, "merge :{merge}").unwrap();
        }
        self.mark
    }

    fn put(&mut self, path: &str, content: &[u8]) {
        writeln!(self.out, "M 100644 inline {}", quote(path)).unwrap();
        self.data(content);
    }

    fn rename(&mut self, from: &str, to: &str) {
        writeln!(self.out, "R {} {}", quote(from), quote(to)).unwrap();
    }

    fn finish_commit(&mut self) {
        self.out.write_all(b"\n").unwrap();
    }
}

fn build(git: &GitClient, dir: &Path, size: RefSize) -> Manifest {
    let p = size.params();
    let work = git.env().work_dir();
    git.run(
        &work,
        [
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            dir.to_str().expect("utf-8 path"),
        ],
    );
    let mut importer = git
        .command(dir)
        .args(["fast-import", "--quiet", "--done"])
        .spawn();
    let stdin = importer.stdin().expect("fast-import stdin");
    let mut s = Stream {
        out: BufWriter::with_capacity(1 << 20, stdin),
        mark: 0,
    };

    // main: commits - 9 (5 on feature/alpha/one, 3 on feature/beta, 1 merge).
    let main_commits = p.commits - 9;
    let create_until = main_commits * 6 / 10;
    let per_commit = p.files.div_ceil(create_until.max(1)).max(1);
    let mut rng = Rng(42);
    // Current path and revision of every created file.
    let mut paths: Vec<String> = Vec::with_capacity(p.files);
    let mut revs: Vec<u32> = Vec::with_capacity(p.files);
    let mut marks: Vec<usize> = Vec::with_capacity(main_commits);
    let mut rename: Option<(String, String, usize)> = None;
    let mut prev: Option<usize> = None;
    let content = |n: usize, rev: u32| -> Vec<u8> {
        if (10..10 + p.big_files).contains(&n) {
            binary_content(n, rev, p.big_size)
        } else if is_binary(n) {
            binary_content(n, rev, 0)
        } else {
            text_content(n, rev)
        }
    };
    for i in 0..main_commits {
        // Decide the changes first (the commit header comes before them in the stream).
        enum Change {
            Put(usize),
            Rename(usize, String),
        }
        let mut changes: Vec<Change> = Vec::new();
        let message = if paths.len() < p.files {
            for _ in 0..per_commit.min(p.files - paths.len()) {
                let n = paths.len();
                paths.push(path_of(n, p.big_files));
                revs.push(0);
                changes.push(Change::Put(n));
            }
            format!(
                "Add files up to {}\n\nCreates {} files.\n",
                paths.len(),
                changes.len()
            )
        } else if i % 8 == 7 {
            let n = 4 + rng.next() as usize % (paths.len() - 4);
            let n = if (10..10 + p.big_files).contains(&n) {
                10 + p.big_files
            } else {
                n
            };
            let old = paths[n].clone();
            let ext = old.rsplit_once('.').map_or("", |(_, e)| e);
            let dirname = old.rsplit_once('/').map_or("", |(d, _)| d);
            let new = format!("{dirname}/renamed-{i}-{n}.{ext}");
            if rename.is_none() {
                rename = Some((old.clone(), new.clone(), i));
            }
            let message = format!("Rename {old}\n\nMoves it to {new}.\n");
            paths[n] = new;
            changes.push(Change::Rename(n, old));
            message
        } else {
            for _ in 0..1 + rng.next() % 2 {
                let mut n = if rng.next().is_multiple_of(4) {
                    0
                } else {
                    rng.next() as usize % paths.len()
                };
                if (10..10 + p.big_files).contains(&n) {
                    n = 0;
                }
                revs[n] += 1;
                changes.push(Change::Put(n));
            }
            let (Change::Put(n) | Change::Rename(n, _)) = changes[0];
            format!("Change {}\n\nCommit {i} of the reference history.\n", paths[n])
        };
        let mark = s.commit("main", i, &message, prev, None);
        for change in changes {
            match change {
                Change::Put(n) => {
                    let rev = revs[n];
                    s.put(&paths[n], &content(n, rev));
                }
                Change::Rename(n, old) => s.rename(&old, &paths[n]),
            }
        }
        s.finish_commit();
        marks.push(mark);
        prev = Some(mark);
    }
    let tip_main = prev.expect("at least one commit");

    // feature/alpha/one: 5 commits from the middle of main; feature/beta: 3 from the tip.
    let fork = marks[main_commits / 2];
    let mut line = Some(fork);
    for k in 0..5 {
        let n = 5 + k * 3;
        let m = s.commit(
            "feature/alpha/one",
            main_commits + k,
            &format!("Alpha {k}\n"),
            line,
            None,
        );
        let rev = 1000 + k as u32;
        s.put(&format!("{}.alpha", paths[n]), &text_content(n, rev));
        s.finish_commit();
        line = Some(m);
    }
    let alpha_tip = line.unwrap();
    let mut line = Some(tip_main);
    for k in 0..3 {
        let m = s.commit(
            "feature/beta",
            main_commits + 5 + k,
            &format!("Beta {k}\n"),
            line,
            None,
        );
        s.put("beta-notes.md", format!("beta notes {k}\n").as_bytes());
        s.finish_commit();
        line = Some(m);
    }
    // The merge of feature/alpha/one into main.
    let merge = s.commit(
        "main",
        main_commits + 8,
        "Merge branch 'feature/alpha/one'\n",
        Some(tip_main),
        Some(alpha_tip),
    );
    s.put("MERGED.md", b"merged alpha\n");
    s.finish_commit();
    let _ = merge;

    // release branch and tags.
    writeln!(
        s.out,
        "reset refs/heads/release/1.0\nfrom :{}\n",
        marks[main_commits * 3 / 4]
    )
    .unwrap();
    let mut tags = Vec::new();
    for (k, name) in ["v0.1", "v0.2", "rel/2026/01", "v1.0-rc1"].iter().enumerate() {
        let at = marks[main_commits * (k + 1) / 6];
        writeln!(s.out, "reset refs/tags/{name}\nfrom :{at}\n").unwrap();
        tags.push((*name).to_owned());
    }
    for (k, name) in ["v1.0", "v2.0"].iter().enumerate() {
        let at = marks[main_commits * (k + 4) / 6];
        let time = FIXED_TIME + 400_000_000 + k as i64;
        writeln!(
            s.out,
            "tag {name}\nfrom :{at}\ntagger {} <{AUTHOR_EMAIL}> {time} +0000",
            AUTHORS[0]
        )
        .unwrap();
        s.data(format!("Release {name}\n").as_bytes());
        tags.push((*name).to_owned());
    }
    s.out.write_all(b"done\n").unwrap();
    s.out.flush().unwrap();
    drop(s);
    let result = importer.wait();
    result.assert_success();

    let rev = |args: &[&str]| git.run(dir, args).trim().to_owned();
    let tip = rev(&["rev-parse", "main"]);
    let manifest = Manifest {
        stamp: size.stamp(),
        size,
        commits: rev(&["rev-list", "--count", "--branches"])
            .parse()
            .expect("commit count"),
        files: rev(&["ls-tree", "-r", "--name-only", "main"]).lines().count(),
        root: rev(&["rev-list", "--max-parents=0", "main"]),
        middle: rev(&["rev-parse", &format!("main~{}", main_commits / 2)]),
        tip,
        branches: vec![
            "feature/alpha/one".into(),
            "feature/beta".into(),
            "main".into(),
            "release/1.0".into(),
        ],
        tags,
        hot_file: "README.md".into(),
        hot_file_commits: rev(&["rev-list", "--count", "main", "--", "README.md"])
            .parse()
            .expect("count"),
        deep_file: path_of(3, 0),
        unicode_file: path_of(1, 0),
        binary_file: paths[5].clone(),
        big_files: (10..10 + p.big_files)
            .map(|n| (path_of(n, p.big_files), p.big_size))
            .collect(),
        rename: rename.expect("a rename happened"),
    };
    assert_eq!(
        manifest.commits, p.commits,
        "the generator keeps its commit count"
    );
    manifest
}
