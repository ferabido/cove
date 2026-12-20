//! E14.4 backup and restore, E14.5 doctor, E14.9 repository maintenance.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

use cove_git::write::CreateBranch;
use cove_git::{Deadline, GitExecutor, RepoStorage};
use cove_store::{Store, StoreOptions};

use super::repos::{Fixture, user};
use crate::backup::{self, BackupTarget, RestoreError};
use crate::doctor::{self, Severity};
use crate::maintenance::{self, Task};
use crate::repos::{RepoRef, Visibility};
use crate::{Actor, Ctx, Error, RepoId, UserId};

fn admin_actor() -> Actor {
    Actor::System
}

fn plain(id: UserId) -> Actor {
    user(id, false)
}

async fn repo_with_history(f: &Fixture, name: &str, commits: i64) -> (RepoId, String) {
    let repo = f.create(f.alice, name, Visibility::Public).await.id;
    let mut parent: Option<String> = None;
    for i in 1..=commits {
        let content = format!("line {i}");
        let next = f
            .storage()
            .test_commit(
                repo.get(),
                parent.as_deref(),
                &[("README", Some(content.as_str()))],
                1_000 * i,
                &format!("commit {i}"),
            )
            .await
            .unwrap();
        parent = Some(next);
    }
    let tip = parent.unwrap();
    f.storage()
        .create_branch(
            repo.get(),
            CreateBranch {
                name: "main".into(),
                start: tip.clone(),
            },
            Deadline::after(std::time::Duration::from_secs(30)),
        )
        .await
        .unwrap();
    (repo, tip)
}

/// A context on a restored data directory.
async fn open_restored(dir: &Path) -> (Ctx, Store) {
    let store = Store::open(StoreOptions::in_dir(dir)).await.unwrap();
    let repos = RepoStorage::new(GitExecutor::default(), dir.join("repos"), dir.join("trash"));
    let ctx = Ctx::builder(store.clone())
        .repositories(repos)
        .build()
        .await
        .unwrap();
    (ctx, store)
}

fn codes_of(report: &doctor::Report) -> Vec<&'static str> {
    report.findings.iter().map(|f| f.code).collect()
}

#[tokio::test]
async fn a_backup_restores_into_an_instance_that_passes_the_doctor() {
    // The archive holds a SQLite snapshot; a PostgreSQL instance is backed up with pg_dump.
    if cove_store::POSTGRES {
        return;
    }
    let f = Fixture::new().await;
    let (repo, tip) = repo_with_history(&f, "demo", 3).await;
    let out = tempfile::tempdir().unwrap();
    let file = out.path().join("b.tar.gz");

    let outcome = backup::create_backup(f.ctx(), &admin_actor(), BackupTarget::File(file.clone()))
        .await
        .unwrap();
    assert_eq!(outcome.repositories, 1);
    assert!(outcome.bytes > 0 && outcome.files > 3);
    assert_eq!(backup::read_manifest(&file).unwrap().repositories, 1);
    // A second backup to the same file is refused, nothing is overwritten.
    assert!(matches!(
        backup::create_backup(f.ctx(), &admin_actor(), BackupTarget::File(file.clone())).await,
        Err(Error::Conflict { .. })
    ));

    let restored = out.path().join("restored");
    let result = backup::restore_archive(&file, &restored).unwrap();
    assert_eq!(result.manifest.repositories, 1);
    // Refuses a directory that holds something now.
    assert!(matches!(
        backup::restore_archive(&file, &restored),
        Err(RestoreError::NotEmpty(_))
    ));

    let (ctx, store) = open_restored(&restored).await;
    let got = crate::repos::get_repository(&ctx, &Actor::System, RepoRef::Id(repo))
        .await
        .unwrap();
    assert_eq!(got.name, "demo");
    let report = doctor::run_doctor(&ctx, &Actor::System, false).await.unwrap();
    assert!(
        report.findings.iter().all(|x| x.severity < Severity::Error),
        "{:?}",
        report.findings
    );
    assert_eq!(report.repositories_checked, 1);
    // The history is there.
    let check = maintenance::check_repository_integrity(&ctx, &Actor::System, RepoRef::Id(repo))
        .await
        .unwrap();
    assert!(check.ok && check.objects >= 3, "{check:?}");
    assert!(ctx.repos().exists(repo.get()));
    let _ = tip;
    store.close().await;
}

#[tokio::test]
async fn a_backup_under_concurrent_pushes_restores_consistently() {
    // The archive holds a SQLite snapshot; a PostgreSQL instance is backed up with pg_dump.
    if cove_store::POSTGRES {
        return;
    }
    let f = Fixture::new().await;
    let (repo, first) = repo_with_history(&f, "busy", 1).await;
    let storage = f.storage().clone();
    let writer = tokio::spawn(async move {
        let mut parent = first;
        for i in 2..40_i64 {
            let content = format!("line {i}");
            parent = storage
                .test_commit(
                    repo.get(),
                    Some(&parent),
                    &[("README", Some(content.as_str()))],
                    1_000 * i,
                    "more",
                )
                .await
                .unwrap();
            storage
                .create_branch(
                    repo.get(),
                    CreateBranch {
                        name: format!("w{i}"),
                        start: parent.clone(),
                    },
                    Deadline::after(std::time::Duration::from_secs(30)),
                )
                .await
                .unwrap();
            tokio::task::yield_now().await;
        }
    });
    let out = tempfile::tempdir().unwrap();
    let file = out.path().join("b.tar.gz");
    backup::create_backup(f.ctx(), &admin_actor(), BackupTarget::File(file.clone()))
        .await
        .unwrap();
    writer.await.unwrap();

    let restored = out.path().join("restored");
    backup::restore_archive(&file, &restored).unwrap();
    let (ctx, store) = open_restored(&restored).await;
    let report = doctor::run_doctor(&ctx, &Actor::System, false).await.unwrap();
    assert!(
        report.findings.iter().all(|x| x.severity < Severity::Error),
        "{:?}",
        report.findings
    );
    let check = maintenance::check_repository_integrity(&ctx, &Actor::System, RepoRef::Id(repo))
        .await
        .unwrap();
    assert!(
        check.ok,
        "every reference of the backup finds its objects: {check:?}"
    );
    store.close().await;
}

#[tokio::test]
async fn restore_refuses_damaged_and_hostile_archives() {
    let dir = tempfile::tempdir().unwrap();
    // Not an archive.
    let junk = dir.path().join("junk");
    std::fs::write(&junk, b"hello").unwrap();
    assert!(matches!(
        backup::restore_archive(&junk, &dir.path().join("a")),
        Err(RestoreError::Invalid(_)) | Err(RestoreError::Io(_))
    ));
    // An entry that leaves the directory.
    let evil = dir.path().join("evil.tar.gz");
    {
        let gz =
            flate2::write::GzEncoder::new(std::fs::File::create(&evil).unwrap(), flate2::Compression::fast());
        let mut tar = tar::Builder::new(gz);
        let manifest = serde_json::to_vec(&backup::Manifest {
            format: backup::FORMAT_VERSION,
            program_version: "x".into(),
            created_at_ms: 0,
            schema_version: 1,
            repositories: 0,
        })
        .unwrap();
        let mut h = tar::Header::new_gnu();
        h.set_size(manifest.len() as u64);
        tar.append_data(&mut h, "MANIFEST.json", manifest.as_slice())
            .unwrap();
        let mut h = tar::Header::new_gnu();
        h.set_size(1);
        // `append_data` refuses `..`; write the raw name.
        h.as_old_mut().name[..9].copy_from_slice(b"repos/../");
        h.set_cksum();
        tar.append(&h, &b"x"[..]).unwrap();
        tar.into_inner().unwrap().finish().unwrap();
    }
    let target = dir.path().join("b");
    assert!(backup::restore_archive(&evil, &target).is_err());
    assert!(!target.join("ferabido-cove.db").exists());
}

#[tokio::test]
async fn the_doctor_finds_and_repairs_a_damaged_directory() {
    let f = Fixture::new().await;
    let (kept, _) = repo_with_history(&f, "kept", 1).await;
    let (lost, _) = repo_with_history(&f, "lost", 1).await;
    let data = f.ctx().data_dir();
    std::fs::set_permissions(data.join("secret.key"), std::fs::Permissions::from_mode(0o644)).ok();
    // A repository without its directory, a directory without a repository.
    let path = cove_git::repo_path(data.join("repos"), lost.get());
    std::fs::remove_dir_all(&path).unwrap();
    let orphan = cove_git::repo_path(data.join("repos"), 9_999);
    std::fs::create_dir_all(&orphan).unwrap();
    std::fs::write(orphan.join("HEAD"), "ref: refs/heads/main\n").unwrap();

    let report = doctor::run_doctor(f.ctx(), &admin_actor(), false).await.unwrap();
    let codes = codes_of(&report);
    assert!(codes.contains(&"repository_missing"), "{codes:?}");
    assert!(codes.contains(&"repository_directory_orphan"), "{codes:?}");
    assert!(report.has_problems());
    assert_eq!(report.findings[0].severity, Severity::Error, "most serious first");

    let repaired = doctor::run_doctor(f.ctx(), &admin_actor(), true).await.unwrap();
    let orphan_finding = repaired
        .findings
        .iter()
        .find(|x| x.code == "repository_directory_orphan")
        .unwrap();
    assert!(orphan_finding.repaired);
    assert!(!orphan.exists(), "the orphan went to the trash");
    assert!(
        repaired
            .findings
            .iter()
            .find(|x| x.code == "repository_missing")
            .is_some_and(|x| !x.repaired),
        "a missing repository cannot be repaired"
    );
    // Run again: the orphan is gone, the missing repository remains, the kept one is untouched.
    let after = doctor::run_doctor(f.ctx(), &admin_actor(), false).await.unwrap();
    assert!(!codes_of(&after).contains(&"repository_directory_orphan"));
    assert!(f.ctx().repos().exists(kept.get()));
}

#[tokio::test]
async fn only_administrators_run_the_operations() {
    let f = Fixture::new().await;
    let (repo, _) = repo_with_history(&f, "demo", 1).await;
    let alice = plain(f.alice);
    assert!(matches!(
        doctor::run_doctor(f.ctx(), &alice, false).await,
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        backup::create_backup(f.ctx(), &alice, BackupTarget::Default).await,
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        maintenance::maintain_repository(f.ctx(), &alice, RepoRef::Id(repo), Task::Gc).await,
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        maintenance::check_repository_integrity(f.ctx(), &Actor::Anonymous, RepoRef::Id(repo)).await,
        Err(Error::Unauthenticated)
    ));
}

#[tokio::test]
async fn maintenance_during_pushes_loses_nothing_and_updates_the_size() {
    let f = Fixture::new().await;
    let (repo, first) = repo_with_history(&f, "busy", 2).await;
    let before = crate::repos::get_repository(f.ctx(), &Actor::System, RepoRef::Id(repo))
        .await
        .unwrap();
    assert_eq!(before.git_size, 0, "nothing measured yet");

    let storage = f.storage().clone();
    let writer = tokio::spawn(async move {
        let mut parent = first;
        let mut ids = Vec::new();
        for i in 10..40_i64 {
            let content = format!("line {i}");
            parent = storage
                .test_commit(
                    repo.get(),
                    Some(&parent),
                    &[("README", Some(content.as_str()))],
                    i,
                    "p",
                )
                .await
                .unwrap();
            ids.push(parent.clone());
            storage
                .create_branch(
                    repo.get(),
                    CreateBranch {
                        name: format!("w{i}"),
                        start: parent.clone(),
                    },
                    Deadline::after(std::time::Duration::from_secs(30)),
                )
                .await
                .unwrap();
            tokio::task::yield_now().await;
        }
        parent
    });
    let outcome = maintenance::maintain_repository(f.ctx(), &admin_actor(), RepoRef::Id(repo), Task::Gc)
        .await
        .unwrap();
    assert!(outcome.size_after > 0);
    let tip = writer.await.unwrap();

    let after = crate::repos::get_repository(f.ctx(), &Actor::System, RepoRef::Id(repo))
        .await
        .unwrap();
    assert_eq!(
        after.git_size, outcome.size_after,
        "the measured size is recorded"
    );
    let check = maintenance::check_repository_integrity(f.ctx(), &admin_actor(), RepoRef::Id(repo))
        .await
        .unwrap();
    assert!(check.ok, "{check:?}");
    // The newest commit written during the run is still readable.
    let facts = f
        .storage()
        .facts(repo.get(), Deadline::after(std::time::Duration::from_secs(30)))
        .await
        .unwrap();
    assert!(!facts.empty);
    let _ = tip;

    let all = maintenance::run_all(f.ctx(), &admin_actor(), Task::Sizes)
        .await
        .unwrap();
    assert_eq!((all.repositories, all.failed), (1, 0));
    let _ = Arc::new(());
}

/// Loose object files below `objects/` of repository `repo` and the packs there (E24.9).
fn object_files(f: &Fixture, repo: RepoId) -> (usize, usize) {
    let objects = cove_git::repo_path(f.storage().repos_dir(), repo.get()).join("objects");
    let mut loose = 0;
    for entry in std::fs::read_dir(&objects).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.len() == 2 && entry.path().is_dir() {
            loose += std::fs::read_dir(entry.path()).unwrap().count();
        }
    }
    let packs = std::fs::read_dir(objects.join("pack"))
        .map(|d| {
            d.flatten()
                .filter(|e| e.file_name().to_string_lossy().ends_with(".pack"))
                .count()
        })
        .unwrap_or(0);
    (loose, packs)
}

#[tokio::test]
async fn the_auto_pack_job_packs_many_loose_objects_and_leaves_few_alone() {
    let f = Fixture::new().await;
    let (few, _) = repo_with_history(&f, "few", 3).await;
    let (many, tip) = repo_with_history(&f, "many", 50).await;
    let (loose_before, packs_before) = object_files(&f, many);
    assert!(
        loose_before > 100 && packs_before == 0,
        "{loose_before} {packs_before}"
    );

    let payload = |id: RepoId| format!("{{\"repo\":{}}}", id.get());
    maintenance::run_auto_pack_job(f.ctx(), &payload(few))
        .await
        .unwrap();
    let (few_loose, few_packs) = object_files(&f, few);
    assert!(few_loose > 0 && few_packs == 0, "a few loose objects stay");

    maintenance::run_auto_pack_job(f.ctx(), &payload(many))
        .await
        .unwrap();
    assert_eq!(
        object_files(&f, many),
        (0, 1),
        "packed, the loose copies are gone"
    );
    let after = crate::repos::get_repository(f.ctx(), &Actor::System, RepoRef::Id(many))
        .await
        .unwrap();
    assert!(after.git_size > 0, "the size is recorded");
    let check = maintenance::check_repository_integrity(f.ctx(), &admin_actor(), RepoRef::Id(many))
        .await
        .unwrap();
    assert!(check.ok, "{check:?}");
    let _ = tip;

    // A repository that is gone is not an error; a broken payload is.
    maintenance::run_auto_pack_job(f.ctx(), &payload(RepoId::new(9999)))
        .await
        .unwrap();
    assert!(maintenance::run_auto_pack_job(f.ctx(), "nonsense").await.is_err());
}
