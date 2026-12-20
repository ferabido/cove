//! Puts the commit of this repository and the pinned ferabido revision into the binary for `--version`.
//! The variable names start with `COVE_BUILD_`, a prefix the settings loader ignores: `cargo run` passes
//! them on to the program.
//!
//! Reads `.git` and `Cargo.lock` as files: a build script starts no programs either.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("set by cargo"));
    let root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("crates/ferabido-cove lies two levels below the workspace root")
        .to_path_buf();

    println!("cargo:rerun-if-env-changed=COVE_BUILD_COMMIT");
    let commit = env::var("COVE_BUILD_COMMIT")
        .ok()
        .filter(|value| !value.is_empty())
        .or_else(|| head_commit(&root.join(".git")))
        .map(|id| short(&id))
        .unwrap_or_else(|| "unknown".to_owned());

    let lock = root.join("Cargo.lock");
    println!("cargo:rerun-if-changed={}", lock.display());
    let ferabido = ferabido_revision(&lock)
        .map(|id| short(&id))
        .unwrap_or_else(|| "unknown".to_owned());

    println!("cargo:rustc-env=COVE_BUILD_GIT_COMMIT={commit}");
    println!("cargo:rustc-env=COVE_BUILD_FERABIDO_REVISION={ferabido}");
}

fn short(id: &str) -> String {
    id.chars().take(12).collect()
}

/// The commit `HEAD` names, following a worktree's `gitdir:` file and `commondir`.
fn head_commit(dot_git: &Path) -> Option<String> {
    let git_dir = if dot_git.is_file() {
        let text = fs::read_to_string(dot_git).ok()?;
        let path = PathBuf::from(text.strip_prefix("gitdir:")?.trim());
        if path.is_absolute() {
            path
        } else {
            dot_git.parent()?.join(path)
        }
    } else {
        dot_git.to_path_buf()
    };
    let common_dir = match fs::read_to_string(git_dir.join("commondir")) {
        Ok(text) => git_dir.join(text.trim()),
        Err(_) => git_dir.clone(),
    };

    let head_path = git_dir.join("HEAD");
    println!("cargo:rerun-if-changed={}", head_path.display());
    let head = fs::read_to_string(head_path).ok()?;
    let Some(name) = head.trim().strip_prefix("ref:").map(str::trim) else {
        return Some(head.trim().to_owned());
    };
    for dir in [&git_dir, &common_dir] {
        let path = dir.join(name);
        if path.is_file() {
            println!("cargo:rerun-if-changed={}", path.display());
            return fs::read_to_string(path).ok().map(|id| id.trim().to_owned());
        }
    }
    let packed = common_dir.join("packed-refs");
    println!("cargo:rerun-if-changed={}", packed.display());
    let text = fs::read_to_string(packed).ok()?;
    text.lines()
        .filter_map(|line| line.split_once(' '))
        .find(|(_, refname)| *refname == name)
        .map(|(id, _)| id.to_owned())
}

/// The revision of the first ferabido package in `Cargo.lock` (`source = "git+...?rev=...#<id>"`).
fn ferabido_revision(lock: &Path) -> Option<String> {
    let text = fs::read_to_string(lock).ok()?;
    text.lines()
        .filter_map(|line| line.trim().strip_prefix("source = \"git+"))
        .find(|source| source.contains("/ferabido"))
        .and_then(|source| source.rsplit_once('#'))
        .map(|(_, id)| id.trim_end_matches('"').to_owned())
}
