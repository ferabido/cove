//! The access check of repositories (E05.3, E05.4) through the services: private repositories are not
//! found, internal ones only for signed-in users, collaborators get the level of their role, lists show
//! exactly what may be read, "require sign-in" shuts anonymous actors out, the grants are read once per
//! call, an archived repository refuses every content write, and no service function bypasses the check.
//! The decision tables themselves are tested in `repos/access.rs`.

use std::collections::BTreeMap;

use cove_store::count_queries;

use super::repos::{Fixture, token, user};
use crate::collaborators::{self, AddCollaborator, RemoveCollaborator, SetCollaboratorRole};
use crate::instance::{self, UpdateInstanceSettings};
use crate::repos::access::{Db, Resolver, Wanted};
use crate::repos::{
    self, ChangeVisibility, RepoAccess, RepoRef, Repository, RepositoryQuery, Role, Unit, UpdateRepository,
    Visibility,
};
use crate::users::{self, CreateUser};
use crate::{Actor, Error, PageRequest, RepoId, UserId, codes};

/// Makes `user` a collaborator of `repo` with `role`, directly in the store (the service is tested in
/// `collaborators.rs`).
pub(super) async fn collaborate(f: &Fixture, repo: RepoId, user: UserId, role: Role) {
    let role = match role {
        Role::Read => "read",
        Role::Write => "write",
        Role::Admin => "admin",
    };
    let mut tx = f.t.store.write().await.unwrap();
    cove_store::collaborators::insert(&mut tx, repo, user, role, super::T0)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

/// Creates the user `name`.
pub(super) async fn make_user(f: &Fixture, name: &str) -> UserId {
    let input = CreateUser {
        name: name.to_owned(),
        email: format!("{name}@example.com"),
        ..Default::default()
    };
    users::create_user(f.ctx(), &Actor::System, input)
        .await
        .unwrap()
        .id
}

async fn set_require_sign_in(f: &Fixture, on: bool) {
    let input = UpdateInstanceSettings {
        require_sign_in: Some(on),
        ..Default::default()
    };
    instance::update_instance_settings(f.ctx(), &Actor::System, input)
        .await
        .unwrap();
}

#[tokio::test]
async fn private_repositories_are_not_found_for_those_without_access() {
    let f = Fixture::new().await;
    let secret = f.create(f.alice, "secret", Visibility::Private).await;
    for actor in [
        Actor::Anonymous,
        user(f.bob, false),
        token(f.bob, false, "all", None, false),
        token(f.alice, false, "read:user", None, false),
        token(f.alice, false, "all", Some(&[RepoId::new(999)]), false),
    ] {
        let result = repos::get_repository(f.ctx(), &actor, secret.id.into()).await;
        assert_eq!(result, Err(Error::NotFound), "{actor:?}");
        let result = repos::update_repository(f.ctx(), &actor, UpdateRepository::of(secret.id)).await;
        assert_eq!(result, Err(Error::NotFound), "{actor:?}");
        let result = repos::delete_repository(f.ctx(), &actor, secret.id.into()).await;
        assert_eq!(result, Err(Error::NotFound), "{actor:?}");
        let result =
            repos::preview_visibility_change(f.ctx(), &actor, secret.id.into(), Visibility::Public).await;
        assert_eq!(result, Err(Error::NotFound), "{actor:?}");
        let change = ChangeVisibility {
            repo: secret.id.into(),
            visibility: Visibility::Public,
            confirm: "x".into(),
        };
        let result = repos::change_visibility(f.ctx(), &actor, change).await;
        assert_eq!(result, Err(Error::NotFound), "{actor:?}");
        let result = repos::archive_repository(f.ctx(), &actor, secret.id.into()).await;
        assert_eq!(result, Err(Error::NotFound), "{actor:?}");
        let result = repos::unarchive_repository(f.ctx(), &actor, secret.id.into()).await;
        assert_eq!(result, Err(Error::NotFound), "{actor:?}");
    }
    for (actor, level) in [
        (user(f.alice, false), RepoAccess::Admin),
        (user(f.admin, true), RepoAccess::Admin),
        (Actor::System, RepoAccess::Admin),
        (
            token(f.alice, false, "read:repository", None, false),
            RepoAccess::Read,
        ),
        (
            token(f.alice, false, "all", Some(&[secret.id]), true),
            RepoAccess::Read,
        ),
    ] {
        let got = repos::get_repository(f.ctx(), &actor, secret.id.into())
            .await
            .unwrap();
        assert_eq!(got.permission, level, "{actor:?}");
    }
}

#[tokio::test]
async fn internal_repositories_are_for_signed_in_users_only() {
    let f = Fixture::new().await;
    let internal = f.create(f.alice, "team", Visibility::Internal).await;
    assert_eq!(internal.visibility, Visibility::Internal);
    for actor in [
        Actor::Anonymous,
        token(f.bob, false, "write:issue", None, false),
        token(f.bob, false, "all", Some(&[RepoId::new(999)]), false),
    ] {
        let result = repos::get_repository(f.ctx(), &actor, internal.id.into()).await;
        assert_eq!(result, Err(Error::NotFound), "{actor:?}");
    }
    for actor in [
        user(f.bob, false),
        token(f.bob, false, "read:repository", None, false),
    ] {
        let got = repos::get_repository(f.ctx(), &actor, internal.id.into())
            .await
            .unwrap();
        assert_eq!(got.permission, RepoAccess::Read, "{actor:?}");
        let result = repos::update_repository(f.ctx(), &actor, UpdateRepository::of(internal.id)).await;
        assert_eq!(result, Err(Error::Forbidden), "{actor:?}");
    }
    set_require_sign_in(&f, true).await;
    assert_eq!(
        repos::get_repository(f.ctx(), &Actor::Anonymous, internal.id.into()).await,
        Err(Error::Unauthenticated)
    );
}

#[tokio::test]
async fn collaborators_get_the_level_of_their_role() {
    let f = Fixture::new().await;
    let carol = make_user(&f, "carol").await;
    let dave = make_user(&f, "dave").await;
    let secret = f.create(f.alice, "secret", Visibility::Private).await;
    collaborate(&f, secret.id, f.bob, Role::Read).await;
    collaborate(&f, secret.id, carol, Role::Write).await;
    collaborate(&f, secret.id, dave, Role::Admin).await;
    for (who, level) in [
        (f.bob, RepoAccess::Read),
        (carol, RepoAccess::Write),
        (dave, RepoAccess::Admin),
    ] {
        let (got, queries) = count_queries(repos::get_repository(
            f.ctx(),
            &user(who, false),
            RepoRef::name("alice", "secret"),
        ))
        .await;
        assert_eq!(got.unwrap().permission, level);
        assert_eq!(queries, 1, "the grants come with the row");
        // A token keeps the role within its scopes.
        let reader = token(who, false, "read:repository", None, false);
        let got = repos::get_repository(f.ctx(), &reader, secret.id.into())
            .await
            .unwrap();
        assert_eq!(got.permission, RepoAccess::Read);
    }
    // Settings need admin: refused for read and write, allowed for the admin collaborator.
    for who in [f.bob, carol] {
        let mut change = UpdateRepository::of(secret.id);
        change.description = Some("changed".to_owned());
        let result = repos::update_repository(f.ctx(), &user(who, false), change).await;
        assert_eq!(result, Err(Error::Forbidden));
        let result = repos::delete_repository(f.ctx(), &user(who, false), secret.id.into()).await;
        assert_eq!(result, Err(Error::Forbidden));
    }
    let mut change = UpdateRepository::of(secret.id);
    change.description = Some("by dave".to_owned());
    let (updated, queries) =
        count_queries(repos::update_repository(f.ctx(), &user(dave, false), change)).await;
    let updated = updated.unwrap();
    assert_eq!(
        (updated.description.as_str(), updated.permission),
        ("by dave", RepoAccess::Admin)
    );
    // The write includes the event feed entry (E03.13).
    assert!(queries <= 3, "{queries} queries: load with grants, write, feed");
    // The admin collaborator changes the visibility too; the others may not even preview it.
    for who in [f.bob, carol] {
        let result = repos::preview_visibility_change(
            f.ctx(),
            &user(who, false),
            secret.id.into(),
            Visibility::Internal,
        )
        .await;
        assert_eq!(result.map(|_| ()), Err(Error::Forbidden));
    }
    let preview = repos::preview_visibility_change(
        f.ctx(),
        &user(dave, false),
        secret.id.into(),
        Visibility::Internal,
    )
    .await
    .unwrap();
    let change = ChangeVisibility {
        repo: secret.id.into(),
        visibility: Visibility::Internal,
        confirm: preview.confirm,
    };
    let updated = repos::change_visibility(f.ctx(), &user(dave, false), change)
        .await
        .unwrap();
    assert_eq!(
        (updated.visibility, updated.permission),
        (Visibility::Internal, RepoAccess::Admin)
    );
    // Others still see nothing of a private repository, whoever collaborates on it.
    let other = make_user(&f, "eve").await;
    let hidden = f.create(f.alice, "hidden", Visibility::Private).await;
    collaborate(&f, hidden.id, f.bob, Role::Admin).await;
    assert_eq!(
        repos::get_repository(f.ctx(), &user(other, false), hidden.id.into()).await,
        Err(Error::NotFound)
    );
    repos::delete_repository(f.ctx(), &user(f.bob, false), hidden.id.into())
        .await
        .unwrap();
}

#[tokio::test]
async fn lists_show_exactly_the_repositories_the_actor_may_read() {
    let f = Fixture::new().await;
    let carol = make_user(&f, "carol").await;
    let a_pub = f.create(f.alice, "a-pub", Visibility::Public).await;
    let a_int = f.create(f.alice, "a-int", Visibility::Internal).await;
    let a_priv = f.create(f.alice, "a-priv", Visibility::Private).await;
    let a_shared = f.create(f.alice, "a-shared", Visibility::Private).await;
    let b_pub = f.create(f.bob, "b-pub", Visibility::Public).await;
    let b_int = f.create(f.bob, "b-int", Visibility::Internal).await;
    let b_priv = f.create(f.bob, "b-priv", Visibility::Private).await;
    collaborate(&f, a_shared.id, f.bob, Role::Read).await;
    collaborate(&f, a_shared.id, carol, Role::Admin).await;
    collaborate(&f, b_priv.id, carol, Role::Write).await;
    let all = [&a_pub, &a_int, &a_priv, &a_shared, &b_pub, &b_int, &b_priv];
    let actors = [
        Actor::Anonymous,
        Actor::System,
        user(f.alice, false),
        user(f.bob, false),
        user(carol, false),
        user(f.admin, true),
        token(f.alice, false, "read:repository", None, false),
        token(
            f.alice,
            false,
            "read:repository",
            Some(&[a_priv.id, b_pub.id, b_priv.id]),
            false,
        ),
        token(carol, false, "all", None, true),
        token(
            carol,
            false,
            "read:repository",
            Some(&[a_shared.id, a_int.id]),
            false,
        ),
        token(f.admin, true, "write:repository", None, false),
        token(f.alice, false, "write:issue", None, false),
    ];
    for require_sign_in in [false, true] {
        set_require_sign_in(&f, require_sign_in).await;
        for actor in &actors {
            // Name and level of every repository the actor may read, and the same through the list.
            let mut readable = BTreeMap::new();
            for repo in all {
                if let Ok(got) = repos::get_repository(f.ctx(), actor, repo.id.into()).await {
                    readable.insert(repo.full_name.clone(), got.permission);
                }
            }
            let (listed, queries) = count_queries(repos::list_repositories(
                f.ctx(),
                actor,
                RepositoryQuery::default(),
                PageRequest::first(),
            ))
            .await;
            assert!(
                queries <= 1,
                "{actor:?}: {queries} queries, the grants come with the rows"
            );
            let listed = listed.map(|page| {
                page.items
                    .into_iter()
                    .map(|r| (r.full_name, r.permission))
                    .collect::<BTreeMap<_, _>>()
            });
            match listed {
                Ok(listed) => assert_eq!(listed, readable, "{actor:?}, require sign-in {require_sign_in}"),
                Err(error) => assert!(
                    readable.is_empty(),
                    "{actor:?} cannot list ({error:?}) but reads {readable:?}"
                ),
            }
        }
    }
}

#[tokio::test]
async fn require_sign_in_shuts_anonymous_actors_out() {
    let f = Fixture::new().await;
    let public = f.create(f.alice, "open", Visibility::Public).await;
    set_require_sign_in(&f, true).await;
    let anonymous = Actor::Anonymous;
    assert_eq!(
        repos::get_repository(f.ctx(), &anonymous, public.id.into()).await,
        Err(Error::Unauthenticated)
    );
    // Not even whether a repository exists.
    assert_eq!(
        repos::get_repository(f.ctx(), &anonymous, RepoRef::name("alice", "nope")).await,
        Err(Error::Unauthenticated)
    );
    assert_eq!(
        repos::list_repositories(
            f.ctx(),
            &anonymous,
            RepositoryQuery::default(),
            PageRequest::first()
        )
        .await,
        Err(Error::Unauthenticated)
    );
    // Signed-in users still see public repositories.
    let got = repos::get_repository(f.ctx(), &user(f.bob, false), public.id.into())
        .await
        .unwrap();
    assert_eq!(got.permission, RepoAccess::Read);

    set_require_sign_in(&f, false).await;
    repos::get_repository(f.ctx(), &anonymous, public.id.into())
        .await
        .unwrap();
}

// ---------------------------------------------------------------------------------------------------
// No service function bypasses the access check (E05.3)

/// The public functions of a Rust source at the top level (`pub fn` / `pub async fn` in column 0) with
/// their bodies (up to the next `}` in column 0).
pub(super) fn top_level_functions(source: &str) -> Vec<(String, String)> {
    let mut functions = Vec::new();
    let mut current: Option<(String, String)> = None;
    for line in source.lines() {
        if let Some((name, body)) = &mut current {
            body.push_str(line);
            body.push('\n');
            if line == "}" {
                functions.push((std::mem::take(name), std::mem::take(body)));
                current = None;
            }
            continue;
        }
        let signature = line
            .strip_prefix("pub async fn ")
            .or_else(|| line.strip_prefix("pub fn "));
        if let Some(rest) = signature {
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            current = Some((name, format!("{line}\n")));
        }
    }
    functions
}

/// The functions that do not call into `access::` (the module that decides).
pub(super) fn bypassing(source: &str) -> Vec<String> {
    top_level_functions(source)
        .into_iter()
        .filter(|(_, body)| !body.contains("access::"))
        .map(|(name, _)| name)
        .collect()
}

/// The files of the repository services, scanned for functions that bypass the check.
const SERVICE_SOURCES: [&str; 3] = [
    include_str!("../repos/mod.rs"),
    include_str!("../repos/settings.rs"),
    include_str!("../collaborators/mod.rs"),
];

/// The public functions of [`SERVICE_SOURCES`], in order.
fn service_names() -> Vec<String> {
    SERVICE_SOURCES
        .iter()
        .flat_map(|source| top_level_functions(source))
        .map(|(name, _)| name)
        .collect()
}

#[test]
fn every_service_function_calls_the_access_check() {
    assert_eq!(
        service_names(),
        [
            "create_repository",
            "get_repository",
            "list_repositories",
            "update_repository",
            "delete_repository",
            "purge_trash",
            "preview_visibility_change",
            "change_visibility",
            "archive_repository",
            "unarchive_repository",
            "add_collaborator",
            "set_collaborator_role",
            "remove_collaborator",
            "list_collaborators",
            "leave_repository",
        ],
        "a new service function is scanned too; update this list and ON_ARCHIVED"
    );
    for source in SERVICE_SOURCES {
        assert_eq!(bypassing(source), Vec::<String>::new());
    }

    // The scan catches a planted function that decides nothing.
    let planted = "pub async fn sneaky(ctx: &Ctx) -> Result<(), Error> {\n    store::delete(1).await\n}\n\
                   pub fn fine(actor: &Actor) {\n    access::create(actor, None);\n}\n";
    assert_eq!(bypassing(planted), ["sneaky"]);
}

/// What a repository service does on an archived repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OnArchived {
    /// Not about one existing repository (creating one, emptying the trash).
    NoRepository,
    /// Reads it, as before.
    Reads,
    /// Changes its settings, archives, unarchives or deletes it: its administrators still may, the others
    /// are refused as before.
    Settings,
    /// Changes only the actor's own role (leaving): a collaborator still may, as before.
    Own,
    /// Writes content (code, issues, pull requests, releases, wiki): refused with `repository_archived`
    /// even for its administrators.
    #[expect(
        dead_code,
        reason = "no content service exists yet; pushes, issues and releases join the table as they arrive"
    )]
    Content,
}

/// Every scanned service, classified ([`OnArchived`]). A new service must be added here as well.
const ON_ARCHIVED: [(&str, OnArchived); 15] = [
    ("create_repository", OnArchived::NoRepository),
    ("get_repository", OnArchived::Reads),
    ("list_repositories", OnArchived::Reads),
    ("update_repository", OnArchived::Settings),
    ("delete_repository", OnArchived::Settings),
    ("purge_trash", OnArchived::NoRepository),
    ("preview_visibility_change", OnArchived::Settings),
    ("change_visibility", OnArchived::Settings),
    ("archive_repository", OnArchived::Settings),
    ("unarchive_repository", OnArchived::Settings),
    ("add_collaborator", OnArchived::Settings),
    ("set_collaborator_role", OnArchived::Settings),
    ("remove_collaborator", OnArchived::Settings),
    ("list_collaborators", OnArchived::Settings),
    ("leave_repository", OnArchived::Own),
];

/// Calls the service `name` on `repo` as `actor`, with an input that changes something. `newcomer` has
/// no role in `repo`, `maintainer` is its admin collaborator.
async fn call_service(
    f: &Fixture,
    actor: &Actor,
    name: &str,
    repo: &Repository,
    (newcomer, maintainer): (UserId, UserId),
) -> Result<(), Error> {
    let id = repo.id;
    match name {
        "get_repository" => repos::get_repository(f.ctx(), actor, id.into()).await.map(drop),
        "list_repositories" => {
            let page =
                repos::list_repositories(f.ctx(), actor, RepositoryQuery::default(), PageRequest::first())
                    .await?;
            assert!(page.items.iter().any(|item| item.id == id), "{actor:?}");
            Ok(())
        }
        "update_repository" => {
            let mut change = UpdateRepository::of(id);
            change.description = Some(format!("changed by {actor:?}"));
            repos::update_repository(f.ctx(), actor, change).await.map(drop)
        }
        "delete_repository" => repos::delete_repository(f.ctx(), actor, id.into()).await,
        "preview_visibility_change" => {
            repos::preview_visibility_change(f.ctx(), actor, id.into(), Visibility::Internal)
                .await
                .map(drop)
        }
        "change_visibility" => {
            let preview =
                repos::preview_visibility_change(f.ctx(), actor, id.into(), Visibility::Internal).await?;
            let change = ChangeVisibility {
                repo: id.into(),
                visibility: Visibility::Internal,
                confirm: preview.confirm,
            };
            repos::change_visibility(f.ctx(), actor, change).await.map(drop)
        }
        "archive_repository" => repos::archive_repository(f.ctx(), actor, id.into())
            .await
            .map(drop),
        "unarchive_repository" => repos::unarchive_repository(f.ctx(), actor, id.into())
            .await
            .map(drop),
        "add_collaborator" => {
            let input = AddCollaborator {
                repo: id.into(),
                user: newcomer.into(),
                role: Role::Read,
            };
            collaborators::add_collaborator(f.ctx(), actor, input)
                .await
                .map(drop)
        }
        "set_collaborator_role" => {
            let input = SetCollaboratorRole {
                repo: id.into(),
                user: maintainer.into(),
                role: Role::Write,
            };
            collaborators::set_collaborator_role(f.ctx(), actor, input)
                .await
                .map(drop)
        }
        "remove_collaborator" => {
            let input = RemoveCollaborator {
                repo: id.into(),
                user: maintainer.into(),
            };
            collaborators::remove_collaborator(f.ctx(), actor, input).await
        }
        "list_collaborators" => {
            collaborators::list_collaborators(f.ctx(), actor, id.into(), PageRequest::first())
                .await
                .map(drop)
        }
        "leave_repository" => collaborators::leave_repository(f.ctx(), actor, id.into()).await,
        other => panic!("{other} is not about one repository"),
    }
}

#[tokio::test]
async fn an_archived_repository_refuses_every_content_write() {
    let f = Fixture::new().await;
    let carol = make_user(&f, "carol").await;
    let dave = make_user(&f, "dave").await;
    let archived_repo = |name: String| {
        let f = &f;
        async move {
            let repo = f.create(f.alice, &name, Visibility::Public).await;
            collaborate(f, repo.id, f.bob, Role::Write).await;
            collaborate(f, repo.id, carol, Role::Admin).await;
            repos::archive_repository(f.ctx(), &Actor::System, repo.id.into())
                .await
                .unwrap()
        }
    };

    // Every service, as an administrator of the repository (its owner) and as a write collaborator.
    let names: Vec<&str> = ON_ARCHIVED.iter().map(|(name, _)| *name).collect();
    assert_eq!(names, service_names(), "every scanned service is classified");
    let (owner, writer) = (user(f.alice, false), user(f.bob, false));
    for (name, on_archived) in ON_ARCHIVED {
        if on_archived == OnArchived::NoRepository {
            continue;
        }
        let repo = archived_repo(format!("svc-{name}")).await;
        let as_writer = call_service(&f, &writer, name, &repo, (dave, carol)).await;
        let as_owner = call_service(&f, &owner, name, &repo, (dave, carol)).await;
        let archived = Err(Error::conflict(codes::REPOSITORY_ARCHIVED));
        let expected = match on_archived {
            OnArchived::Reads => (Ok(()), Ok(())),
            OnArchived::Settings => (Err(Error::Forbidden), Ok(())),
            OnArchived::Own => (Ok(()), Err(Error::conflict(codes::NOT_COLLABORATOR))),
            OnArchived::Content => (archived.clone(), archived),
            OnArchived::NoRepository => unreachable!(),
        };
        assert_eq!((as_writer, as_owner), expected, "{name}");
    }

    // Every content unit, for everyone who may write to it otherwise; reading stays, and so do the
    // settings for the administrators of the repository.
    let repo = archived_repo("units".to_owned()).await;
    let only = [repo.id];
    let writers = [
        (Actor::System, true),
        (user(f.admin, true), true),
        (user(f.alice, false), true),
        (user(carol, false), true),
        (token(f.alice, false, "all", None, false), true),
        (user(f.bob, false), false),
        (
            token(f.bob, false, "write:repository,write:issue", Some(&only), false),
            false,
        ),
    ];
    for (actor, administers) in &writers {
        let mut resolver = Resolver::new(f.ctx(), actor);
        let store = f.ctx().store();
        for unit in Unit::ALL {
            let row = resolver
                .load(Db::Reader(store), &RepoRef::Id(repo.id))
                .await
                .unwrap();
            let read = resolver
                .authorize(Db::Reader(store), row.clone(), Wanted::read(unit))
                .await
                .map(|granted| granted.level());
            let write = resolver
                .authorize(Db::Reader(store), row, Wanted::write(unit))
                .await
                .map(|granted| granted.level());
            if unit.is_content() {
                assert!(read.is_ok(), "{actor:?} {unit:?}");
                assert_eq!(
                    write,
                    Err(Error::conflict(codes::REPOSITORY_ARCHIVED)),
                    "{actor:?} {unit:?}"
                );
            } else {
                assert_eq!(write.is_ok(), *administers, "{actor:?} {unit:?}");
                assert_eq!(read.is_ok(), *administers, "{actor:?} {unit:?}");
            }
        }
    }
    // Taken out of the archive, the same writes are allowed again.
    repos::unarchive_repository(f.ctx(), &user(carol, false), repo.id.into())
        .await
        .unwrap();
    for (actor, _) in &writers {
        let mut resolver = Resolver::new(f.ctx(), actor);
        let store = f.ctx().store();
        let row = resolver
            .load(Db::Reader(store), &RepoRef::Id(repo.id))
            .await
            .unwrap();
        assert!(
            resolver
                .authorize(Db::Reader(store), row, Wanted::write(Unit::Code))
                .await
                .is_ok(),
            "{actor:?}"
        );
    }
}
