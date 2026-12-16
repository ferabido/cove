//! Profiles, preferences and avatars (E04.7).

use std::io::Cursor;

use super::TestCtx;
use crate::users::{self, CreateUser, Theme, UpdatePreferences, UpdateProfile, User};
use crate::{Actor, Error, UserActor, codes};

async fn user(t: &TestCtx, name: &str) -> (User, Actor) {
    let user = users::create_user(
        &t.ctx,
        &Actor::System,
        CreateUser {
            name: name.into(),
            email: format!("{name}@example.com"),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let actor = Actor::User(UserActor::new(user.id, false));
    (user, actor)
}

/// A JPEG of `w` x `h` pixels with an EXIF block (and so a marker text) in front of the picture.
fn jpeg_with_exif(w: u32, h: u32, marker: &str) -> Vec<u8> {
    let picture = image::RgbImage::from_fn(w, h, |x, y| image::Rgb([(x % 251) as u8, (y % 241) as u8, 90]));
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
        .encode_image(&picture)
        .unwrap();
    // APP1 "Exif" segment right after SOI: GPS-like text that must not survive.
    let mut body = b"Exif\0\0".to_vec();
    body.extend_from_slice(marker.as_bytes());
    let mut segment = vec![0xFF, 0xE1];
    segment.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
    segment.extend_from_slice(&body);
    let mut out = jpeg[..2].to_vec();
    out.extend_from_slice(&segment);
    out.extend_from_slice(&jpeg[2..]);
    out
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle.as_bytes())
}

#[tokio::test]
async fn the_profile_has_defaults_and_validates_what_is_saved() {
    let t = TestCtx::new().await;
    let (alice, me) = user(&t, "alice").await;
    let defaults = users::get_profile(&t.ctx, &Actor::Anonymous, "alice".into())
        .await
        .unwrap();
    assert_eq!((defaults.biography.as_str(), defaults.website.as_str()), ("", ""));
    assert_eq!(defaults.avatar_version, None);

    let saved = users::update_profile(
        &t.ctx,
        &me,
        UpdateProfile {
            user: alice.id.into(),
            biography: Some("  Hello\r\nworld ".into()),
            website: Some("https://example.com/me".into()),
        },
    )
    .await
    .unwrap();
    assert_eq!(saved.biography, "Hello\nworld");
    // A partial change keeps the rest.
    users::update_profile(
        &t.ctx,
        &me,
        UpdateProfile {
            user: alice.id.into(),
            biography: None,
            website: Some(String::new()),
        },
    )
    .await
    .unwrap();
    let now = users::get_profile(&t.ctx, &Actor::Anonymous, alice.id.into())
        .await
        .unwrap();
    assert_eq!(
        (now.biography.as_str(), now.website.as_str()),
        ("Hello\nworld", "")
    );

    for (site, code) in [
        ("ftp://example.com", codes::INVALID),
        ("not a url", codes::INVALID),
    ] {
        let error = users::update_profile(
            &t.ctx,
            &me,
            UpdateProfile {
                user: alice.id.into(),
                biography: None,
                website: Some(site.into()),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(error, Error::invalid("website", code));
    }
    let long = users::update_profile(
        &t.ctx,
        &me,
        UpdateProfile {
            user: alice.id.into(),
            biography: Some("x".repeat(1001)),
            website: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(long, Error::invalid("biography", codes::TOO_LONG));

    // Somebody else may not change it.
    let (_, other) = user(&t, "bob").await;
    let denied = users::update_profile(
        &t.ctx,
        &other,
        UpdateProfile {
            user: alice.id.into(),
            biography: Some("mine now".into()),
            website: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(denied, Error::Forbidden);
}

#[tokio::test]
async fn preferences_are_private_and_validated() {
    let t = TestCtx::new().await;
    let (alice, me) = user(&t, "alice").await;
    let (_, other) = user(&t, "bob").await;
    let defaults = users::get_preferences(&t.ctx, &me, alice.id.into())
        .await
        .unwrap();
    assert_eq!((defaults.language, defaults.theme), (None, Theme::System));

    let saved = users::update_preferences(
        &t.ctx,
        &me,
        UpdatePreferences {
            user: alice.id.into(),
            language: Some("de".into()),
            theme: Some(Theme::Dark),
            german_address: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        (saved.language.as_deref(), saved.theme),
        (Some("de"), Theme::Dark)
    );
    // Only the theme changes; the language stays.
    users::update_preferences(
        &t.ctx,
        &me,
        UpdatePreferences {
            user: alice.id.into(),
            language: None,
            theme: Some(Theme::Light),
            german_address: None,
        },
    )
    .await
    .unwrap();
    let now = users::get_preferences(&t.ctx, &me, alice.id.into())
        .await
        .unwrap();
    assert_eq!((now.language.as_deref(), now.theme), (Some("de"), Theme::Light));
    // An empty language follows the browser again.
    let cleared = users::update_preferences(
        &t.ctx,
        &me,
        UpdatePreferences {
            user: alice.id.into(),
            language: Some(String::new()),
            theme: None,
            german_address: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(cleared.language, None);

    let bad = users::update_preferences(
        &t.ctx,
        &me,
        UpdatePreferences {
            user: alice.id.into(),
            language: Some("DE_de!".into()),
            theme: None,
            german_address: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(bad, Error::invalid("language", codes::INVALID));

    // The form of German (E08.11): a form the catalogues have, empty for the instance's default; the other
    // preferences stay.
    assert_eq!(defaults.german_address, None);
    let form = |value: &str| UpdatePreferences {
        user: alice.id.into(),
        language: None,
        theme: None,
        german_address: Some(value.into()),
    };
    let informal = users::update_preferences(&t.ctx, &me, form("informal"))
        .await
        .unwrap();
    assert_eq!(informal.german_address.as_deref(), Some("informal"));
    assert_eq!(informal.theme, Theme::Light);
    assert_eq!(
        users::update_preferences(&t.ctx, &me, form("du"))
            .await
            .unwrap_err(),
        Error::invalid("german_address", codes::INVALID)
    );
    let kept = users::get_preferences(&t.ctx, &me, alice.id.into())
        .await
        .unwrap();
    assert_eq!(kept.german_address.as_deref(), Some("informal"));
    let cleared = users::update_preferences(&t.ctx, &me, form("")).await.unwrap();
    assert_eq!(cleared.german_address, None);
    assert_eq!(
        users::get_preferences(&t.ctx, &other, alice.id.into())
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    assert_eq!(
        users::get_preferences(&t.ctx, &Actor::Anonymous, alice.id.into())
            .await
            .unwrap_err(),
        Error::Unauthenticated
    );
}

#[tokio::test]
async fn an_avatar_is_scaled_re_encoded_and_free_of_metadata() {
    let t = TestCtx::new().await;
    let (alice, me) = user(&t, "alice").await;
    assert!(
        users::avatar(&t.ctx, &Actor::Anonymous, "alice".into())
            .await
            .unwrap()
            .is_none()
    );

    let upload = jpeg_with_exif(640, 300, "GPS-SECRET-MARKER");
    assert!(contains(&upload, "GPS-SECRET-MARKER"));
    let stored = users::set_avatar(&t.ctx, &me, alice.id.into(), upload)
        .await
        .unwrap();
    assert_eq!(stored.content_type, "image/png");
    assert!(stored.data.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(!contains(&stored.data, "GPS-SECRET-MARKER"));
    assert!(!contains(&stored.data, "Exif"));
    let decoded = image::load_from_memory(&stored.data).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (256, 256));

    // What anybody reads back is the same picture; the profile knows the version.
    let read = users::avatar(&t.ctx, &Actor::Anonymous, "alice".into())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read.data, stored.data);
    let profile = users::get_profile(&t.ctx, &Actor::Anonymous, "alice".into())
        .await
        .unwrap();
    assert_eq!(profile.avatar_version, Some(stored.updated_at));

    users::remove_avatar(&t.ctx, &me, "alice".into()).await.unwrap();
    assert!(
        users::avatar(&t.ctx, &Actor::Anonymous, "alice".into())
            .await
            .unwrap()
            .is_none()
    );
}

/// E14.14: the instance's upload limit also limits the avatar.
#[tokio::test]
async fn the_upload_limit_of_the_instance_limits_the_avatar() {
    let t = TestCtx::new().await;
    let (alice, me) = user(&t, "alice").await;
    crate::instance::update_instance_settings(
        &t.ctx,
        &Actor::System,
        crate::instance::UpdateInstanceSettings {
            max_upload_size_mb: Some(1),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    // The avatar's own cap is also 1 MiB: a picture of 600 KiB passes a limit of 1 MB, and the limit
    // applies below the cap too once it is smaller than that (not expressible in whole megabytes, so the
    // function is checked directly).
    assert_eq!(crate::limits::upload_limit_bytes(&t.ctx), Some(1024 * 1024));
    assert_eq!(
        users::set_avatar(&t.ctx, &me, alice.id.into(), vec![0; 1024 * 1024 + 1])
            .await
            .unwrap_err(),
        Error::invalid("avatar", codes::TOO_LONG)
    );
    crate::instance::update_instance_settings(
        &t.ctx,
        &Actor::System,
        crate::instance::UpdateInstanceSettings {
            max_upload_size_mb: Some(0),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(crate::limits::upload_limit_bytes(&t.ctx), None);
}

#[tokio::test]
async fn bad_avatar_uploads_are_refused() {
    let t = TestCtx::new().await;
    let (alice, me) = user(&t, "alice").await;
    let (_, other) = user(&t, "bob").await;
    let invalid = |code| Error::invalid("avatar", code);
    assert_eq!(
        users::set_avatar(&t.ctx, &me, alice.id.into(), Vec::new())
            .await
            .unwrap_err(),
        invalid(codes::REQUIRED)
    );
    assert_eq!(
        users::set_avatar(&t.ctx, &me, alice.id.into(), b"this is no picture".to_vec())
            .await
            .unwrap_err(),
        invalid(codes::INVALID_IMAGE)
    );
    assert_eq!(
        users::set_avatar(&t.ctx, &me, alice.id.into(), vec![0; 1024 * 1024 + 1])
            .await
            .unwrap_err(),
        invalid(codes::TOO_LONG)
    );
    // A huge canvas that compresses to almost nothing is refused by its dimensions.
    let mut png = Vec::new();
    let big = image::GrayImage::new(9000, 9000);
    big.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    assert!(png.len() < 1024 * 1024);
    assert_eq!(
        users::set_avatar(&t.ctx, &me, alice.id.into(), png)
            .await
            .unwrap_err(),
        invalid(codes::INVALID_IMAGE)
    );
    assert_eq!(
        users::set_avatar(&t.ctx, &other, alice.id.into(), jpeg_with_exif(8, 8, "x"))
            .await
            .unwrap_err(),
        Error::Forbidden
    );
}
