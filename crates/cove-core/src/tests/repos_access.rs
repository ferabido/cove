//! The access check of repositories (E05.3) through the services: private repositories are not found,
//! lists show exactly what may be read, "require sign-in" shuts anonymous actors out, and no service
//! function bypasses the check. The decision table itself is tested in `repos/access.rs`.

use std::collections::BTreeSet;

use super::repos::{Fixture, token, user};
use crate::instance::{self, UpdateInstanceSettings};
use crate::repos::{
    self, ChangeVisibility, RepoAccess, RepoRef, RepositoryQuery, UpdateRepository, Visibility,
};
use crate::{Actor, Error, PageRequest, RepoId};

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
async fn lists_show_exactly_the_repositories_the_actor_may_read() {
    let f = Fixture::new().await;
    let a_pub = f.create(f.alice, "a-pub", Visibility::Public).await;
    let a_priv = f.create(f.alice, "a-priv", Visibility::Private).await;
    let b_pub = f.create(f.bob, "b-pub", Visibility::Public).await;
    let b_priv = f.create(f.bob, "b-priv", Visibility::Private).await;
    let all = [&a_pub, &a_priv, &b_pub, &b_priv];
    let actors = [
        Actor::Anonymous,
        Actor::System,
        user(f.alice, false),
        user(f.bob, false),
        user(f.admin, true),
        token(f.alice, false, "read:repository", None, false),
        token(
            f.alice,
            false,
            "read:repository",
            Some(&[a_priv.id, b_pub.id, b_priv.id]),
            false,
        ),
        token(f.admin, true, "write:repository", None, false),
        token(f.alice, false, "write:issue", None, false),
    ];
    for require_sign_in in [false, true] {
        set_require_sign_in(&f, require_sign_in).await;
        for actor in &actors {
            let mut readable = BTreeSet::new();
            for repo in all {
                if repos::get_repository(f.ctx(), actor, repo.id.into())
                    .await
                    .is_ok()
                {
                    readable.insert(repo.full_name.clone());
                }
            }
            let listed =
                repos::list_repositories(f.ctx(), actor, RepositoryQuery::default(), PageRequest::first())
                    .await
                    .map(|page| {
                        page.items
                            .into_iter()
                            .map(|r| r.full_name)
                            .collect::<BTreeSet<_>>()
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
fn top_level_functions(source: &str) -> Vec<(String, String)> {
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
fn bypassing(source: &str) -> Vec<String> {
    top_level_functions(source)
        .into_iter()
        .filter(|(_, body)| !body.contains("access::"))
        .map(|(name, _)| name)
        .collect()
}

#[test]
fn every_service_function_calls_the_access_check() {
    let sources = [
        include_str!("../repos/mod.rs"),
        include_str!("../repos/settings.rs"),
    ];
    let names: Vec<String> = sources
        .iter()
        .flat_map(|source| top_level_functions(source))
        .map(|(name, _)| name)
        .collect();
    assert_eq!(
        names,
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
        ],
        "a new service function is scanned too; update this list"
    );
    for source in sources {
        assert_eq!(bypassing(source), Vec::<String>::new());
    }

    // The scan catches a planted function that decides nothing.
    let planted = "pub async fn sneaky(ctx: &Ctx) -> Result<(), Error> {\n    store::delete(1).await\n}\n\
                   pub fn fine(actor: &Actor) {\n    access::create(actor, None);\n}\n";
    assert_eq!(bypassing(planted), ["sneaky"]);
}
