//! The service context: what every service needs, built once at start.

use std::fmt;
use std::sync::{Arc, RwLock, Weak};

use cove_git::{GitExecutor, RepoStorage};
use cove_store::{Store, StoreError, Timestamp, meta};

use crate::actor::Actor;
use crate::clock::{Clock, SystemClock};
use crate::events::EventBus;
use crate::instance::{self, InstanceSettings, Settings};
use crate::mail::MailPolicy;
use crate::oauth::ClientMetadataFetcher;
use crate::oauth::clients::RegistrationThrottle;
use crate::sessions::{SignInLimits, SignInThrottle};
use crate::text::UiPolicy;
use crate::uow::UnitOfWork;
use crate::users::PasswordParams;
use crate::users::password::{self, Passwords};

/// The context of the services: the store, the repository storage, the event bus, the clock and the
/// instance parameters the services need. Built once at start by the wiring (`ferabido-cove`'s `app.rs`) with
/// [`Ctx::builder`] and passed by reference to every service. Cheap to clone.
#[derive(Clone)]
pub struct Ctx {
    inner: Arc<Inner>,
}

struct Inner {
    store: Store,
    repos: RepoStorage,
    base_url: RwLock<String>,
    ssh: RwLock<Option<crate::ssh_url::SshAdvertisement>>,
    instance_name: RwLock<String>,
    events: EventBus,
    clock: Arc<dyn Clock>,
    passwords: Passwords,
    settings: Settings,
    sign_ins: SignInThrottle,
    registrations: RegistrationThrottle,
    mail_throttle: crate::mail::MailThrottle,
    metadata_fetcher: Option<Arc<dyn ClientMetadataFetcher>>,
    mail: MailPolicy,
    ui: UiPolicy,
    external_http: Option<Arc<dyn crate::auth_sources::ExternalHttp>>,
    webhook_sender: Option<Arc<dyn crate::hooks::WebhookSender>>,
    lfs_transfer: Option<Arc<dyn crate::lfs::LfsTransfer>>,
    hook_policy: crate::hooks::HookPolicy,
    ssh_dialer: Option<Arc<dyn cove_git::SshDialer>>,
    mirror_policy: crate::mirrors::MirrorPolicy,
    ldap: Option<Arc<dyn crate::auth_sources::LdapConnector>>,
    smtp_auth: Option<Arc<dyn crate::auth_sources::SmtpAuthenticator>>,
    auth_caches: crate::auth_sources::Caches,
    last_commits: crate::last_commits::State,
    draft_prefixes: Vec<String>,
    protection: Arc<dyn crate::code_write::RefProtection>,
    started_at: Timestamp,
    fixed_settings: Vec<crate::system::FixedSetting>,
    operations_gate: tokio::sync::Mutex<()>,
    files: crate::attachments::Files,
    relay: Option<Arc<dyn crate::invalidation::InvalidationRelay>>,
    /// The public URL was given by the wiring (the configuration): the stored one does not replace it.
    base_url_pinned: bool,
}

/// A context that does not keep the instance alive: what the event subscribers hold, because the
/// context owns the event bus they are registered on ([`Ctx::downgrade`]).
#[derive(Clone)]
pub struct WeakCtx {
    inner: Weak<Inner>,
}

impl fmt::Debug for WeakCtx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WeakCtx").finish_non_exhaustive()
    }
}

impl WeakCtx {
    /// The context, unless it has been dropped.
    pub fn upgrade(&self) -> Option<Ctx> {
        self.inner.upgrade().map(|inner| Ctx { inner })
    }
}

impl fmt::Debug for Ctx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ctx")
            .field("store", &self.inner.store)
            .field("repos", &self.inner.repos)
            .field("base_url", &self.base_url())
            .field("instance_name", &self.instance_name())
            .field("events", &self.inner.events)
            .field("clock", &self.inner.clock)
            .field("passwords", &self.inner.passwords)
            .field("settings", &self.inner.settings)
            .field("sign_ins", &self.inner.sign_ins)
            .field("metadata_fetcher", &self.inner.metadata_fetcher.is_some())
            .finish()
    }
}

impl Ctx {
    /// Starts building a context on an open store.
    pub fn builder(store: Store) -> CtxBuilder {
        CtxBuilder {
            store,
            repos: None,
            base_url: None,
            fallback_base_url: None,
            ssh: None,
            events: EventBus::default(),
            clock: Arc::new(SystemClock),
            initial_password_params: PasswordParams::DEFAULT,
            metadata_fetcher: None,
            sign_in_limits: SignInLimits::default(),
            mail: MailPolicy::default(),
            ui: UiPolicy::default(),
            last_commits: crate::last_commits::LastCommitPolicy::default(),
            draft_prefixes: crate::pulls::DEFAULT_DRAFT_PREFIXES
                .iter()
                .map(|p| (*p).to_owned())
                .collect(),
            external_http: None,
            webhook_sender: None,
            lfs_transfer: None,
            hook_policy: crate::hooks::HookPolicy::default(),
            ssh_dialer: None,
            mirror_policy: crate::mirrors::MirrorPolicy::default(),
            ldap: None,
            smtp_auth: None,
            protection: None,
            fixed_settings: Vec::new(),
            object_store: None,
            attachment_policy: crate::attachments::AttachmentPolicy::default(),
            archive_policy: crate::archives::ArchivePolicy::default(),
            lfs_policy: crate::lfs::LfsPolicy::default(),
            relay: None,
        }
    }

    /// A handle that does not keep the context alive.
    pub fn downgrade(&self) -> WeakCtx {
        WeakCtx {
            inner: Arc::downgrade(&self.inner),
        }
    }

    /// The event bus (to wait for running subscribers at shutdown).
    pub fn events(&self) -> &EventBus {
        &self.inner.events
    }

    /// The current time of the context's clock.
    pub fn now(&self) -> Timestamp {
        self.inner.clock.now()
    }

    /// The data directory: the folder of the database file.
    pub fn data_dir(&self) -> std::path::PathBuf {
        self.inner
            .store
            .db_path()
            .parent()
            .map(ToOwned::to_owned)
            .unwrap_or_default()
    }

    /// The object store, the limits and the archive cache (E15).
    pub(crate) fn files(&self) -> &crate::attachments::Files {
        &self.inner.files
    }

    /// Held by repository maintenance and by backups while they run: the two exclude each other (a backup
    /// must not see a pack disappear), pushes are not affected.
    pub(crate) fn operations_gate(&self) -> &tokio::sync::Mutex<()> {
        &self.inner.operations_gate
    }

    /// The store. Only services use it; interfaces have no way to the database.
    pub(crate) fn store(&self) -> &Store {
        &self.inner.store
    }

    /// The password hasher with the instance's parameters.
    pub(crate) fn passwords(&self) -> &Passwords {
        &self.inner.passwords
    }

    /// Where the repositories live and the typed git operations on them.
    pub(crate) fn repos(&self) -> &RepoStorage {
        &self.inner.repos
    }

    /// The counters of the git executor: library calls started, running now, abandoned by a caller that
    /// went away (for metrics and for tests that check that work stops).
    pub fn git_stats(&self) -> cove_git::ExecutorStats {
        self.inner.repos.executor().stats()
    }

    /// How the instance sends e-mail (E13.3): whether it does at all, and the default language.
    pub fn mail_policy(&self) -> &MailPolicy {
        &self.inner.mail
    }

    /// The instance-wide defaults of the user interface (`ui.*`): the form of German.
    pub fn ui_policy(&self) -> &UiPolicy {
        &self.inner.ui
    }

    /// The largest upload in MiB (`limits.max_upload_size_mb`); 0: no limit.
    pub fn max_upload_size_mb(&self) -> u64 {
        self.instance().max_upload_size_mb
    }

    /// Whether the instance sends e-mail (`mail.enabled`). Without it nothing is queued and the pages for
    /// password reset and address verification are not offered.
    pub fn mail_enabled(&self) -> bool {
        self.inner.mail.enabled
    }

    /// The public URL of the instance, without a trailing `/` (clone URLs, links): the one the wiring
    /// gave, else the one the setup stored, else the wiring's fallback.
    pub fn base_url(&self) -> String {
        self.inner
            .base_url
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Where SSH is reachable (`None`: SSH is off).
    pub fn ssh_advertisement(&self) -> Option<crate::ssh_url::SshAdvertisement> {
        self.inner.ssh.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Tells the context where SSH is reachable, once the server is bound (the port may be chosen by the
    /// system when the configured one is 0). `None` switches the SSH URLs off.
    pub fn set_ssh_advertisement(&self, ad: Option<crate::ssh_url::SshAdvertisement>) {
        *self.inner.ssh.write().unwrap_or_else(|e| e.into_inner()) = ad;
    }

    /// The name of the instance, as the setup stored it ([`DEFAULT_INSTANCE_NAME`] before).
    pub fn instance_name(&self) -> String {
        self.inner
            .instance_name
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Tells the other processes that `kind` of the shared state changed (after the change is committed).
    /// Best effort: a failure is logged, the others catch up at their next reload. Without a relay this
    /// does nothing.
    pub(crate) async fn announce(&self, kind: &str) {
        if let Some(relay) = &self.inner.relay
            && let Err(error) = relay.publish(kind).await
        {
            tracing::warn!(%error, kind, "cannot announce a change to the other processes");
        }
    }

    /// Reloads what is cached from the database after another process changed it.
    pub(crate) async fn reload(&self, kind: &str) -> Result<(), CtxError> {
        use crate::invalidation::{ALL, IDENTITY, SETTINGS};
        if kind == SETTINGS || kind == ALL {
            self.inner
                .settings
                .set_all(instance::load(&self.inner.store).await?);
        }
        if kind == IDENTITY || kind == ALL {
            let name = meta::get(self.inner.store.reader(), crate::setup::NAME_KEY).await?;
            let url = if self.inner.base_url_pinned {
                None
            } else {
                meta::get(self.inner.store.reader(), crate::setup::BASE_URL_KEY).await?
            };
            self.set_identity(name.as_deref(), url.as_deref());
        }
        Ok(())
    }

    /// Replaces the identity after the setup stored it.
    pub(crate) fn set_identity(&self, name: Option<&str>, base_url: Option<&str>) {
        if let Some(name) = name {
            *self
                .inner
                .instance_name
                .write()
                .unwrap_or_else(|e| e.into_inner()) = name.to_owned();
        }
        if let Some(url) = base_url {
            *self.inner.base_url.write().unwrap_or_else(|e| e.into_inner()) = url.to_owned();
        }
    }

    /// The current instance settings.
    pub(crate) fn instance(&self) -> InstanceSettings {
        self.inner.settings.get()
    }

    /// The counters of failed sign-ins.
    pub(crate) fn sign_ins(&self) -> &SignInThrottle {
        &self.inner.sign_ins
    }

    /// The counters of client registrations.
    pub(crate) fn registrations(&self) -> &RegistrationThrottle {
        &self.inner.registrations
    }

    /// The HTTP client of the authentication sources, when the wiring supplied one.
    pub(crate) fn external_http(&self) -> Option<&Arc<dyn crate::auth_sources::ExternalHttp>> {
        self.inner.external_http.as_ref()
    }

    /// The sender of webhook requests, when the wiring supplied one.
    pub(crate) fn webhook_sender(&self) -> Option<&Arc<dyn crate::hooks::WebhookSender>> {
        self.inner.webhook_sender.as_ref()
    }

    /// The HTTP of Git LFS transfers with other servers (E19.5), when the wiring supplies one.
    pub(crate) fn lfs_transfer(&self) -> Option<&Arc<dyn crate::lfs::LfsTransfer>> {
        self.inner.lfs_transfer.as_ref()
    }

    /// The SSH client of push mirrors, when the wiring supplied one.
    pub(crate) fn ssh_dialer(&self) -> Option<&Arc<dyn cove_git::SshDialer>> {
        self.inner.ssh_dialer.as_ref()
    }

    /// The intervals and the time limit of mirrors and imports.
    pub(crate) fn mirror_policy(&self) -> crate::mirrors::MirrorPolicy {
        self.inner.mirror_policy
    }

    /// How webhooks are delivered (timeout, attempts).
    pub(crate) fn hook_policy(&self) -> crate::hooks::HookPolicy {
        self.inner.hook_policy
    }

    /// The LDAP connector of the authentication sources, when the wiring supplied one.
    pub(crate) fn ldap(&self) -> Option<&Arc<dyn crate::auth_sources::LdapConnector>> {
        self.inner.ldap.as_ref()
    }

    /// The SMTP authenticator of the authentication sources, when the wiring supplied one.
    pub(crate) fn smtp_auth(&self) -> Option<&Arc<dyn crate::auth_sources::SmtpAuthenticator>> {
        self.inner.smtp_auth.as_ref()
    }

    /// The caches of discovery documents and key sets.
    pub(crate) fn protection(&self) -> &Arc<dyn crate::code_write::RefProtection> {
        &self.inner.protection
    }

    /// When the context was built (the start of the instance).
    pub fn started_at(&self) -> Timestamp {
        self.inner.started_at
    }

    /// The settings the operator fixed at start (configuration file, environment, flags), as the
    /// administration shows them ([`crate::system`]).
    pub(crate) fn fixed_settings(&self) -> &[crate::system::FixedSetting] {
        &self.inner.fixed_settings
    }

    /// The title prefixes (case-insensitive) that make a pull request a draft.
    pub fn draft_prefixes(&self) -> &[String] {
        &self.inner.draft_prefixes
    }

    pub(crate) fn last_commits_state(&self) -> &crate::last_commits::State {
        &self.inner.last_commits
    }

    pub(crate) fn auth_caches(&self) -> &crate::auth_sources::Caches {
        &self.inner.auth_caches
    }

    /// The limits of the mail anonymous callers can cause (password reset requests).
    pub(crate) fn mail_throttle(&self) -> &crate::mail::MailThrottle {
        &self.inner.mail_throttle
    }

    /// Fetches client metadata documents, when the wiring supplied a fetcher.
    pub(crate) fn client_metadata_fetcher(&self) -> Option<&Arc<dyn ClientMetadataFetcher>> {
        self.inner.metadata_fetcher.as_ref()
    }

    /// The instance settings in memory, for their service.
    pub(crate) fn settings(&self) -> &Settings {
        &self.inner.settings
    }

    /// Starts the unit of work of a command by `actor`: a write transaction (waiting while another is
    /// open) whose events are delivered after its commit. The command's time is read from the clock now.
    pub(crate) async fn write(&self, actor: &Actor) -> Result<UnitOfWork, StoreError> {
        let tx = self.inner.store.write().await?;
        Ok(UnitOfWork::new(
            tx,
            actor.reference(),
            self.now(),
            self.inner.events.clone(),
        ))
    }
}

/// The name of an instance whose setup stored none.
pub const DEFAULT_INSTANCE_NAME: &str = "ferabido-cove";

/// The base URL when nothing gives one.
const DEFAULT_BASE_URL: &str = "http://localhost:3000";

/// Builds a [`Ctx`]; from [`Ctx::builder`].
pub struct CtxBuilder {
    store: Store,
    repos: Option<RepoStorage>,
    base_url: Option<String>,
    fallback_base_url: Option<String>,
    ssh: Option<crate::ssh_url::SshAdvertisement>,
    events: EventBus,
    clock: Arc<dyn Clock>,
    initial_password_params: PasswordParams,
    metadata_fetcher: Option<Arc<dyn ClientMetadataFetcher>>,
    sign_in_limits: SignInLimits,
    mail: MailPolicy,
    ui: UiPolicy,
    last_commits: crate::last_commits::LastCommitPolicy,
    draft_prefixes: Vec<String>,
    external_http: Option<Arc<dyn crate::auth_sources::ExternalHttp>>,
    webhook_sender: Option<Arc<dyn crate::hooks::WebhookSender>>,
    lfs_transfer: Option<Arc<dyn crate::lfs::LfsTransfer>>,
    hook_policy: crate::hooks::HookPolicy,
    ssh_dialer: Option<Arc<dyn cove_git::SshDialer>>,
    mirror_policy: crate::mirrors::MirrorPolicy,
    ldap: Option<Arc<dyn crate::auth_sources::LdapConnector>>,
    smtp_auth: Option<Arc<dyn crate::auth_sources::SmtpAuthenticator>>,
    protection: Option<Arc<dyn crate::code_write::RefProtection>>,
    fixed_settings: Vec<crate::system::FixedSetting>,
    object_store: Option<Arc<dyn crate::attachments::ObjectStore>>,
    attachment_policy: crate::attachments::AttachmentPolicy,
    archive_policy: crate::archives::ArchivePolicy,
    lfs_policy: crate::lfs::LfsPolicy,
    relay: Option<Arc<dyn crate::invalidation::InvalidationRelay>>,
}

impl fmt::Debug for CtxBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CtxBuilder").finish_non_exhaustive()
    }
}

impl CtxBuilder {
    /// Where the repositories live (`repos/` and `trash/` of the data directory) and the git executor
    /// they are operated through. Default: `repos/` and `trash/` next to the database file, with an
    /// executor of default size.
    pub fn repositories(mut self, repos: RepoStorage) -> Self {
        self.repos = Some(repos);
        self
    }

    /// The public URL of the instance, for clone URLs and links (default `http://localhost:3000`). A
    /// trailing `/` is removed.
    pub fn base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = Some(url.into());
        self
    }

    /// The public URL to use when no [`base_url`](Self::base_url) is given and the setup stored none (for
    /// example one derived from the listen address).
    pub fn fallback_base_url(mut self, url: impl Into<String>) -> Self {
        self.fallback_base_url = Some(url.into());
        self
    }

    /// Where SSH is reachable, for the SSH clone URLs (default: nowhere, the URLs are empty).
    pub fn ssh_advertisement(mut self, ad: crate::ssh_url::SshAdvertisement) -> Self {
        self.ssh = Some(ad);
        self
    }

    /// The event bus with the subscribers registered at start (default: no subscribers).
    pub fn events(mut self, events: EventBus) -> Self {
        self.events = events;
        self
    }

    /// The clock (default: the system clock). Tests pass a [`ManualClock`](crate::ManualClock).
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// The password hashing parameters a new instance starts with (default
    /// [`PasswordParams::DEFAULT`]). Used only when the database has none yet; afterwards the stored ones
    /// apply. Tests pass cheap ones.
    pub fn initial_password_params(mut self, params: PasswordParams) -> Self {
        self.initial_password_params = params;
        self
    }

    /// How client ID metadata documents are fetched (MCP authorization, E03.15). Without one, a `client_id`
    /// that is a URL is an unknown client. The fetcher must protect against server-side request forgery
    /// (see [`ClientMetadataFetcher`]).
    pub fn client_metadata_fetcher(mut self, fetcher: Arc<dyn ClientMetadataFetcher>) -> Self {
        self.metadata_fetcher = Some(fetcher);
        self
    }

    /// The limits of the failed sign-in throttle (default [`SignInLimits::default`]).
    pub fn sign_in_limits(mut self, limits: SignInLimits) -> Self {
        self.sign_in_limits = limits;
        self
    }

    /// How the instance sends e-mail (default: it does not).
    pub fn mail(mut self, policy: MailPolicy) -> Self {
        self.mail = policy;
        self
    }

    /// The instance-wide defaults of the user interface (default: the language's own default form).
    pub fn ui(mut self, policy: UiPolicy) -> Self {
        self.ui = policy;
        self
    }

    /// The last-commit cache: its size cap and time budgets (default: 256 MiB, 150 ms, 120 s).
    pub fn last_commits(mut self, policy: crate::last_commits::LastCommitPolicy) -> Self {
        self.last_commits = policy;
        self
    }

    /// Where attachments and release files are kept (default: the directory `attachments/` of the data
    /// directory). Another back end (S3, M47) implements [`ObjectStore`](crate::attachments::ObjectStore).
    pub fn object_store(mut self, store: Arc<dyn crate::attachments::ObjectStore>) -> Self {
        self.object_store = Some(store);
        self
    }

    /// What may be attached to issues and comments, and how many files (default: Gitea's list of types).
    pub fn attachment_policy(mut self, policy: crate::attachments::AttachmentPolicy) -> Self {
        self.attachment_policy = policy;
        self
    }

    /// The archive cache: its directory and its size caps (default: `cache/archives/` of the data
    /// directory, 1 GiB in all, 512 MiB per archive).
    pub fn archive_policy(mut self, policy: crate::archives::ArchivePolicy) -> Self {
        self.archive_policy = policy;
        self
    }

    /// The limits of Git LFS (default: on, no object limit, no quota, tokens live 15 minutes).
    pub fn lfs_policy(mut self, policy: crate::lfs::LfsPolicy) -> Self {
        self.lfs_policy = policy;
        self
    }

    /// The settings fixed at start, for the read-only part of the administration pages (default: none).
    pub fn fixed_settings(mut self, settings: Vec<crate::system::FixedSetting>) -> Self {
        self.fixed_settings = settings;
        self
    }

    /// The title prefixes that make a pull request a draft (default: `WIP:` and `[WIP]`, as Gitea). Compared
    /// case-insensitively; blank entries are dropped.
    pub fn draft_prefixes(mut self, prefixes: Vec<String>) -> Self {
        self.draft_prefixes = prefixes
            .into_iter()
            .map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty())
            .collect();
        self
    }

    /// The HTTP client of the authentication sources (OpenID Connect discovery, token exchange, userinfo).
    /// Without one, testing a source and signing in through one fail with `no_http_client`.
    pub fn external_http(mut self, http: Arc<dyn crate::auth_sources::ExternalHttp>) -> Self {
        self.external_http = Some(http);
        self
    }

    /// The HTTP client of Git LFS transfers with other servers (mirrors, imports). Without one, objects are
    /// not transferred.
    pub fn lfs_transfer(mut self, transfer: Arc<dyn crate::lfs::LfsTransfer>) -> Self {
        self.lfs_transfer = Some(transfer);
        self
    }

    /// The sender of webhook requests. Without one, hooks can be made but nothing is delivered (the jobs
    /// fail as permanent errors).
    pub fn webhook_sender(mut self, sender: Arc<dyn crate::hooks::WebhookSender>) -> Self {
        self.webhook_sender = Some(sender);
        self
    }

    /// The SSH client of push mirrors (and the generator of their key pairs). Without one, `ssh://` push
    /// mirrors are refused.
    pub fn ssh_dialer(mut self, dialer: Arc<dyn cove_git::SshDialer>) -> Self {
        self.ssh_dialer = Some(dialer);
        self
    }

    /// The intervals and the time limit of mirrors and imports.
    pub fn mirror_policy(mut self, policy: crate::mirrors::MirrorPolicy) -> Self {
        self.mirror_policy = policy;
        self
    }

    /// The timeout and the number of attempts of webhook deliveries.
    pub fn hook_policy(mut self, policy: crate::hooks::HookPolicy) -> Self {
        self.hook_policy = policy;
        self
    }

    /// The connector of LDAP sources. Without one, testing an LDAP source fails with `no_directory_client` and
    /// signing in through one does not work.
    pub fn ldap_connector(mut self, connector: Arc<dyn crate::auth_sources::LdapConnector>) -> Self {
        self.ldap = Some(connector);
        self
    }

    /// The SMTP authenticator of SMTP sources (see [`ldap_connector`](Self::ldap_connector)).
    pub fn smtp_authenticator(mut self, auth: Arc<dyn crate::auth_sources::SmtpAuthenticator>) -> Self {
        self.smtp_auth = Some(auth);
        self
    }

    /// The protection rules the writing code services consult before they change a reference
    /// ([`crate::code_write::RefProtection`]). Default: every change is allowed.
    pub fn ref_protection(mut self, protection: Arc<dyn crate::code_write::RefProtection>) -> Self {
        self.protection = Some(protection);
        self
    }

    /// The relay that tells the other processes on this database what changed, and this process what they
    /// changed (docs/dev/multi-process.md). Without one the context assumes it is the only process.
    pub fn invalidation_relay(mut self, relay: Arc<dyn crate::invalidation::InvalidationRelay>) -> Self {
        self.relay = Some(relay);
        self
    }

    /// Builds the context. Reads the instance parameters the services need from the database, storing
    /// the initial ones on a new instance.
    pub async fn build(self) -> Result<Ctx, CtxError> {
        let now = self.clock.now();
        let params =
            password::load_params(&self.store, self.initial_password_params, self.clock.now()).await?;
        let settings = instance::load(&self.store).await?;
        let repos = self.repos.unwrap_or_else(|| {
            let data = self
                .store
                .db_path()
                .parent()
                .map(ToOwned::to_owned)
                .unwrap_or_default();
            RepoStorage::new(GitExecutor::default(), data.join("repos"), data.join("trash"))
        });
        let data_dir = self
            .store
            .db_path()
            .parent()
            .map(ToOwned::to_owned)
            .unwrap_or_default();
        let object_store = self.object_store.unwrap_or_else(|| {
            Arc::new(crate::attachments::LocalObjectStore::new(
                data_dir.join("attachments"),
            ))
        });
        let mut archive_policy = self.archive_policy;
        if archive_policy.directory.as_os_str().is_empty() {
            archive_policy.directory = data_dir.join("cache").join("archives");
        }
        let files = crate::attachments::Files::new(
            object_store,
            self.attachment_policy,
            archive_policy,
            self.lfs_policy,
        );
        let stored_url = meta::get(self.store.reader(), crate::setup::BASE_URL_KEY).await?;
        let instance_name = meta::get(self.store.reader(), crate::setup::NAME_KEY)
            .await?
            .unwrap_or_else(|| DEFAULT_INSTANCE_NAME.to_owned());
        let base_url_pinned = self.base_url.is_some();
        let base_url = self
            .base_url
            .or(stored_url)
            .or(self.fallback_base_url)
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_owned())
            .trim_end_matches('/')
            .to_owned();
        let relay = self.relay.clone();
        let ctx = Ctx {
            inner: Arc::new(Inner {
                store: self.store,
                repos,
                base_url: RwLock::new(base_url),
                ssh: RwLock::new(self.ssh),
                instance_name: RwLock::new(instance_name),
                events: self.events,
                clock: self.clock,
                passwords: Passwords::new(params),
                settings: Settings::new(settings),
                sign_ins: SignInThrottle::new(self.sign_in_limits),
                registrations: RegistrationThrottle::default(),
                mail_throttle: crate::mail::MailThrottle::default(),
                metadata_fetcher: self.metadata_fetcher,
                mail: self.mail,
                ui: self.ui,
                external_http: self.external_http,
                webhook_sender: self.webhook_sender,
                lfs_transfer: self.lfs_transfer,
                hook_policy: self.hook_policy,
                ssh_dialer: self.ssh_dialer,
                mirror_policy: self.mirror_policy,
                ldap: self.ldap,
                smtp_auth: self.smtp_auth,
                auth_caches: crate::auth_sources::Caches::default(),
                last_commits: crate::last_commits::State::new(self.last_commits),
                draft_prefixes: self.draft_prefixes,
                protection: self
                    .protection
                    .unwrap_or_else(|| Arc::new(crate::code_write::AllowAll)),
                started_at: now,
                fixed_settings: self.fixed_settings,
                operations_gate: tokio::sync::Mutex::new(()),
                files,
                relay: self.relay,
                base_url_pinned,
            }),
        };
        if let Some(relay) = relay {
            crate::invalidation::listen(&ctx, relay);
        }
        Ok(ctx)
    }
}

/// Why the context could not be built at start.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CtxError {
    /// The database failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// An instance setting stored in the database cannot be read or is out of range.
    #[error("the instance setting {key} in the database is invalid")]
    InvalidSetting {
        /// The `meta` key.
        key: &'static str,
    },
    /// A setting of the instance (not stored in the database) cannot be used, for example the object
    /// store.
    #[error("invalid configuration: {0}")]
    Config(String),
}
