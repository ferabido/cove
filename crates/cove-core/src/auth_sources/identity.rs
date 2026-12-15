//! External identities: finding or creating the account of a person a source authenticated, linking and
//! unlinking, group and administrator synchronisation, avatars. Shared by every kind: a kind only produces an
//! [`ExternalProfile`].

use cove_store::auth_sources::{self as store, IdentityRow, SourceRow};
use cove_store::ids::UserId;
use cove_store::users as users_store;
use serde::Serialize;

use super::config::{SignInPolicy, SourceKind};
use super::{kind_of, load_config};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::orgs::OrgRef;
use crate::security_log::{NewEntry, kinds};
use crate::teams::{self, TeamMemberInput, TeamRef};
use crate::users::{self, UserRef, UserState};

/// What a source tells about a person who authenticated.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExternalProfile {
    /// The source's stable identifier of the person (OpenID Connect `sub`, GitHub's user id, LDAP's entry id).
    pub subject: String,
    /// The login name the source knows (becomes the account name of a new account, made valid).
    pub username: Option<String>,
    /// The e-mail address.
    pub email: Option<String>,
    /// Whether the source says the address is verified; `None` when it does not say.
    pub email_verified: Option<bool>,
    /// The full name.
    pub display_name: Option<String>,
    /// A URL of a picture.
    pub picture: Option<String>,
    /// The groups the person is in at the source.
    pub groups: Vec<String>,
    /// Whether the source says the person is a site administrator (LDAP: the admin filter). `None`: it does
    /// not say, the flag is left alone (the policy's `admin_group` still applies).
    pub is_admin: Option<bool>,
    /// The picture itself, when the source delivers the bytes (LDAP `jpegPhoto`); used with `sync_avatar`.
    pub avatar: Option<Vec<u8>>,
    /// The person's SSH public keys at the source, one per line. `None`: the source does not manage keys.
    /// `Some`: the keys that came from the source are made to match (others are never touched).
    pub ssh_keys: Option<Vec<String>>,
}

/// How an external sign-in ended for the account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Resolved {
    pub user: UserId,
    pub created: bool,
}

/// An account's identity at a source, as shown to the user and administrators.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Identity {
    /// The id.
    pub id: i64,
    /// The source.
    pub source_id: i64,
    /// The source's name.
    pub source_name: String,
    /// The source's kind.
    pub kind: SourceKind,
    /// The account.
    pub user: UserId,
    /// The login name the source reported at the last sign-in.
    pub login_name: String,
    /// The e-mail address the source reported.
    pub email: String,
    /// When the account was linked.
    pub created_at: cove_store::Timestamp,
    /// The last sign-in through it.
    pub last_sign_in_at: Option<cove_store::Timestamp>,
}

async fn identity_view(ctx: &Ctx, row: IdentityRow) -> Result<Identity, Error> {
    let source = store::get_source(ctx.store().reader(), row.source_id)
        .await?
        .ok_or(Error::Internal)?;
    Ok(Identity {
        kind: kind_of(&source)?,
        source_name: source.name,
        id: row.id,
        source_id: row.source_id,
        user: row.user_id,
        login_name: row.login_name,
        email: row.email,
        created_at: row.created_at,
        last_sign_in_at: row.last_sign_in_at,
    })
}

/// The identities of the acting user.
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub async fn list_my_identities(ctx: &Ctx, actor: &Actor) -> Result<Vec<Identity>, Error> {
    let user = actor.user_id().ok_or(match actor {
        Actor::Anonymous => Error::Unauthenticated,
        _ => Error::Forbidden,
    })?;
    list_for(ctx, user).await
}

/// The identities of a user: the user themself, administrators and `System`.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn list_identities(ctx: &Ctx, actor: &Actor, user: UserRef) -> Result<Vec<Identity>, Error> {
    let id = users::get_user(ctx, &Actor::System, user).await?.id;
    users::policy::update(actor, id)?;
    list_for(ctx, id).await
}

async fn list_for(ctx: &Ctx, user: UserId) -> Result<Vec<Identity>, Error> {
    let rows = store::list_identities(ctx.store().reader(), user).await?;
    let mut identities = Vec::with_capacity(rows.len());
    for row in rows {
        identities.push(identity_view(ctx, row).await?);
    }
    Ok(identities)
}

/// Removes the link between an account and a source. The account's owner, administrators and `System`.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Conflict` with [`codes::LAST_SIGN_IN_METHOD`] when
/// the account would have no way left to sign in: no usable password (none set, or local passwords are
/// off and the user is no administrator), no passkey and no other identity.
pub async fn unlink_identity(ctx: &Ctx, actor: &Actor, identity: i64) -> Result<(), Error> {
    let mut uow = ctx.write(actor).await?;
    let row = store::get_identity(uow.tx(), identity)
        .await?
        .ok_or(Error::NotFound)?;
    if users::policy::update(actor, row.user_id).is_err() {
        // Somebody else's link is not to be seen.
        return Err(Error::NotFound);
    }
    let (has_password, passkeys) = store::sign_in_methods(uow.tx(), row.user_id).await?;
    let user = users_store::get(uow.tx(), row.user_id)
        .await?
        .ok_or(Error::NotFound)?;
    let password_usable = has_password && (!ctx.instance().local_passwords_disabled || user.is_admin);
    let others = store::list_identities(uow.tx(), row.user_id).await?.len() > 1;
    if !(password_usable || passkeys > 0 || others) {
        return Err(Error::conflict(codes::LAST_SIGN_IN_METHOD));
    }
    store::delete_identity(uow.tx(), row.id).await?;
    uow.audit(
        NewEntry::new(kinds::IDENTITY_UNLINKED)
            .subject(row.user_id)
            .detail("source", row.source_id),
    );
    uow.commit().await?;
    Ok(())
}

// ---- Account names -------------------------------------------------------------------------------------

/// Candidate account names from what the source reported: the sanitised login name, else the part of the
/// address before `@`, each followed by `-2`..`-9` variants (`user` only when nothing else is usable). Only characters the name rules allow are kept.
pub(crate) fn name_candidates(profile: &ExternalProfile) -> Vec<String> {
    let max = users::NAME_MAX_LEN - 3;
    let sanitize = |text: &str| -> String {
        let mut out: String = text
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        out = out.trim_matches(|c| !char::is_ascii_alphanumeric(&c)).to_owned();
        out.truncate(max);
        out.trim_matches(|c: char| !c.is_ascii_alphanumeric()).to_owned()
    };
    let mut bases: Vec<String> = Vec::new();
    for source in [
        profile.username.as_deref(),
        profile.email.as_deref().and_then(|e| e.split('@').next()),
    ]
    .into_iter()
    .flatten()
    {
        let base = sanitize(source);
        if !base.is_empty() && !bases.contains(&base) {
            bases.push(base);
        }
    }
    if bases.is_empty() {
        // Nothing usable was reported: the numbered variants of a plain word keep the names apart.
        bases.push("user".to_owned());
    }
    let mut candidates = Vec::new();
    for base in &bases {
        candidates.push(base.clone());
    }
    for base in bases.iter().take(2) {
        for n in 2..=9 {
            candidates.push(format!("{base}-{n}"));
        }
    }
    candidates
}

// ---- The shared sign-in ----------------------------------------------------------------------------------

/// Turns what a source said about a person into an account: the linked one, or a new one as far as the
/// registration policy allows. Synchronises groups and the administrator flag, and the avatar.
///
/// Errors: `Forbidden` (the account is disabled), `Conflict` with [`codes::GROUP_REQUIRED`],
/// [`codes::AWAITING_APPROVAL`], [`codes::REGISTRATION_NOT_ALLOWED`], [`codes::EMAIL_NOT_VERIFIED`],
/// [`codes::EMAIL_TAKEN`].
pub(crate) async fn finish_sign_in(
    ctx: &Ctx,
    source: &SourceRow,
    policy: &SignInPolicy,
    profile: ExternalProfile,
) -> Result<Resolved, Error> {
    if let Some(group) = policy.required_group.as_deref().filter(|g| !g.is_empty())
        && !profile.groups.iter().any(|g| g == group)
    {
        return Err(Error::conflict(codes::GROUP_REQUIRED));
    }
    let login_name = profile.username.clone().unwrap_or_default();
    let email = profile.email.clone().unwrap_or_default();

    let resolved = match store::find_identity(ctx.store().reader(), source.id, &profile.subject).await? {
        Some(identity) => {
            let user = users_store::get(ctx.store().reader(), identity.user_id)
                .await?
                .ok_or(Error::Internal)?;
            if UserState::from_db(&user.state)? == UserState::Disabled {
                let pending = cove_store::registration::is_pending(ctx.store().reader(), user.id).await?;
                return Err(if pending {
                    Error::conflict(codes::AWAITING_APPROVAL)
                } else {
                    Error::Forbidden
                });
            }
            let mut uow = ctx.write(&Actor::System).await?;
            let now = uow.now();
            store::touch_identity(uow.tx(), identity.id, &login_name, &email, now).await?;
            uow.commit().await?;
            Resolved {
                user: user.id,
                created: false,
            }
        }
        None => register(ctx, source, policy, &profile).await?,
    };

    sync_account(ctx, resolved.user, source.id, policy, &profile).await;
    Ok(resolved)
}

async fn register(
    ctx: &Ctx,
    source: &SourceRow,
    policy: &SignInPolicy,
    profile: &ExternalProfile,
) -> Result<Resolved, Error> {
    let (registration, domains) = users::external_registration_rules(ctx).await?;
    if !policy.auto_register || registration == users::RegistrationPolicy::Closed {
        return Err(Error::conflict(codes::REGISTRATION_NOT_ALLOWED));
    }
    let email = profile
        .email
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .ok_or(Error::conflict(codes::EMAIL_NOT_VERIFIED))?;
    if policy.require_verified_email && profile.email_verified != Some(true) {
        return Err(Error::conflict(codes::EMAIL_NOT_VERIFIED));
    }
    if !users::email_domain_allowed(&domains, email) {
        return Err(Error::conflict(codes::REGISTRATION_NOT_ALLOWED));
    }
    let pending = registration == users::RegistrationPolicy::Approval;
    let candidates = name_candidates(profile);
    let display_name = profile.display_name.as_deref().unwrap_or("").trim();
    let display_name: String = display_name.chars().take(users::DISPLAY_NAME_MAX_LEN).collect();

    let mut uow = ctx.write(&Actor::System).await?;
    let row = users::create_external_account(
        ctx,
        &mut uow,
        &candidates,
        email,
        &display_name,
        pending,
        profile.email_verified == Some(true),
    )
    .await?;
    let now = uow.now();
    store::insert_identity(
        uow.tx(),
        source.id,
        &profile.subject,
        row.id,
        profile.username.as_deref().unwrap_or(""),
        email,
        now,
    )
    .await?;
    uow.audit(
        NewEntry::new(kinds::EXTERNAL_REGISTERED)
            .subject(row.id)
            .detail("source", source.id)
            .detail("pending", pending),
    );
    uow.commit().await?;
    if pending {
        return Err(Error::conflict(codes::AWAITING_APPROVAL));
    }
    Ok(Resolved {
        user: row.id,
        created: true,
    })
}

/// Links an account to the person a source authenticated (the user is signed in and asked for it).
///
/// Errors: `Conflict` with [`codes::IDENTITY_TAKEN`] (the person is linked to another account),
/// [`codes::IDENTITY_EXISTS`] (this account has an identity at the source already).
pub(crate) async fn link(
    ctx: &Ctx,
    source: &SourceRow,
    user: UserId,
    profile: &ExternalProfile,
) -> Result<(), Error> {
    let mut uow = ctx.write(&Actor::System).await?;
    let now = uow.now();
    let login_name = profile.username.clone().unwrap_or_default();
    let email = profile.email.clone().unwrap_or_default();
    if let Some(existing) = store::find_identity(uow.tx(), source.id, &profile.subject).await? {
        if existing.user_id != user {
            return Err(Error::conflict(codes::IDENTITY_TAKEN));
        }
        store::touch_identity(uow.tx(), existing.id, &login_name, &email, now).await?;
        uow.commit().await?;
        return Ok(());
    }
    if store::identity_of_user(uow.tx(), source.id, user)
        .await?
        .is_some()
    {
        return Err(Error::conflict(codes::IDENTITY_EXISTS));
    }
    store::insert_identity(
        uow.tx(),
        source.id,
        &profile.subject,
        user,
        &login_name,
        &email,
        now,
    )
    .await?;
    uow.audit(
        NewEntry::new(kinds::IDENTITY_LINKED)
            .subject(user)
            .detail("source", source.id),
    );
    uow.commit().await?;
    Ok(())
}

// ---- Synchronisation -------------------------------------------------------------------------------------

/// Groups, the administrator flag and the avatar. Failures are logged and never stop the sign-in: a
/// team that was deleted or an organization that does not exist must not lock people out.
pub(crate) async fn sync_account(
    ctx: &Ctx,
    user: UserId,
    source: i64,
    policy: &SignInPolicy,
    profile: &ExternalProfile,
) {
    let system = Actor::System;
    let admin_wanted = match policy.admin_group.as_deref().filter(|g| !g.is_empty()) {
        Some(group) => Some(profile.groups.iter().any(|g| g == group)),
        None => profile.is_admin,
    };
    if let Some(wanted) = admin_wanted
        && let Ok(Some(current)) = users_store::get(ctx.store().reader(), user).await
        && current.is_admin != wanted
    {
        let mut change = users::UpdateUser::of(user);
        change.is_admin = Some(wanted);
        if let Err(error) = users::update_user(ctx, &system, change).await {
            tracing::warn!(%error, %user, "the administrator flag could not follow the source");
        }
    }
    for mapping in &policy.group_mappings {
        let member = profile.groups.iter().any(|g| g == &mapping.group);
        let input = TeamMemberInput {
            team: TeamRef::Name {
                org: OrgRef::Name(mapping.organization.clone()),
                name: mapping.team.clone(),
            },
            user: UserRef::Id(user),
        };
        let result = if member {
            teams::add_team_member(ctx, &system, input).await.map(|_| ())
        } else {
            teams::remove_team_member(ctx, &system, input).await
        };
        match result {
            Ok(()) => {}
            Err(Error::Conflict { code })
                if code == codes::TEAM_MEMBER_EXISTS || code == codes::NOT_TEAM_MEMBER => {}
            Err(error) => {
                tracing::warn!(%error, %user, group = %mapping.group, "a group mapping could not be applied");
            }
        }
    }
    if policy.sync_avatar {
        if let Some(bytes) = profile.avatar.as_ref().filter(|b| !b.is_empty()) {
            if let Err(error) = users::set_avatar(ctx, &system, UserRef::Id(user), bytes.clone()).await {
                tracing::info!(%error, "the avatar of the source could not be used");
            }
        } else if let Some(url) = profile.picture.as_deref() {
            super::oidc::sync_avatar(ctx, user, url).await;
        }
    }
    if let Some(keys) = profile.ssh_keys.as_deref() {
        sync_ssh_keys(ctx, user, source, keys).await;
    }
}

/// Makes the keys of `user` that came from `source` match `wanted` (public key lines): missing ones are
/// added, the ones the source no longer lists are removed. Keys without a source are never touched; a key
/// somebody else has already (or the person added themselves) is skipped.
async fn sync_ssh_keys(ctx: &Ctx, user: UserId, source: i64, wanted: &[String]) {
    use crate::ssh_keys::{self, AddSshKey};
    let system = Actor::System;
    let existing =
        match cove_store::ssh_keys::list_of_user_and_source(ctx.store().reader(), user, source).await {
            Ok(existing) => existing,
            Err(error) => {
                tracing::warn!(%error, %user, "the keys from the source could not be read");
                return;
            }
        };
    let mut wanted_prints = Vec::new();
    for line in wanted {
        if let Some(print) = ssh_keys::fingerprint_of_line(line) {
            wanted_prints.push((print, line));
        }
    }
    for (id, print, _) in &existing {
        if !wanted_prints.iter().any(|(p, _)| p == print)
            && let Err(error) = ssh_keys::delete_key(ctx, &system, *id).await
        {
            tracing::warn!(%error, %user, "a key from the source could not be removed");
        }
    }
    for (print, line) in wanted_prints {
        if existing.iter().any(|(_, p, _)| *p == print) {
            continue;
        }
        let input = AddSshKey {
            user: Some(UserRef::Id(user)),
            title: None,
            key: line.clone(),
        };
        match ssh_keys::add_key_from(ctx, &system, input, Some(source)).await {
            Ok(_) => {}
            Err(Error::Conflict { .. }) => {
                tracing::debug!(%user, "a key from the source is on the instance already");
            }
            Err(error) => tracing::warn!(%error, %user, "a key from the source could not be added"),
        }
    }
}

/// The settings' policy of a source (a kind without one signs people in without registration).
pub(crate) async fn policy_of(ctx: &Ctx, row: &SourceRow) -> Result<SignInPolicy, Error> {
    Ok(load_config(ctx, row)
        .await?
        .sign_in_policy()
        .cloned()
        .unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(username: Option<&str>, email: Option<&str>) -> ExternalProfile {
        ExternalProfile {
            subject: "1".into(),
            username: username.map(str::to_owned),
            email: email.map(str::to_owned),
            ..Default::default()
        }
    }

    #[test]
    fn names_are_made_valid() {
        let names = name_candidates(&profile(Some("Jane Doe!"), Some("jd@example.com")));
        assert_eq!(names[0], "Jane-Doe");
        assert!(names.contains(&"jd".to_owned()));
        assert!(names.contains(&"Jane-Doe-2".to_owned()));
        let names = name_candidates(&profile(None, Some("a.b@example.com")));
        assert_eq!(names[0], "a.b");
        let names = name_candidates(&profile(Some("---"), None));
        assert_eq!(names[0], "user");
        assert!(names.iter().all(|n| crate::users::NAME_MAX_LEN >= n.len()));
    }
}
