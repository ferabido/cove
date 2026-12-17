//! The settings of signed commits (E20.5, E20.6): the trust model, the rule for signing with the instance's
//! key, and the instance key itself.
//!
//! Stored in the `meta` table (`signing.*`); only administrators change them. The instance key is an Ed25519
//! SSH key made on first use from random bytes of the system; its seed stays in the database and is never
//! returned. The public key is published ([`instance_signing_key`]).

use cove_store::meta;
use cove_store::signing as store;
use serde::{Deserialize, Serialize};
use ssh_key::private::{Ed25519Keypair, KeypairData};
use ssh_key::{HashAlg, LineEnding, PrivateKey, SshSig};

use crate::actor::{Access, Actor};
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::instance::administer;

const TRUST_KEY: &str = "signing.trust_model";
const RULE_KEY: &str = "signing.instance_rule";
const SEED_KEY: &str = "signing.instance_key_seed";
const NAMESPACE: &str = "git";

/// Which signatures count as verified.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustModel {
    /// A valid signature of any registered key of an active user (the default).
    #[default]
    Collaborator,
    /// Additionally the committer's address must be a verified address of the key's owner.
    Committer,
}

impl TrustModel {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "collaborator" => Some(Self::Collaborator),
            "committer" => Some(Self::Committer),
            _ => None,
        }
    }
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Collaborator => "collaborator",
            Self::Committer => "committer",
        }
    }
}

/// When the instance signs the commits it creates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceRule {
    /// Never (the default).
    #[default]
    Never,
    /// Every commit the server creates.
    Always,
    /// Commits made on behalf of a user who has a verified e-mail address.
    VerifiedUsers,
}

impl InstanceRule {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "never" => Some(Self::Never),
            "always" => Some(Self::Always),
            "verified_users" => Some(Self::VerifiedUsers),
            _ => None,
        }
    }
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Never => "never",
            Self::Always => "always",
            Self::VerifiedUsers => "verified_users",
        }
    }
}

/// The settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct SigningSettings {
    /// The trust model.
    pub trust_model: TrustModel,
    /// The rule for the instance's own signatures.
    pub instance_rule: InstanceRule,
}

/// Input of [`update_signing_settings`]: fields left `None` stay.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct UpdateSigningSettings {
    /// The trust model.
    #[serde(default)]
    pub trust_model: Option<TrustModel>,
    /// The rule for the instance's own signatures.
    #[serde(default)]
    pub instance_rule: Option<InstanceRule>,
}

pub(crate) async fn load(ctx: &Ctx) -> Result<SigningSettings, Error> {
    let reader = ctx.store().reader();
    let trust = meta::get(reader, TRUST_KEY)
        .await?
        .and_then(|v| TrustModel::parse(&v));
    let rule = meta::get(reader, RULE_KEY)
        .await?
        .and_then(|v| InstanceRule::parse(&v));
    Ok(SigningSettings {
        trust_model: trust.unwrap_or_default(),
        instance_rule: rule.unwrap_or_default(),
    })
}

/// The settings. Administrators and `System`.
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub async fn get_signing_settings(ctx: &Ctx, actor: &Actor) -> Result<SigningSettings, Error> {
    administer(actor, Access::Read)?;
    load(ctx).await
}

/// Changes the settings; a new trust model makes cached verifications stale.
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub async fn update_signing_settings(
    ctx: &Ctx,
    actor: &Actor,
    input: UpdateSigningSettings,
) -> Result<SigningSettings, Error> {
    administer(actor, Access::Write)?;
    let mut v = Validation::new();
    v.check(
        "settings",
        if input.trust_model.is_some() || input.instance_rule.is_some() {
            Ok(())
        } else {
            Err(codes::REQUIRED)
        },
    );
    v.finish()?;
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    if let Some(model) = input.trust_model {
        meta::set(uow.tx(), TRUST_KEY, model.as_str(), now).await?;
        store::bump_key_set_version(uow.tx(), now).await?;
    }
    if let Some(rule) = input.instance_rule {
        meta::set(uow.tx(), RULE_KEY, rule.as_str(), now).await?;
        if rule != InstanceRule::Never && meta::get(uow.tx(), SEED_KEY).await?.is_none() {
            meta::set(uow.tx(), SEED_KEY, &new_seed()?, now).await?;
            store::bump_key_set_version(uow.tx(), now).await?;
        }
    }
    uow.commit().await?;
    load(ctx).await
}

fn new_seed() -> Result<String, Error> {
    use base64ct::{Base64, Encoding};
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|_| Error::Internal)?;
    Ok(Base64::encode_string(&seed))
}

/// The public part of the instance key, published for verifying the commits the server signed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct InstanceSigningKey {
    /// The public key line (`ssh-ed25519 AAAA... cove-instance`).
    pub public_key: String,
    /// The SHA-256 fingerprint.
    pub fingerprint: String,
    /// A line for git's `gpg.ssh.allowedSignersFile`.
    pub allowed_signers: String,
    /// The rule in force.
    pub rule: InstanceRule,
}

fn private_key(seed_b64: &str) -> Result<PrivateKey, Error> {
    use base64ct::{Base64, Encoding};
    let bytes = Base64::decode_vec(seed_b64).map_err(|_| Error::Internal)?;
    let seed: [u8; 32] = bytes.try_into().map_err(|_| Error::Internal)?;
    PrivateKey::new(
        KeypairData::Ed25519(Ed25519Keypair::from_seed(&seed)),
        "cove-instance",
    )
    .map_err(|_| Error::Internal)
}

/// The instance key, made when it does not exist yet.
pub(crate) async fn instance_key(ctx: &Ctx) -> Result<PrivateKey, Error> {
    if let Some(seed) = meta::get(ctx.store().reader(), SEED_KEY).await? {
        return private_key(&seed);
    }
    let mut tx = ctx.store().write().await?;
    let seed = match meta::get(&mut tx, SEED_KEY).await? {
        Some(seed) => seed,
        None => {
            let seed = new_seed()?;
            let now = ctx.now();
            meta::set(&mut tx, SEED_KEY, &seed, now).await?;
            store::bump_key_set_version(&mut tx, now).await?;
            seed
        }
    };
    tx.commit().await.map_err(Error::from)?;
    private_key(&seed)
}

/// The public key of the instance, for everyone (it is public by nature). Made on first use.
pub async fn instance_signing_key(ctx: &Ctx) -> Result<InstanceSigningKey, Error> {
    let key = instance_key(ctx).await?;
    let public = key.public_key();
    let line = public.to_openssh().map_err(|_| Error::Internal)?;
    let rule = load(ctx).await?.instance_rule;
    let domain = ctx.instance_name();
    let principal: String = domain
        .chars()
        .map(|c| if c.is_whitespace() { '-' } else { c })
        .collect();
    Ok(InstanceSigningKey {
        fingerprint: public.fingerprint(HashAlg::Sha256).to_string(),
        allowed_signers: format!("{principal} {line}"),
        public_key: line,
        rule,
    })
}

/// The fingerprint of the instance key if it exists (never makes one).
pub(crate) async fn instance_fingerprint(ctx: &Ctx) -> Result<Option<String>, Error> {
    match meta::get(ctx.store().reader(), SEED_KEY).await? {
        Some(seed) => Ok(Some(
            private_key(&seed)?
                .public_key()
                .fingerprint(HashAlg::Sha256)
                .to_string(),
        )),
        None => Ok(None),
    }
}

/// Signs `payload` as `git -c gpg.format=ssh` does (namespace `git`, SHA-512) and returns the armored text.
pub(crate) fn sign_with(key: &PrivateKey, payload: &[u8]) -> Result<Vec<u8>, String> {
    let sig = SshSig::sign(key, NAMESPACE, HashAlg::Sha512, payload).map_err(|e| e.to_string())?;
    sig.to_pem(LineEnding::LF)
        .map(String::into_bytes)
        .map_err(|e| e.to_string())
}

/// Storage whose commits carry the instance's signature when the rule says so for `actor`; otherwise the
/// plain storage. Falls back to the plain storage when the key cannot be made (and logs it).
pub(crate) async fn signing_storage(ctx: &Ctx, actor: &Actor) -> cove_git::RepoStorage {
    let plain = ctx.repos().clone();
    let settings = match load(ctx).await {
        Ok(s) => s,
        Err(_) => return plain,
    };
    let wanted = match settings.instance_rule {
        InstanceRule::Never => false,
        InstanceRule::Always => true,
        InstanceRule::VerifiedUsers => match actor.user_id() {
            Some(user) => store::verified_addresses(ctx.store().reader(), user)
                .await
                .map(|a| !a.is_empty())
                .unwrap_or(false),
            None => false,
        },
    };
    if !wanted {
        return plain;
    }
    match instance_key(ctx).await {
        Ok(key) => plain.with_signer(std::sync::Arc::new(move |payload: &[u8]| {
            sign_with(&key, payload)
        })),
        Err(error) => {
            tracing::warn!(%error, "cannot make the instance signing key; commits stay unsigned");
            plain
        }
    }
}
