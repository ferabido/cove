//! The services behind the admin, organization and user operations of the remaining Gitea API surface
//! (E09.16): blocks, badges, renaming and deleting users, the administrators' e-mail list, team search,
//! organization avatars, the markup and catalog services and the hooks of a user.

use super::repos::{Fixture, user};
use crate::catalog;
use crate::follows;
use crate::hooks::{self, CreateHook, HookTarget};
use crate::mail::accounts;
use crate::markup::{self, MarkupMode, RenderMarkup};
use crate::orgs::{self, CreateOrganization, OrgRef};
use crate::repos::Visibility;
use crate::teams::{self, CreateTeam, Role};
use crate::users::{self, BlockOwner, UserRef};
use crate::{Actor, Error, PageRequest, codes};

fn org(name: &str) -> CreateOrganization {
    CreateOrganization {
        owner: None,
        name: name.to_owned(),
        display_name: None,
        description: None,
        website: None,
        visibility: Default::default(),
    }
}

#[tokio::test]
async fn blocking_ends_and_refuses_follows_and_is_private() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    follows::follow_user(f.ctx(), &bob, "alice".into()).await.unwrap();
    follows::follow_user(f.ctx(), &alice, "bob".into()).await.unwrap();

    users::block_user(f.ctx(), &alice, BlockOwner::Me, "bob".into(), Some("noisy"))
        .await
        .unwrap();
    assert!(
        users::is_blocking(f.ctx(), &alice, BlockOwner::Me, "bob".into())
            .await
            .unwrap()
    );
    // Both follows ended, and bob cannot follow again.
    assert!(
        !follows::get_follow_state(f.ctx(), &bob, "alice".into())
            .await
            .unwrap()
            .followed_by_actor
    );
    assert!(
        !follows::get_follow_state(f.ctx(), &alice, "bob".into())
            .await
            .unwrap()
            .followed_by_actor
    );
    assert_eq!(
        follows::follow_user(f.ctx(), &bob, "alice".into()).await,
        Err(Error::Forbidden)
    );
    let listed = users::list_blocked_users(f.ctx(), &alice, BlockOwner::Me, PageRequest::first())
        .await
        .unwrap();
    assert_eq!(listed.items.len(), 1);
    assert_eq!(listed.items[0].name, "bob");
    assert_eq!(listed.items[0].note, "noisy");
    // Nobody blocks themself; anonymous actors have no list.
    assert_eq!(
        users::block_user(f.ctx(), &alice, BlockOwner::Me, "alice".into(), None).await,
        Err(Error::invalid("user", codes::INVALID))
    );
    assert_eq!(
        users::list_blocked_users(f.ctx(), &Actor::Anonymous, BlockOwner::Me, PageRequest::first())
            .await
            .map(|_| ()),
        Err(Error::Unauthenticated)
    );
    users::unblock_user(f.ctx(), &alice, BlockOwner::Me, "bob".into())
        .await
        .unwrap();
    follows::follow_user(f.ctx(), &bob, "alice".into()).await.unwrap();
}

#[tokio::test]
async fn an_organization_is_blocked_by_its_owners_only() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    orgs::create_organization(f.ctx(), &alice, org("acme"))
        .await
        .unwrap();
    let owner = BlockOwner::Organization(OrgRef::Name("acme".into()));
    users::block_user(f.ctx(), &alice, owner.clone(), "bob".into(), None)
        .await
        .unwrap();
    assert!(
        users::is_blocking(f.ctx(), &alice, owner.clone(), "bob".into())
            .await
            .unwrap()
    );
    // A public organization is seen by bob, but its block list is the owners' business.
    assert_eq!(
        users::list_blocked_users(f.ctx(), &bob, owner.clone(), PageRequest::first())
            .await
            .map(|_| ()),
        Err(Error::Forbidden)
    );
    assert_eq!(
        users::unblock_user(f.ctx(), &bob, owner.clone(), "bob".into()).await,
        Err(Error::Forbidden)
    );
    users::unblock_user(f.ctx(), &alice, owner.clone(), "bob".into())
        .await
        .unwrap();
    assert!(
        !users::is_blocking(f.ctx(), &alice, owner, "bob".into())
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn badges_are_awarded_by_administrators() {
    let f = Fixture::new().await;
    let root = user(f.admin, true);
    let alice = user(f.alice, false);
    let slugs = vec!["early-adopter".to_owned(), "tester".to_owned()];
    assert_eq!(
        users::add_badges(f.ctx(), &alice, "alice".into(), &slugs).await,
        Err(Error::Forbidden)
    );
    users::add_badges(f.ctx(), &root, "alice".into(), &slugs)
        .await
        .unwrap();
    // Awarding twice changes nothing.
    users::add_badges(f.ctx(), &root, "alice".into(), &slugs[..1])
        .await
        .unwrap();
    let have = users::list_badges(f.ctx(), &alice, "alice".into()).await.unwrap();
    assert_eq!(
        have.iter().map(|b| b.slug.as_str()).collect::<Vec<_>>(),
        ["early-adopter", "tester"]
    );
    assert!(matches!(
        users::add_badges(f.ctx(), &root, "alice".into(), &["Not Valid".to_owned()]).await,
        Err(Error::Invalid { .. })
    ));
    users::remove_badges(f.ctx(), &root, "alice".into(), &slugs[..1])
        .await
        .unwrap();
    assert_eq!(
        users::list_badges(f.ctx(), &alice, "alice".into())
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        users::list_badges(f.ctx(), &alice, "nobody".into()).await,
        Err(Error::NotFound)
    );
}

#[tokio::test]
async fn a_renamed_user_keeps_the_old_name_as_a_redirect() {
    let f = Fixture::new().await;
    let root = user(f.admin, true);
    let alice = user(f.alice, false);
    assert_eq!(
        users::rename_user(f.ctx(), &alice, "alice".into(), "alicia").await,
        Err(Error::Forbidden)
    );
    users::rename_user(f.ctx(), &root, "alice".into(), "alicia")
        .await
        .unwrap();
    assert_eq!(
        users::get_user(f.ctx(), &root, UserRef::Id(f.alice))
            .await
            .unwrap()
            .name,
        "alicia"
    );
    assert_eq!(
        users::rename_user(f.ctx(), &root, "alicia".into(), "bob").await,
        Err(Error::conflict(codes::NAME_TAKEN))
    );
    assert!(matches!(
        users::rename_user(f.ctx(), &root, "alicia".into(), "no spaces").await,
        Err(Error::Invalid { .. })
    ));
    // A new account may take the old name back (the redirect gives way, as Gitea does).
    let again = users::CreateUser {
        name: "alice".into(),
        email: "other@example.com".into(),
        ..Default::default()
    };
    assert!(users::create_user(f.ctx(), &Actor::System, again).await.is_ok());
}

#[tokio::test]
async fn deleting_a_user_at_once_needs_the_purge_for_repositories() {
    let f = Fixture::new().await;
    let root = user(f.admin, true);
    f.create(f.alice, "mine", Visibility::Public).await;
    assert_eq!(
        users::delete_user(f.ctx(), &user(f.bob, false), "alice".into(), false).await,
        Err(Error::Forbidden)
    );
    assert_eq!(
        users::delete_user(f.ctx(), &root, "alice".into(), false).await,
        Err(Error::conflict(codes::OWNS_REPOSITORIES))
    );
    users::delete_user(f.ctx(), &root, "alice".into(), true)
        .await
        .unwrap();
    assert_eq!(
        users::get_user(f.ctx(), &root, "alice".into()).await,
        Err(Error::NotFound)
    );
    // The last administrator stays.
    assert_eq!(
        users::delete_user(f.ctx(), &root, "root".into(), false).await,
        Err(Error::conflict(codes::LAST_ADMIN))
    );
}

#[tokio::test]
async fn administrators_list_and_search_every_address() {
    let f = Fixture::new().await;
    let root = user(f.admin, true);
    assert_eq!(
        accounts::list_all_email_addresses(f.ctx(), &user(f.alice, false), None, PageRequest::first())
            .await
            .map(|_| ()),
        Err(Error::Forbidden)
    );
    let all = accounts::list_all_email_addresses(f.ctx(), &root, None, PageRequest::first())
        .await
        .unwrap();
    assert_eq!(all.items.len(), 3);
    let found = accounts::list_all_email_addresses(f.ctx(), &root, Some("BOB"), PageRequest::first())
        .await
        .unwrap();
    assert_eq!(found.items.len(), 1);
    assert_eq!(found.items[0].user_name, "bob");
    let none = accounts::list_all_email_addresses(f.ctx(), &root, Some("100%"), PageRequest::first())
        .await
        .unwrap();
    assert!(none.items.is_empty());
    let second = accounts::list_all_email_addresses(f.ctx(), &root, None, PageRequest::first().with_limit(2))
        .await
        .unwrap();
    assert_eq!(second.items.len(), 2);
    assert!(second.next_cursor.is_some());
}

#[tokio::test]
async fn teams_are_searched_and_listed_for_their_members() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    orgs::create_organization(f.ctx(), &alice, org("acme"))
        .await
        .unwrap();
    let mut devs = CreateTeam::new("acme", "Developers", Role::Write);
    devs.description = Some("Write code".into());
    teams::create_team(f.ctx(), &alice, devs).await.unwrap();
    teams::create_team(f.ctx(), &alice, CreateTeam::new("acme", "Docs", Role::Read))
        .await
        .unwrap();
    let by_name = teams::search_teams(f.ctx(), &alice, "acme".into(), "dev", false, PageRequest::first())
        .await
        .unwrap();
    assert_eq!(by_name.items.len(), 1);
    let by_text = teams::search_teams(
        f.ctx(),
        &alice,
        "acme".into(),
        "code",
        false,
        PageRequest::first(),
    )
    .await
    .unwrap();
    assert!(by_text.items.is_empty());
    let with_text = teams::search_teams(f.ctx(), &alice, "acme".into(), "code", true, PageRequest::first())
        .await
        .unwrap();
    assert_eq!(with_text.items[0].name, "Developers");
    // alice is in the owners team only until she joins the others.
    let mine = teams::list_my_teams(f.ctx(), &alice, PageRequest::first())
        .await
        .unwrap();
    assert_eq!(
        mine.items.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
        ["Owners"]
    );
    assert!(
        teams::list_my_teams(f.ctx(), &bob, PageRequest::first())
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert_eq!(
        teams::list_my_teams(f.ctx(), &Actor::Anonymous, PageRequest::first())
            .await
            .map(|_| ()),
        Err(Error::Unauthenticated)
    );
}

#[tokio::test]
async fn an_organization_avatar_is_set_by_its_owners_and_public() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    orgs::create_organization(f.ctx(), &alice, org("acme"))
        .await
        .unwrap();
    let mut png = Vec::new();
    image::DynamicImage::new_rgb8(8, 8)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    assert_eq!(
        users::set_organization_avatar(f.ctx(), &bob, "acme".into(), png.clone())
            .await
            .map(|_| ()),
        Err(Error::Forbidden)
    );
    users::set_organization_avatar(f.ctx(), &alice, "acme".into(), png)
        .await
        .unwrap();
    assert!(
        users::avatar(f.ctx(), &Actor::Anonymous, "acme".into())
            .await
            .unwrap()
            .is_some()
    );
    users::remove_organization_avatar(f.ctx(), &alice, "acme".into())
        .await
        .unwrap();
    assert!(
        users::avatar(f.ctx(), &Actor::Anonymous, "acme".into())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_user_has_hooks_of_their_own() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let hook = |url: &str| CreateHook {
        target: HookTarget::User,
        name: None,
        url: url.to_owned(),
        content_type: None,
        secret: None,
        authorization_header: None,
        events: vec!["push".into()],
        branch_filter: None,
        active: None,
        format: None,
    };
    let made = hooks::create_hook(f.ctx(), &alice, hook("https://example.org/hook"))
        .await
        .unwrap();
    let listed = hooks::list_hooks(f.ctx(), &alice, HookTarget::User, PageRequest::first())
        .await
        .unwrap();
    assert_eq!(listed.items.len(), 1);
    // Another user sees none of them.
    let bobs = hooks::list_hooks(
        f.ctx(),
        &user(f.bob, false),
        HookTarget::User,
        PageRequest::first(),
    )
    .await
    .unwrap();
    assert!(bobs.items.is_empty());
    assert_eq!(
        hooks::get_hook(f.ctx(), &user(f.bob, false), HookTarget::User, made.id)
            .await
            .map(|_| ()),
        Err(Error::NotFound)
    );
    hooks::delete_hook(f.ctx(), &alice, HookTarget::User, made.id)
        .await
        .unwrap();
    assert_eq!(
        hooks::list_hooks(f.ctx(), &Actor::Anonymous, HookTarget::User, PageRequest::first())
            .await
            .map(|_| ()),
        Err(Error::Unauthenticated)
    );
}

#[tokio::test]
async fn markup_is_rendered_sanitized_and_resolved_against_a_visible_repository() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let plain = markup::render_markup(
        f.ctx(),
        &Actor::Anonymous,
        RenderMarkup {
            text: "# Hi\n\n<script>alert(1)</script>".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(plain.contains("<h1"), "{plain}");
    assert!(!plain.contains("<script"), "{plain}");

    f.create(f.alice, "private", Visibility::Private).await;
    let relative = |context: &str| RenderMarkup {
        text: "[doc](docs/a.md)".into(),
        mode: MarkupMode::File,
        context: context.into(),
        file_path: "README.md".into(),
        wiki: false,
    };
    let html = markup::render_markup(f.ctx(), &alice, relative("alice/private"))
        .await
        .unwrap();
    assert!(html.contains("/alice/private/blob/"), "{html}");
    // A private repository is not found by others, and a malformed context is invalid.
    assert_eq!(
        markup::render_markup(f.ctx(), &user(f.bob, false), relative("alice/private")).await,
        Err(Error::NotFound)
    );
    assert!(matches!(
        markup::render_markup(f.ctx(), &alice, relative("no-slash")).await,
        Err(Error::Invalid { .. })
    ));
    let source = markup::render_markup(
        f.ctx(),
        &alice,
        RenderMarkup {
            text: "a < b".into(),
            mode: MarkupMode::File,
            file_path: "main.rs".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(source, "<pre>a &lt; b</pre>");
}

#[tokio::test]
async fn catalogs_list_what_the_repository_creation_knows() {
    let f = Fixture::new().await;
    assert!(catalog::gitignore_template_names().contains(&"Rust"));
    assert!(catalog::gitignore_template("rust").unwrap().1.contains("target"));
    assert!(catalog::license_template("MIT").is_some());
    assert!(
        catalog::label_template("Default")
            .unwrap()
            .iter()
            .any(|l| l.name == "Kind/Bug")
    );
    let info = catalog::node_info(f.ctx()).await.unwrap();
    assert_eq!(info.users, 3);
    assert!(!info.open_registrations);
}
