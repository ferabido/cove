//! E04.15: the sources framework: add, change, order, test, delete, the sealing of secrets, the instance
//! setting that switches local passwords off, and the rules about the last way to sign in.

use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};

use super::TestCtx;
use crate::auth_sources::{
    self, BoxFuture, CreateAuthSource, ExternalHttp, HttpError, HttpRequest, HttpResponse, SourceConfig,
    SourceKind, UpdateAuthSource,
};
use crate::instance::{self, UpdateInstanceSettings};
use crate::users::{self, CreateUser, Credentials};
use crate::{Actor, Error, codes};

const ISSUER: &str = "https://idp.example.org";
const SECRET: &str = "s3cr3t-client-secret-value";

/// Answers the discovery document and an empty key set; counts requests.
#[derive(Default)]
struct FakeIdp {
    requests: Mutex<Vec<String>>,
    broken: Mutex<bool>,
}

impl ExternalHttp for FakeIdp {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, HttpError>> {
        self.requests.lock().unwrap().push(request.url.clone());
        let broken = *self.broken.lock().unwrap();
        Box::pin(async move {
            let json = |v: Value| {
                Ok(HttpResponse {
                    status: 200,
                    content_type: Some("application/json".into()),
                    body: v.to_string().into_bytes(),
                    headers: Vec::new(),
                })
            };
            if broken {
                return Err(HttpError("connection refused".into()));
            }
            if request.url.ends_with("/.well-known/openid-configuration") {
                return json(json!({
                    "issuer": ISSUER,
                    "authorization_endpoint": format!("{ISSUER}/authorize"),
                    "token_endpoint": format!("{ISSUER}/token"),
                    "jwks_uri": format!("{ISSUER}/jwks"),
                }));
            }
            if request.url.ends_with("/jwks") {
                // A usable ES256 key (any valid point is enough for a test connection).
                return json(
                    json!({"keys": [{"kty": "EC", "crv": "P-256", "kid": "k", "alg": "ES256",
                    "x": "f83OJ3D2xF1Bg8vub9tLe1gHMzV76e8Tus9uPHvRVEU",
                    "y": "x_FEzRu9m36HLN_tue659LNpXW6pCyStikYjKIWI5a0"}]}),
                );
            }
            Ok(HttpResponse {
                status: 404,
                content_type: None,
                body: Vec::new(),
                headers: Vec::new(),
            })
        })
    }
}

fn oidc(name: &str) -> CreateAuthSource {
    let mut settings = Map::new();
    settings.insert("provider".into(), json!("generic"));
    settings.insert("issuer_url".into(), json!(ISSUER));
    settings.insert("client_id".into(), json!("client-1"));
    settings.insert("client_secret".into(), json!(SECRET));
    CreateAuthSource {
        name: name.to_owned(),
        config: SourceConfig::from_settings(SourceKind::Oidc, settings).unwrap(),
        enabled: true,
    }
}

async fn ctx() -> (TestCtx, Arc<FakeIdp>) {
    let idp = Arc::new(FakeIdp::default());
    (TestCtx::with_external_http(idp.clone()).await, idp)
}

async fn admin(t: &TestCtx) -> Actor {
    users::create_user(
        &t.ctx,
        &Actor::System,
        CreateUser {
            name: "root".into(),
            email: "root@example.com".into(),
            is_admin: true,
            password: Some("Tr0ub4dor&3".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    Actor::System
}

#[tokio::test]
async fn a_source_is_added_listed_changed_and_deleted() {
    let (t, _) = ctx().await;
    let a = admin(&t).await;
    let created = auth_sources::create_auth_source(&t.ctx, &a, oidc("Company"))
        .await
        .unwrap();
    assert_eq!(created.name, "Company");
    assert!(created.enabled);
    assert_eq!(created.position, 1);
    assert!(
        created
            .callback_url
            .unwrap()
            .ends_with(&format!("/user/oauth2/{}/callback", created.id))
    );

    let second = auth_sources::create_auth_source(&t.ctx, &a, oidc("Other"))
        .await
        .unwrap();
    assert_eq!(second.position, 2);
    let names = |v: Vec<auth_sources::AuthSource>| v.into_iter().map(|s| s.name).collect::<Vec<_>>();
    assert_eq!(
        names(auth_sources::list_auth_sources(&t.ctx, &a).await.unwrap()),
        ["Company", "Other"]
    );
    let order = auth_sources::reorder_auth_sources(&t.ctx, &a, vec![second.id, created.id])
        .await
        .unwrap();
    assert_eq!(names(order), ["Other", "Company"]);

    let changed = auth_sources::update_auth_source(
        &t.ctx,
        &a,
        UpdateAuthSource {
            id: created.id,
            name: Some("Renamed".into()),
            enabled: Some(false),
            settings: Some(json!({"client_id": "client-2"}).as_object().unwrap().clone()),
        },
    )
    .await
    .unwrap();
    assert_eq!(changed.name, "Renamed");
    assert!(!changed.enabled);
    assert_eq!(changed.config["client_id"], "client-2");
    assert!(
        auth_sources::list_sign_in_sources(&t.ctx)
            .await
            .unwrap()
            .iter()
            .all(|s| s.id != created.id)
    );

    auth_sources::delete_auth_source(&t.ctx, &a, created.id)
        .await
        .unwrap();
    assert_eq!(
        auth_sources::get_auth_source(&t.ctx, &a, created.id).await,
        Err(Error::NotFound)
    );
}

#[tokio::test]
async fn names_are_unique_and_input_is_checked() {
    let (t, _) = ctx().await;
    let a = admin(&t).await;
    auth_sources::create_auth_source(&t.ctx, &a, oidc("Company"))
        .await
        .unwrap();
    assert_eq!(
        auth_sources::create_auth_source(&t.ctx, &a, oidc("COMPANY")).await,
        Err(Error::conflict(codes::NAME_TAKEN))
    );
    let mut empty = oidc("");
    empty.name = "  ".into();
    assert!(matches!(
        auth_sources::create_auth_source(&t.ctx, &a, empty).await,
        Err(Error::Invalid { .. })
    ));
    // A generic provider needs its issuer.
    let mut settings = Map::new();
    settings.insert("provider".into(), json!("generic"));
    settings.insert("client_id".into(), json!("c"));
    let config = SourceConfig::from_settings(SourceKind::Oidc, settings).unwrap();
    assert!(matches!(
        auth_sources::create_auth_source(
            &t.ctx,
            &a,
            CreateAuthSource {
                name: "X".into(),
                config,
                enabled: true
            }
        )
        .await,
        Err(Error::Invalid { .. })
    ));
    // The settings of the other kinds are checked as well: an LDAP source needs a host, a user base and a
    // filter with the login placeholder; an SMTP source needs a host and allowed domains.
    let ldap = SourceConfig::Ldap(cove_core_ldap("", ""));
    let error = auth_sources::create_auth_source(
        &t.ctx,
        &a,
        CreateAuthSource {
            name: "Dir".into(),
            config: ldap,
            enabled: true,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(error, Error::Invalid { ref fields } if fields.iter().any(|f| f.field == "host")));
    let smtp = SourceConfig::Smtp(auth_sources::SmtpConfig::new("mail.example.org", Vec::new()));
    assert!(matches!(
        auth_sources::create_auth_source(
            &t.ctx,
            &a,
            CreateAuthSource {
                name: "Mail".into(),
                config: smtp,
                enabled: true
            }
        )
        .await,
        Err(Error::Invalid { .. })
    ));
}

fn cove_core_ldap(host: &str, base: &str) -> auth_sources::LdapConfig {
    auth_sources::LdapConfig::new(host, base)
}

#[tokio::test]
async fn only_administrators_manage_sources() {
    let (t, _) = ctx().await;
    let a = admin(&t).await;
    let created = auth_sources::create_auth_source(&t.ctx, &a, oidc("Company"))
        .await
        .unwrap();
    for actor in [Actor::Anonymous] {
        assert_eq!(
            auth_sources::list_auth_sources(&t.ctx, &actor).await,
            Err(Error::Unauthenticated)
        );
        assert_eq!(
            auth_sources::create_auth_source(&t.ctx, &actor, oidc("X")).await,
            Err(Error::Unauthenticated)
        );
        assert_eq!(
            auth_sources::delete_auth_source(&t.ctx, &actor, created.id).await,
            Err(Error::Unauthenticated)
        );
    }
    // The sign-in page may list names without any right.
    assert_eq!(auth_sources::list_sign_in_sources(&t.ctx).await.unwrap().len(), 1);
}

#[tokio::test]
async fn the_client_secret_is_sealed_and_never_shown() {
    let (t, _) = ctx().await;
    let a = admin(&t).await;
    let created = auth_sources::create_auth_source(&t.ctx, &a, oidc("Company"))
        .await
        .unwrap();
    let shown = serde_json::to_string(&created).unwrap();
    assert!(!shown.contains(SECRET), "the view has no secret");
    assert_eq!(created.config["client_secret_set"], true);

    let row = cove_store::auth_sources::get_source(t.store.reader(), created.id)
        .await
        .unwrap()
        .unwrap();
    assert!(
        !row.config.contains(SECRET),
        "the database has no clear text secret: {}",
        row.config
    );
    assert!(row.config.contains("enc:v1:"));

    // An empty secret on update keeps the stored one; a new one replaces it.
    let kept = auth_sources::update_auth_source(
        &t.ctx,
        &a,
        UpdateAuthSource {
            id: created.id,
            name: None,
            enabled: None,
            settings: Some(json!({"client_secret": ""}).as_object().unwrap().clone()),
        },
    )
    .await
    .unwrap();
    assert_eq!(kept.config["client_secret_set"], true);
    let after = cove_store::auth_sources::get_source(t.store.reader(), created.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.config, row.config, "unchanged");
    auth_sources::update_auth_source(
        &t.ctx,
        &a,
        UpdateAuthSource {
            id: created.id,
            name: None,
            enabled: None,
            settings: Some(
                json!({"client_secret": "another-secret"})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        },
    )
    .await
    .unwrap();
    let replaced = cove_store::auth_sources::get_source(t.store.reader(), created.id)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(replaced.config, row.config);
    assert!(!replaced.config.contains("another-secret"));
}

#[tokio::test]
async fn testing_a_source_reports_and_stores_the_outcome() {
    let (t, idp) = ctx().await;
    let a = admin(&t).await;
    let created = auth_sources::create_auth_source(&t.ctx, &a, oidc("Company"))
        .await
        .unwrap();
    let outcome = auth_sources::test_auth_source(&t.ctx, &a, created.id)
        .await
        .unwrap();
    assert!(outcome.ok, "{}", outcome.message);
    let shown = auth_sources::get_auth_source(&t.ctx, &a, created.id)
        .await
        .unwrap();
    assert!(shown.last_test.as_ref().unwrap().ok);
    assert!(idp.requests.lock().unwrap().iter().any(|u| u.ends_with("/jwks")));

    *idp.broken.lock().unwrap() = true;
    let outcome = auth_sources::test_auth_source(&t.ctx, &a, created.id)
        .await
        .unwrap();
    assert!(!outcome.ok);
    assert!(!outcome.message.contains(SECRET));
    assert!(
        !auth_sources::get_auth_source(&t.ctx, &a, created.id)
            .await
            .unwrap()
            .last_test
            .unwrap()
            .ok
    );
}

#[tokio::test]
async fn without_an_http_client_a_test_is_a_conflict() {
    let t = TestCtx::new().await;
    let a = admin(&t).await;
    let created = auth_sources::create_auth_source(&t.ctx, &a, oidc("Company"))
        .await
        .unwrap();
    assert_eq!(
        auth_sources::test_auth_source(&t.ctx, &a, created.id)
            .await
            .map(|_| ()),
        Err(Error::conflict(codes::NO_HTTP_CLIENT))
    );
}

#[tokio::test]
async fn local_passwords_off_needs_a_source_and_spares_administrators() {
    let (t, _) = ctx().await;
    let a = admin(&t).await;
    users::create_user(
        &t.ctx,
        &Actor::System,
        CreateUser {
            name: "bob".into(),
            email: "bob@example.com".into(),
            password: Some("Tr0ub4dor&3".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let switch = |off: bool| UpdateInstanceSettings {
        local_passwords_disabled: Some(off),
        ..Default::default()
    };
    assert_eq!(
        instance::update_instance_settings(&t.ctx, &a, switch(true))
            .await
            .map(|_| ()),
        Err(Error::conflict(codes::LAST_SIGN_IN_METHOD)),
        "no source yet"
    );
    let created = auth_sources::create_auth_source(&t.ctx, &a, oidc("Company"))
        .await
        .unwrap();
    instance::update_instance_settings(&t.ctx, &a, switch(true))
        .await
        .unwrap();
    assert!(auth_sources::local_passwords_disabled(&t.ctx));

    let login = |name: &str| {
        users::authenticate(
            &t.ctx,
            &Actor::Anonymous,
            Credentials {
                login: name.to_owned(),
                password: "Tr0ub4dor&3".into(),
            },
        )
    };
    assert!(matches!(login("bob").await, Err(Error::Unauthenticated)));
    assert!(login("root").await.is_ok(), "administrators keep their passwords");

    // The last enabled source cannot go while passwords are off.
    assert_eq!(
        auth_sources::set_auth_source_enabled(&t.ctx, &a, created.id, false)
            .await
            .map(|_| ()),
        Err(Error::conflict(codes::LAST_SIGN_IN_METHOD))
    );
    assert_eq!(
        auth_sources::delete_auth_source(&t.ctx, &a, created.id).await,
        Err(Error::conflict(codes::LAST_SIGN_IN_METHOD))
    );
    instance::update_instance_settings(&t.ctx, &a, switch(false))
        .await
        .unwrap();
    assert!(login("bob").await.is_ok());
    // The setting survives a restart of the context (it is stored).
    instance::update_instance_settings(&t.ctx, &a, switch(true))
        .await
        .unwrap();
    let ctx2 = crate::Ctx::builder(t.store.clone()).build().await.unwrap();
    assert!(auth_sources::local_passwords_disabled(&ctx2));
}
