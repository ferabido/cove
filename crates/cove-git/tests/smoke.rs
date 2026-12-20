//! Smoke test: the ferabido library works through `cove-git`. The handles are isolated, so the machine's git
//! configuration is neither read nor written.

use cove_git::{GitRepo, RefTarget};

#[test]
fn init_bare_write_blob_list_references() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("repo.git");

    let repo = GitRepo::init_bare(&path).unwrap();
    assert!(
        path.join("objects").is_dir(),
        "a bare repository has objects/ in its root"
    );
    assert!(!path.join(".git").exists());

    let blob = repo.write_blob(b"hello forge\n").unwrap();
    // A SHA-1 or SHA-256 name in hex.
    assert!(matches!(blob.to_hex().len(), 40 | 64));
    assert_eq!(
        blob,
        repo.write_blob(b"hello forge\n").unwrap(),
        "same content, same id"
    );

    repo.set_reference("refs/tags/smoke", blob).unwrap();

    let refs = repo.references("refs/").unwrap();
    assert_eq!(
        refs,
        vec![("refs/tags/smoke".to_string(), RefTarget::Object(blob))]
    );

    // Reopening sees the same state.
    let reopened = GitRepo::open(&path).unwrap();
    assert_eq!(reopened.references("refs/tags/").unwrap(), refs);
}

#[test]
fn open_missing_repository_is_a_typed_error() {
    let dir = tempfile::tempdir().unwrap();
    let err = GitRepo::open(dir.path().join("nothing")).unwrap_err();
    assert!(matches!(err, cove_git::GitError::Open(_)), "{err}");
}
