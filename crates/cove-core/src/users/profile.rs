//! Profiles, preferences and avatars (E04.7).
//!
//! The profile (biography, website, avatar) is public like the rest of an account's profile; the
//! preferences (language, theme) belong to the user and their administrators. The display name stays in
//! [`update_user`](super::update_user). A user who never saved anything has the defaults.
//!
//! An avatar upload is decoded (PNG, JPEG, GIF or WebP), cropped to a square, scaled to [`AVATAR_PIXELS`]
//! and re-encoded as PNG with a pure-Rust encoder. Nothing of the upload but its pixels survives, so EXIF,
//! XMP, ICC profiles, comments and trailing data are gone. The upload itself is never stored.

use std::io::Cursor;

use cove_store::Timestamp;
use cove_store::ids::UserId;
use cove_store::profiles::{self as store, AvatarRow, ProfileRow};
use serde::{Deserialize, Serialize};

use super::{UserRef, load, policy};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};

/// The longest biography, in characters.
pub const BIOGRAPHY_MAX_LEN: usize = 1000;
/// The longest website address, in bytes.
pub const WEBSITE_MAX_LEN: usize = 255;
/// The side of the stored avatar, in pixels.
pub const AVATAR_PIXELS: u32 = 256;
/// The largest avatar upload, in bytes.
pub const AVATAR_MAX_UPLOAD_BYTES: usize = 1024 * 1024;
/// The largest side of an uploaded picture, in pixels (a guard against decompression bombs).
const AVATAR_MAX_SIDE: u32 = 8192;
pub(crate) const AVATAR_CONTENT_TYPE: &str = "image/png";
/// The longest language tag.
const LANGUAGE_MAX_LEN: usize = 16;

/// The colour theme of the web UI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    /// Follow the system.
    #[default]
    System,
    /// Always light.
    Light,
    /// Always dark.
    Dark,
}

impl Theme {
    /// The stored and displayed form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    /// The theme of its stored form.
    pub fn parse(text: &str) -> Option<Theme> {
        match text {
            "system" => Some(Self::System),
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }
}

/// The public profile of a user.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Profile {
    /// The biography; empty when not given.
    pub biography: String,
    /// The website; empty when not given.
    pub website: String,
    /// When the avatar was uploaded; `None`: the identicon.
    pub avatar_version: Option<Timestamp>,
}

/// A user's preferences.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Preferences {
    /// The language tag (`en`, `de`); `None`: follow the browser.
    pub language: Option<String>,
    /// The colour theme.
    pub theme: Theme,
    /// The form of German (`formal`: Sie, `informal`: du); `None`: the instance's default
    /// (`ui.german_address`). Only German texts are affected.
    pub german_address: Option<String>,
}

/// Input of [`update_profile`]: fields left `None` stay as they are.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct UpdateProfile {
    /// Whose profile.
    pub user: UserRef,
    /// The biography, at most [`BIOGRAPHY_MAX_LEN`] characters (empty removes it).
    #[serde(default)]
    pub biography: Option<String>,
    /// The website: an `http` or `https` address of at most [`WEBSITE_MAX_LEN`] bytes (empty removes it).
    #[serde(default)]
    pub website: Option<String>,
}

/// Input of [`update_preferences`]: fields left `None` stay as they are.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct UpdatePreferences {
    /// Whose preferences.
    pub user: UserRef,
    /// A language tag of lowercase letters (`en`, `de`, `pt-br`); empty follows the browser.
    #[serde(default)]
    pub language: Option<String>,
    /// The theme.
    #[serde(default)]
    pub theme: Option<Theme>,
    /// The form of German: a form the German catalogues have (`formal`, `informal`); empty follows the
    /// instance's default.
    #[serde(default)]
    pub german_address: Option<String>,
}

/// An avatar picture.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Avatar {
    /// The media type of `data` (always `image/png`).
    pub content_type: String,
    /// The picture.
    pub data: Vec<u8>,
    /// When it was uploaded.
    pub updated_at: Timestamp,
}

/// A profile row with the defaults of a user who never saved one, and the parsed theme.
struct Stored {
    biography: String,
    website: String,
    language: Option<String>,
    theme: Theme,
    german_address: Option<String>,
}

fn profile_from(row: Option<ProfileRow>) -> Stored {
    match row {
        Some(row) => Stored {
            biography: row.biography,
            website: row.website,
            language: Some(row.language).filter(|l| !l.is_empty()),
            theme: Theme::parse(&row.theme).unwrap_or_default(),
            german_address: Some(row.german_address).filter(|l| !l.is_empty()),
        },
        None => Stored {
            biography: String::new(),
            website: String::new(),
            language: None,
            theme: Theme::System,
            german_address: None,
        },
    }
}

impl Stored {
    fn row(self, now: Timestamp) -> ProfileRow {
        ProfileRow {
            biography: self.biography,
            website: self.website,
            language: self.language.unwrap_or_default(),
            theme: self.theme.as_str().to_owned(),
            german_address: self.german_address.unwrap_or_default(),
            updated_at: now,
        }
    }
}

/// A user's public profile.
///
/// Errors: `Forbidden` (a token without `read:user`), `NotFound`.
pub async fn get_profile(ctx: &Ctx, actor: &Actor, user: UserRef) -> Result<Profile, Error> {
    policy::read(actor)?;
    let id = load(ctx, &user).await?.id;
    let reader = ctx.store().reader();
    let stored = profile_from(store::get(reader, id).await?);
    let avatar_version = store::avatar_version(reader, id).await?;
    Ok(Profile {
        biography: stored.biography,
        website: stored.website,
        avatar_version,
    })
}

/// Changes a user's profile. The user themself, administrators and `System`.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Invalid` on `biography` (`too_long`, `invalid`),
/// `website` (`too_long`, `invalid`).
pub async fn update_profile(ctx: &Ctx, actor: &Actor, input: UpdateProfile) -> Result<Profile, Error> {
    policy::signed_in(actor)?;
    let id = load(ctx, &input.user).await?.id;
    policy::update(actor, id)?;
    let biography = input.biography.as_deref().map(|b| b.trim().replace("\r\n", "\n"));
    let website = input.website.as_deref().map(str::trim);
    let mut v = Validation::new();
    if let Some(biography) = &biography {
        v.check("biography", check_biography(biography));
    }
    if let Some(website) = website {
        v.check("website", check_website(website));
    }
    v.finish()?;

    let mut uow = ctx.write(actor).await?;
    let mut stored = profile_from(store::get(uow.tx(), id).await?);
    stored.biography = biography.unwrap_or(stored.biography);
    stored.website = website.map_or(stored.website, str::to_owned);
    let (biography, website) = (stored.biography.clone(), stored.website.clone());
    let now = uow.now();
    store::set(uow.tx(), id, &stored.row(now)).await?;
    let avatar_version = store::avatar_version(uow.tx(), id).await?;
    uow.commit().await?;
    Ok(Profile {
        biography,
        website,
        avatar_version,
    })
}

/// A user's preferences: language and theme. The user themself, administrators and `System`.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn get_preferences(ctx: &Ctx, actor: &Actor, user: UserRef) -> Result<Preferences, Error> {
    policy::signed_in(actor)?;
    let id = match (&user, actor.user_id()) {
        (UserRef::Id(id), _) => *id,
        (UserRef::Name(_), _) => load(ctx, &user).await?.id,
    };
    policy::update(actor, id)?;
    let stored = profile_from(store::get(ctx.store().reader(), id).await?);
    Ok(Preferences {
        language: stored.language,
        theme: stored.theme,
        german_address: stored.german_address,
    })
}

/// Changes a user's preferences. The user themself, administrators and `System`.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Invalid` on `language` (`invalid`), `german_address`
/// (`invalid`: not a form of the German catalogues).
pub async fn update_preferences(
    ctx: &Ctx,
    actor: &Actor,
    input: UpdatePreferences,
) -> Result<Preferences, Error> {
    policy::signed_in(actor)?;
    let id = load(ctx, &input.user).await?.id;
    policy::update(actor, id)?;
    let language = input.language.as_deref().map(str::trim);
    let mut v = Validation::new();
    if let Some(language) = language {
        v.check("language", check_language(language));
    }
    let german_address = input.german_address.as_deref().map(str::trim);
    if let Some(form) = german_address {
        v.check("german_address", check_german_address(form));
    }
    v.finish()?;

    let mut uow = ctx.write(actor).await?;
    let mut stored = profile_from(store::get(uow.tx(), id).await?);
    if let Some(language) = language {
        stored.language = Some(language.to_owned()).filter(|l| !l.is_empty());
    }
    if let Some(theme) = input.theme {
        stored.theme = theme;
    }
    if let Some(form) = german_address {
        stored.german_address = Some(form.to_owned()).filter(|f| !f.is_empty());
    }
    let preferences = Preferences {
        language: stored.language.clone(),
        theme: stored.theme,
        german_address: stored.german_address.clone(),
    };
    let now = uow.now();
    store::set(uow.tx(), id, &stored.row(now)).await?;
    uow.commit().await?;
    Ok(preferences)
}

/// Replaces a user's avatar by the uploaded picture (see the module documentation). The user themself,
/// administrators and `System`.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Invalid` on `avatar` (`required`: empty,
/// `too_long`: more than [`AVATAR_MAX_UPLOAD_BYTES`], `invalid_image`: not a readable picture or larger
/// than 8192 pixels on a side).
pub async fn set_avatar(ctx: &Ctx, actor: &Actor, user: UserRef, upload: Vec<u8>) -> Result<Avatar, Error> {
    policy::signed_in(actor)?;
    let id = load(ctx, &user).await?.id;
    policy::update(actor, id)?;
    store_avatar(ctx, actor, id, upload).await
}

/// Sets the avatar of an organization (E09.16). Its owners, administrators and `System`.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Invalid` on `avatar` as for [`set_avatar`].
pub async fn set_organization_avatar(
    ctx: &Ctx,
    actor: &Actor,
    org: crate::orgs::OrgRef,
    upload: Vec<u8>,
) -> Result<Avatar, Error> {
    let id = crate::orgs::managed_org_id(ctx, actor, &org).await?;
    store_avatar(ctx, actor, id, upload).await
}

/// Removes the avatar of an organization. Its owners, administrators and `System`.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn remove_organization_avatar(
    ctx: &Ctx,
    actor: &Actor,
    org: crate::orgs::OrgRef,
) -> Result<(), Error> {
    let id = crate::orgs::managed_org_id(ctx, actor, &org).await?;
    let mut uow = ctx.write(actor).await?;
    store::delete_avatar(uow.tx(), id).await?;
    uow.commit().await?;
    Ok(())
}

async fn store_avatar(ctx: &Ctx, actor: &Actor, id: UserId, upload: Vec<u8>) -> Result<Avatar, Error> {
    if upload.is_empty() {
        return Err(Error::invalid("avatar", codes::REQUIRED));
    }
    // The instance's upload limit (E14.14) may be lower than the avatar's own.
    let limit = crate::limits::upload_limit_bytes(ctx).map_or(AVATAR_MAX_UPLOAD_BYTES, |bytes| {
        usize::try_from(bytes)
            .unwrap_or(usize::MAX)
            .min(AVATAR_MAX_UPLOAD_BYTES)
    });
    if upload.len() > limit {
        return Err(Error::invalid("avatar", codes::TOO_LONG));
    }
    // Decoding and scaling take a moment of CPU: not on the async threads.
    let data = tokio::task::spawn_blocking(move || reencode(&upload))
        .await
        .map_err(|error| {
            tracing::error!(%error, "the avatar task failed");
            Error::Internal
        })??;

    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    let row = AvatarRow {
        content_type: AVATAR_CONTENT_TYPE.to_owned(),
        data,
        updated_at: now,
    };
    store::set_avatar(uow.tx(), id, &row).await?;
    uow.commit().await?;
    Ok(Avatar {
        content_type: row.content_type,
        data: row.data,
        updated_at: now,
    })
}

/// Removes a user's avatar (the identicon shows again). The user themself, administrators and `System`.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn remove_avatar(ctx: &Ctx, actor: &Actor, user: UserRef) -> Result<(), Error> {
    policy::signed_in(actor)?;
    let id = load(ctx, &user).await?.id;
    policy::update(actor, id)?;
    let mut uow = ctx.write(actor).await?;
    store::delete_avatar(uow.tx(), id).await?;
    uow.commit().await?;
    Ok(())
}

/// A user's avatar; `None` when they have none (show the identicon). Avatars are public.
///
/// Errors: `Forbidden` (a token without `read:user`), `NotFound`.
pub async fn avatar(ctx: &Ctx, actor: &Actor, user: UserRef) -> Result<Option<Avatar>, Error> {
    policy::read(actor)?;
    let id: UserId = match load(ctx, &user).await {
        Ok(row) => row.id,
        // A public organization has an avatar too (E09.16).
        Err(Error::NotFound) => {
            let owner = match &user {
                UserRef::Id(id) => cove_store::users::get_owner(ctx.store().reader(), *id).await?,
                UserRef::Name(name) => {
                    cove_store::users::get_owner_by_lower_name(
                        ctx.store().reader(),
                        &super::rules::lower_name(name),
                    )
                    .await?
                }
            };
            match owner {
                Some(owner) if owner.kind == "organization" && owner.visibility == "public" => owner.id,
                _ => return Err(Error::NotFound),
            }
        }
        Err(other) => return Err(other),
    };
    Ok(store::get_avatar(ctx.store().reader(), id)
        .await?
        .map(|row| Avatar {
            content_type: row.content_type,
            data: row.data,
            updated_at: row.updated_at,
        }))
}

fn check_biography(text: &str) -> Result<(), &'static str> {
    if text.chars().count() > BIOGRAPHY_MAX_LEN {
        return Err(codes::TOO_LONG);
    }
    if text.chars().any(|c| c.is_control() && c != '\n') {
        return Err(codes::INVALID);
    }
    Ok(())
}

fn check_website(text: &str) -> Result<(), &'static str> {
    if text.is_empty() {
        return Ok(());
    }
    if text.len() > WEBSITE_MAX_LEN {
        return Err(codes::TOO_LONG);
    }
    match url::Url::parse(text) {
        Ok(url) if matches!(url.scheme(), "http" | "https") && url.host_str().is_some() => Ok(()),
        _ => Err(codes::INVALID),
    }
}

/// Empty (the instance's default) or a form of address German mails and pages exist in.
fn check_german_address(text: &str) -> Result<(), &'static str> {
    if text.is_empty() || crate::mail::Language::DE.forms().contains(&text) {
        Ok(())
    } else {
        Err(codes::INVALID)
    }
}

fn check_language(text: &str) -> Result<(), &'static str> {
    let ok = text.is_empty()
        || (text.len() <= LANGUAGE_MAX_LEN
            && text.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
            && !text.starts_with('-')
            && !text.ends_with('-'));
    if ok { Ok(()) } else { Err(codes::INVALID) }
}

/// Decodes an upload, crops it to a square, scales it and encodes it as PNG.
pub(crate) fn reencode(upload: &[u8]) -> Result<Vec<u8>, Error> {
    use image::codecs::png::PngEncoder;
    use image::imageops::FilterType;
    use image::{ExtendedColorType, ImageEncoder, ImageReader, Limits};

    let invalid = || Error::invalid("avatar", codes::INVALID_IMAGE);
    let mut reader = ImageReader::new(Cursor::new(upload))
        .with_guessed_format()
        .map_err(|_| invalid())?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(AVATAR_MAX_SIDE);
    limits.max_image_height = Some(AVATAR_MAX_SIDE);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let picture = reader.decode().map_err(|_| invalid())?;
    let scaled = picture
        .resize_to_fill(AVATAR_PIXELS, AVATAR_PIXELS, FilterType::Lanczos3)
        .to_rgba8();
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(
            scaled.as_raw(),
            scaled.width(),
            scaled.height(),
            ExtendedColorType::Rgba8,
        )
        .map_err(|error| {
            tracing::error!(%error, "cannot encode an avatar");
            Error::Internal
        })?;
    Ok(out)
}
