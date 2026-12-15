//! Prepares the reference repositories (`scripts/reference-repos.sh`, `docs/dev/budgets.md`).
//!
//! `reference-repos [small|medium|large|all]... [--dir <directory>]`; without a size: `small` and `medium`.

#![allow(clippy::print_stdout, clippy::print_stderr, reason = "a command line tool")]

use cove_test::GitClient;
use cove_test::reference::{self, RefSize};

fn main() {
    let mut sizes = Vec::new();
    let mut dir = reference::default_dir();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dir" => dir = args.next().expect("--dir needs a directory").into(),
            "all" => sizes.extend([RefSize::Small, RefSize::Medium, RefSize::Large]),
            other => sizes.push(RefSize::parse(other).unwrap_or_else(|| {
                eprintln!("usage: reference-repos [small|medium|large|all]... [--dir <directory>]");
                std::process::exit(2)
            })),
        }
    }
    if sizes.is_empty() {
        sizes = vec![RefSize::Small, RefSize::Medium];
    }
    let git = GitClient::find().expect("git is required to prepare reference repositories");
    for size in sizes {
        let started = std::time::Instant::now();
        let cached = reference::cached(&dir, size).is_some();
        let repo = reference::ensure(&git, &dir, size);
        println!(
            "{}: {} commits, {} files, {} ({:.1}s) {}",
            size.name(),
            repo.manifest.commits,
            repo.manifest.files,
            if cached { "up to date" } else { "built" },
            started.elapsed().as_secs_f32(),
            repo.path.display()
        );
    }
}
