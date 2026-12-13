//! Clients that register themselves (E03.15), the two ways the MCP authorization specification of revision
//! 2025-11-25 defines:
//!
//! - **Client ID Metadata Documents**: the `client_id` of an authorization request is an HTTPS URL. The
//!   server fetches the JSON document there ([`ClientMetadataFetcher`], supplied by the wiring, which owns
//!   the network access and its SSRF protection), checks it ([`parse_metadata_document`]) and keeps the
//!   client as an application of kind `metadata` until the cache time passes
//!   ([`resolve_client`]). The redirect URIs of the document are the registered ones: a request is
//!   matched against them exactly like against those of any application.
//! - **Dynamic client registration** (RFC 7591, [`register_client`]): a public client posts its metadata
//!   and gets a `client_id`. It is on by default ([`InstanceSettings::oauth_dynamic_registration`]), limited
//!   in rate and number, and only for public clients with HTTPS or loopback redirect URIs.
//!
//! Both kinds of client are owned by the instance, are public (PKCE is the proof), are listed among no
//! application list and are deleted with their grants and tokens when nobody used them for
//! [`UNUSED_LIFETIME`] ([`purge_unused_clients`]).
//!
//! [`InstanceSettings::oauth_dynamic_registration`]: crate::instance::InstanceSettings

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Mutex;
use std::time::Duration;

use cove_store::Timestamp;
use cove_store::oauth::{self as store, ApplicationAuth, NewDynamicClient};
use serde_json::Value;
use url::Url;

use super::error::OAuthError;
use super::rules;
use super::secret;
use crate::actor::Actor;
use crate::ctx::Ctx;

/// A self-registered client nobody used for this long is deleted.
pub const UNUSED_LIFETIME: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// The largest client metadata document the server accepts, in bytes.
pub const METADATA_DOCUMENT_MAX_BYTES: usize = 16 * 1024;
/// How long a fetched document is used at least (whatever the response's cache headers say).
pub const METADATA_CACHE_MIN: Duration = Duration::from_secs(5 * 60);
/// How long a fetched document is used at most.
pub const METADATA_CACHE_MAX: Duration = Duration::from_secs(24 * 60 * 60);
/// How long a document is used when the response names no cache time.
pub const METADATA_CACHE_DEFAULT: Duration = Duration::from_secs(60 * 60);
/// The most clients of dynamic registration the instance keeps; beyond it registration is refused.
pub const REGISTERED_CLIENTS_MAX: i64 = 10_000;
/// The most clients known by their metadata document the instance keeps.
pub const METADATA_CLIENTS_MAX: i64 = 10_000;
/// The registrations one client address may make per [`REGISTRATION_WINDOW`].
pub const REGISTRATIONS_PER_ADDRESS: usize = 10;
/// The registrations the whole instance accepts per [`REGISTRATION_WINDOW`].
pub const REGISTRATIONS_PER_WINDOW: usize = 100;
/// The window of the registration limits.
pub const REGISTRATION_WINDOW: Duration = Duration::from_secs(60 * 60);
/// A use is recorded at most this often per client (milliseconds).
pub(crate) const TOUCH_GAP_MILLIS: i64 = 60 * 60 * 1000;
/// The longest client name.
const NAME_MAX_CHARS: usize = crate::oauth::APPLICATION_NAME_MAX_LEN;
/// Clients purged per run of the purge.
const PURGE_BATCH: u32 = 500;

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A client metadata document as fetched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchedDocument {
    /// The body, at most [`METADATA_DOCUMENT_MAX_BYTES`].
    pub body: Vec<u8>,
    /// How long the response says it may be cached (`Cache-Control: max-age`); `None` when it does not.
    pub max_age: Option<Duration>,
}

/// Why a document could not be fetched. The reason is for the log, not for the client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FetchFailure(pub &'static str);

/// Fetches the client metadata document at a URL. The implementation owns the network and must protect
/// the server against server-side request forgery: HTTPS only, no private, loopback, link-local or
/// otherwise special addresses (also not through a name that resolves to one, and not through a redirect),
/// a short timeout and a size limit of [`METADATA_DOCUMENT_MAX_BYTES`].
pub trait ClientMetadataFetcher: Send + Sync + 'static {
    /// The document at `url`.
    fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<FetchedDocument, FetchFailure>>;
}

/// Whether a `client_id` is the URL of a metadata document (so it is looked up by fetching it).
pub fn is_metadata_client_id(client_id: &str) -> bool {
    client_id.starts_with("https://")
}

/// Checks the form of a metadata document URL (draft-ietf-oauth-client-id-metadata-document): `https`, a
/// host, a path beyond `/`, no fragment, no credentials, no dot segments, in its normalized form so a
/// client has exactly one id.
fn check_metadata_client_id(client_id: &str) -> Result<Url, ()> {
    if client_id.len() > rules::REDIRECT_URI_MAX_LEN
        || client_id.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(());
    }
    let url = Url::parse(client_id).map_err(|_| ())?;
    if url.scheme() != "https"
        || url.host().is_none()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path().len() < 2
        || url.as_str() != client_id
        || url.path().to_ascii_lowercase().contains("%2e")
    {
        return Err(());
    }
    Ok(url)
}

/// What a metadata document says that the flow uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ClientDocument {
    pub(crate) name: String,
    pub(crate) redirect_uris: Vec<String>,
}

/// Parses and checks a client metadata document for `client_id`: a JSON object whose `client_id` is the
/// URL itself, with redirect URIs that are valid, no shared secret and no client authentication.
pub(crate) fn parse_metadata_document(client_id: &str, body: &[u8]) -> Result<ClientDocument, &'static str> {
    let url =
        check_metadata_client_id(client_id).map_err(|()| "the client_id is not a valid metadata URL")?;
    let value: Value =
        serde_json::from_slice(body).map_err(|_| "the client metadata document is not valid JSON")?;
    let Some(document) = value.as_object() else {
        return Err("the client metadata document is not a JSON object");
    };
    if document.get("client_id").and_then(Value::as_str) != Some(client_id) {
        return Err("the client_id of the document is not its URL");
    }
    if document.contains_key("client_secret") || document.contains_key("client_secret_expires_at") {
        return Err("the client metadata document must not carry a client secret");
    }
    match document.get("token_endpoint_auth_method") {
        None | Some(Value::Null) => {}
        Some(Value::String(method)) if method == "none" => {}
        Some(_) => return Err("only token_endpoint_auth_method none is supported"),
    }
    let uris = document
        .get("redirect_uris")
        .and_then(Value::as_array)
        .ok_or("the client metadata document has no redirect_uris")?;
    if uris.is_empty() || uris.len() > rules::REDIRECT_URIS_MAX {
        return Err("redirect_uris must have between one and ten entries");
    }
    let mut redirect_uris = Vec::with_capacity(uris.len());
    for uri in uris {
        let uri = uri.as_str().ok_or("a redirect URI is not a string")?;
        rules::check_redirect_uri(uri).map_err(|_| "a redirect URI is not acceptable")?;
        if !redirect_uris.iter().any(|known| known == uri) {
            redirect_uris.push(uri.to_owned());
        }
    }
    // The consent page names the client by what it calls itself and by where its document is, so a
    // client cannot pass as another by its name alone.
    let host = url.host_str().unwrap_or_default();
    let name = document
        .get("client_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty() && !name.chars().any(char::is_control))
        .map_or_else(
            || host.to_owned(),
            |name| {
                format!(
                    "{} ({host})",
                    name.chars()
                        .take(NAME_MAX_CHARS - host.len() - 3)
                        .collect::<String>()
                )
            },
        );
    Ok(ClientDocument { name, redirect_uris })
}

/// How long to use a fetched document: the response's `max-age`, within [`METADATA_CACHE_MIN`] and
/// [`METADATA_CACHE_MAX`], else [`METADATA_CACHE_DEFAULT`].
fn cache_time(max_age: Option<Duration>) -> Duration {
    max_age
        .unwrap_or(METADATA_CACHE_DEFAULT)
        .clamp(METADATA_CACHE_MIN, METADATA_CACHE_MAX)
}

fn plus(now: Timestamp, span: Duration) -> Timestamp {
    now.checked_add(span).unwrap_or(now)
}

fn minus(now: Timestamp, span: Duration) -> Timestamp {
    Timestamp::from_unix_millis(
        now.as_unix_millis()
            .saturating_sub(i64::try_from(span.as_millis()).unwrap_or(i64::MAX)),
    )
}

/// The application a `client_id` stands for. A URL is a client metadata document: it is fetched (or taken
/// from the cache) and the client created or updated first. `Ok(None)`: no such client.
///
/// Errors: `invalid_client` when the document cannot be fetched or is not acceptable, `server_error`.
pub(crate) async fn resolve_client(
    ctx: &Ctx,
    client_id: &str,
) -> Result<Option<ApplicationAuth>, OAuthError> {
    if is_metadata_client_id(client_id) {
        refresh_metadata_client(ctx, client_id).await?;
    }
    Ok(store::find_application(ctx.store().reader(), client_id).await?)
}

async fn refresh_metadata_client(ctx: &Ctx, client_id: &str) -> Result<(), OAuthError> {
    let known = store::find_dynamic_client(ctx.store().reader(), client_id).await?;
    let now = ctx.now();
    if known
        .as_ref()
        .is_some_and(|row| row.refresh_after.is_some_and(|after| after > now))
    {
        return Ok(());
    }
    // A manual application whose id happens to be a URL is not ours to refresh.
    if known.is_none()
        && store::find_application(ctx.store().reader(), client_id)
            .await?
            .is_some()
    {
        return Ok(());
    }
    let Some(fetcher) = ctx.client_metadata_fetcher() else {
        return Ok(());
    };
    if check_metadata_client_id(client_id).is_err() {
        return Err(OAuthError::invalid_client(
            "the client_id is not a valid metadata URL",
        ));
    }
    if known.is_none()
        && store::count_dynamic_clients(ctx.store().reader(), "metadata").await? >= METADATA_CLIENTS_MAX
    {
        tracing::warn!("too many clients known by metadata document");
        return Err(OAuthError::invalid_client(
            "too many clients are known to this server",
        ));
    }
    let fetched = fetcher.fetch(client_id).await.map_err(|failure| {
        tracing::info!(reason = failure.0, "a client metadata document was not fetched");
        OAuthError::invalid_client("the client metadata document could not be fetched")
    })?;
    if fetched.body.len() > METADATA_DOCUMENT_MAX_BYTES {
        return Err(OAuthError::invalid_client(
            "the client metadata document is too large",
        ));
    }
    let document = parse_metadata_document(client_id, &fetched.body).map_err(|reason| {
        tracing::info!(reason, "a client metadata document was refused");
        OAuthError::invalid_client("the client metadata document is not acceptable")
    })?;
    let refresh_after = plus(now, cache_time(fetched.max_age));
    let mut uow = ctx.write(&Actor::System).await?;
    let now = uow.now();
    let lower = document.name.to_lowercase();
    let id = match known {
        Some(row) => {
            store::update_metadata_client(uow.tx(), row.id, &document.name, &lower, now, refresh_after)
                .await?;
            row.id
        }
        None => {
            purge_in(&mut uow, now).await?;
            store::insert_dynamic_client(
                uow.tx(),
                &NewDynamicClient {
                    kind: "metadata",
                    name: &document.name,
                    lower_name: &lower,
                    client_id,
                    now,
                    refresh_after: Some(refresh_after),
                },
            )
            .await?
        }
    };
    store::set_redirect_uris(uow.tx(), id, &document.redirect_uris).await?;
    uow.commit().await?;
    Ok(())
}

// ---- Dynamic client registration (RFC 7591) -----------------------------------------------------------

/// A client registration request (RFC 7591 section 2), as received.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RegisterClient {
    /// `redirect_uris`: at least one, each `https` or `http` to a loopback address.
    pub redirect_uris: Vec<String>,
    /// `client_name`.
    pub client_name: Option<String>,
    /// `token_endpoint_auth_method`: absent or `none` (public clients only).
    pub token_endpoint_auth_method: Option<String>,
    /// `grant_types`: a subset of `authorization_code` and `refresh_token`.
    pub grant_types: Option<Vec<String>>,
    /// `response_types`: only `code`.
    pub response_types: Option<Vec<String>>,
    /// The address the request came from, for the rate limit.
    pub source: Option<IpAddr>,
}

/// A registered client, as RFC 7591 section 3.2.1 answers it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RegisteredClient {
    /// The new `client_id`.
    pub client_id: String,
    /// When it was issued, Unix seconds.
    pub client_id_issued_at: i64,
    /// The accepted redirect URIs.
    pub redirect_uris: Vec<String>,
    /// The name.
    pub client_name: String,
}

/// Whether the instance accepts dynamic client registration.
pub fn registration_enabled(ctx: &Ctx) -> bool {
    ctx.instance().oauth_dynamic_registration
}

/// Whether the instance can fetch client metadata documents.
pub fn metadata_documents_supported(ctx: &Ctx) -> bool {
    ctx.client_metadata_fetcher().is_some()
}

/// Registers a public client (RFC 7591).
///
/// Errors (RFC 7591 section 3.2.2): `access_denied` when the instance switched registration off,
/// `temporarily_unavailable` over a limit, `invalid_redirect_uri`, `invalid_client_metadata`.
pub async fn register_client(ctx: &Ctx, request: RegisterClient) -> Result<RegisteredClient, OAuthError> {
    if !registration_enabled(ctx) {
        return Err(OAuthError::new(
            "access_denied",
            "this server does not accept dynamic client registration",
        ));
    }
    let metadata = |text: &'static str| OAuthError::new("invalid_client_metadata", text);
    if request.redirect_uris.is_empty() || request.redirect_uris.len() > rules::REDIRECT_URIS_MAX {
        return Err(OAuthError::new(
            "invalid_redirect_uri",
            "redirect_uris must have between one and ten entries",
        ));
    }
    let mut redirect_uris: Vec<String> = Vec::with_capacity(request.redirect_uris.len());
    for uri in &request.redirect_uris {
        if rules::check_dynamic_redirect_uri(uri).is_err() {
            return Err(OAuthError::new(
                "invalid_redirect_uri",
                "a redirect URI must be https or http to a loopback address",
            ));
        }
        if !redirect_uris.contains(uri) {
            redirect_uris.push(uri.clone());
        }
    }
    if request
        .token_endpoint_auth_method
        .as_deref()
        .is_some_and(|method| method != "none")
    {
        return Err(metadata("only token_endpoint_auth_method none is supported"));
    }
    if let Some(types) = &request.grant_types
        && types
            .iter()
            .any(|kind| !matches!(kind.as_str(), "authorization_code" | "refresh_token"))
    {
        return Err(metadata(
            "grant_types may name authorization_code and refresh_token only",
        ));
    }
    if let Some(types) = &request.response_types
        && types.iter().any(|kind| kind != "code")
    {
        return Err(metadata("response_types may name code only"));
    }
    let name = match request.client_name.as_deref().map(str::trim) {
        None | Some("") => "Unnamed client".to_owned(),
        Some(name) => {
            rules::check_name(name)
                .map_err(|_| metadata("client_name is too long or has control characters"))?;
            name.to_owned()
        }
    };
    let now = ctx.now();
    if !ctx.registrations().admit(request.source, now.as_unix_millis()) {
        tracing::warn!("client registration refused: rate limit");
        return Err(OAuthError::new(
            "temporarily_unavailable",
            "too many registrations, try again later",
        ));
    }
    let client_id = secret::new_client_id()?;
    let mut uow = ctx.write(&Actor::System).await?;
    let now = uow.now();
    purge_in(&mut uow, now).await?;
    if store::count_dynamic_clients(uow.tx(), "registered").await? >= REGISTERED_CLIENTS_MAX {
        tracing::warn!("client registration refused: too many registered clients");
        return Err(OAuthError::new(
            "temporarily_unavailable",
            "too many clients are registered, try again later",
        ));
    }
    let id = store::insert_dynamic_client(
        uow.tx(),
        &NewDynamicClient {
            kind: "registered",
            name: &name,
            lower_name: &name.to_lowercase(),
            client_id: &client_id,
            now,
            refresh_after: None,
        },
    )
    .await?;
    store::set_redirect_uris(uow.tx(), id, &redirect_uris).await?;
    uow.commit().await?;
    Ok(RegisteredClient {
        client_id,
        client_id_issued_at: now.as_unix_millis() / 1000,
        redirect_uris,
        client_name: name,
    })
}

// ---- Expiry -------------------------------------------------------------------------------------------

async fn purge_in(uow: &mut crate::uow::UnitOfWork, now: Timestamp) -> Result<u64, OAuthError> {
    let ids = store::unused_dynamic_clients(uow.tx(), minus(now, UNUSED_LIFETIME), PURGE_BATCH).await?;
    let mut removed = 0;
    for id in ids {
        if store::delete_application(uow.tx(), id).await? {
            removed += 1;
        }
    }
    Ok(removed)
}

/// Deletes the self-registered clients nobody used for [`UNUSED_LIFETIME`], with their grants and tokens
/// (at most 500 per call). Registration and the first use of a metadata client do it on the way; a job may
/// call it too. Returns how many were deleted.
pub async fn purge_unused_clients(ctx: &Ctx) -> Result<u64, crate::error::Error> {
    let mut uow = ctx.write(&Actor::System).await?;
    let now = uow.now();
    let removed = purge_in(&mut uow, now)
        .await
        .map_err(|_| crate::error::Error::Internal)?;
    uow.commit().await?;
    Ok(removed)
}

// ---- The rate limit -----------------------------------------------------------------------------------

/// Counts registrations in a sliding window, in memory: per client address and for the whole instance.
#[derive(Debug, Default)]
pub(crate) struct RegistrationThrottle {
    state: Mutex<ThrottleState>,
}

#[derive(Debug, Default)]
struct ThrottleState {
    all: VecDeque<i64>,
    by_address: HashMap<IpAddr, VecDeque<i64>>,
}

/// The most addresses kept.
const ADDRESSES_MAX: usize = 10_000;

fn window_millis() -> i64 {
    i64::try_from(REGISTRATION_WINDOW.as_millis()).unwrap_or(i64::MAX)
}

fn trim(times: &mut VecDeque<i64>, now: i64) {
    while times.front().is_some_and(|at| now - *at >= window_millis()) {
        times.pop_front();
    }
}

impl RegistrationThrottle {
    /// Whether one more registration is within the limits; if so it is counted.
    pub(crate) fn admit(&self, source: Option<IpAddr>, now: i64) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        trim(&mut state.all, now);
        if state.all.len() >= REGISTRATIONS_PER_WINDOW {
            return false;
        }
        if let Some(address) = source {
            let address = match address {
                IpAddr::V6(v6) => IpAddr::V6((u128::from(v6) & !((1u128 << 64) - 1)).into()),
                v4 => v4,
            };
            if state.by_address.len() >= ADDRESSES_MAX && !state.by_address.contains_key(&address) {
                state.by_address.retain(|_, times| {
                    trim(times, now);
                    !times.is_empty()
                });
                if state.by_address.len() >= ADDRESSES_MAX {
                    return false;
                }
            }
            let times = state.by_address.entry(address).or_default();
            trim(times, now);
            if times.len() >= REGISTRATIONS_PER_ADDRESS {
                return false;
            }
            times.push_back(now);
        }
        state.all.push_back(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "https://client.example/oauth/metadata.json";

    fn document(extra: &str) -> Vec<u8> {
        format!(r#"{{"client_id":"{ID}","client_name":"Fancy","redirect_uris":["https://client.example/cb"]{extra}}}"#)
            .into_bytes()
    }

    #[test]
    fn metadata_urls_have_one_form() {
        for ok in [ID, "https://client.example:8443/a?x=1", "https://127.0.0.1/a"] {
            assert!(check_metadata_client_id(ok).is_ok(), "{ok}");
        }
        for bad in [
            "http://client.example/a",
            "https://client.example",
            "https://client.example/",
            "https://client.example/a#f",
            "https://u:p@client.example/a",
            "https://client.example/a/../b",
            "https://client.example/a/./b",
            "https://client.example/a/%2e%2e/b",
            "https://CLIENT.example/a",
            "https://client.example/a b",
            "cove_app_abc",
        ] {
            assert!(check_metadata_client_id(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn documents_are_checked() {
        let parsed = parse_metadata_document(ID, &document("")).unwrap();
        assert_eq!(parsed.name, "Fancy (client.example)");
        assert_eq!(parsed.redirect_uris, ["https://client.example/cb"]);
        assert!(parse_metadata_document(ID, &document(r#","token_endpoint_auth_method":"none""#)).is_ok());
        for bad in [
            document(r#","client_secret":"x""#),
            document(r#","token_endpoint_auth_method":"client_secret_basic""#),
            br#"{"client_id":"https://client.example/other","redirect_uris":["https://client.example/cb"]}"#
                .to_vec(),
            format!(r#"{{"client_id":"{ID}","redirect_uris":[]}}"#).into_bytes(),
            format!(r#"{{"client_id":"{ID}","redirect_uris":["http://evil.example/cb"]}}"#).into_bytes(),
            format!(r#"{{"client_id":"{ID}"}}"#).into_bytes(),
            b"[]".to_vec(),
            b"not json".to_vec(),
        ] {
            assert!(
                parse_metadata_document(ID, &bad).is_err(),
                "{}",
                String::from_utf8_lossy(&bad)
            );
        }
        // No name: the host.
        let nameless = format!(r#"{{"client_id":"{ID}","redirect_uris":["https://client.example/cb"]}}"#);
        assert_eq!(
            parse_metadata_document(ID, nameless.as_bytes()).unwrap().name,
            "client.example"
        );
    }

    #[test]
    fn the_cache_time_is_bounded() {
        assert_eq!(cache_time(None), METADATA_CACHE_DEFAULT);
        assert_eq!(cache_time(Some(Duration::from_secs(1))), METADATA_CACHE_MIN);
        assert_eq!(
            cache_time(Some(Duration::from_secs(10 * 86_400))),
            METADATA_CACHE_MAX
        );
        assert_eq!(
            cache_time(Some(Duration::from_secs(1200))),
            Duration::from_secs(1200)
        );
    }

    #[test]
    fn registrations_are_limited_per_address_and_in_all() {
        let throttle = RegistrationThrottle::default();
        let a: IpAddr = "192.0.2.1".parse().unwrap();
        let b: IpAddr = "192.0.2.2".parse().unwrap();
        for _ in 0..REGISTRATIONS_PER_ADDRESS {
            assert!(throttle.admit(Some(a), 0));
        }
        assert!(!throttle.admit(Some(a), 1), "the address is used up");
        assert!(throttle.admit(Some(b), 1), "another address is not");
        assert!(throttle.admit(Some(a), window_millis() + 1), "the window passed");
        let throttle = RegistrationThrottle::default();
        for _ in 0..REGISTRATIONS_PER_WINDOW {
            assert!(throttle.admit(None, 0));
        }
        assert!(!throttle.admit(None, 1), "the instance is used up");
    }
}
