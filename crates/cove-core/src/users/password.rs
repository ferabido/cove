//! Passwords: Argon2id hashes with per-instance parameters, the length rules and the offline check
//! against common passwords (E04.1).
//!
//! - The parameters of the instance are stored in the `meta` table under [`PARAMS_KEY`] and loaded when
//!   the context is built. A new instance stores [`PasswordParams::DEFAULT`] (or the builder's initial
//!   parameters). A hash made with other parameters is replaced at the next successful sign-in.
//! - Hashing and verifying run on the blocking pool, at most one per CPU at a time.
//! - Verifying for an unknown user (or one without a password) runs against a dummy hash with the current
//!   parameters, so the work does not reveal whether the user exists. The dummy is made without hashing:
//!   random salt, random output, the current parameters.

use std::collections::HashSet;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, RwLock};

use argon2::password_hash::phc::{Output, ParamsString, PasswordHash, Salt};
use argon2::{ARGON2ID_IDENT, Algorithm, Argon2, PasswordHasher, PasswordVerifier, Version};
use cove_store::{Store, Timestamp, meta};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use crate::ctx::CtxError;
use crate::error::{Error, Validation, codes};

/// The `meta` key of the instance's hashing parameters, value like `m=19456,t=2,p=1`.
pub(crate) const PARAMS_KEY: &str = "password_hash.params";

/// The shortest password, in characters.
pub const PASSWORD_MIN_LEN: usize = 8;
/// The longest password, in characters (Gitea: `MaxSize(255)`, see THIRD-PARTY-NOTICES.md).
pub const PASSWORD_MAX_LEN: usize = 255;

/// The longest password `authenticate` hashes at all, in bytes (four bytes per character at most):
/// longer input cannot match a stored password and is refused without work.
pub(crate) const PASSWORD_MAX_BYTES: usize = PASSWORD_MAX_LEN * 4;

/// Passwords from the 10,000 most common ones of SecLists (MIT, see THIRD-PARTY-NOTICES.md), only those of
/// at least [`PASSWORD_MIN_LEN`] characters (shorter ones are refused anyway), lowercase, sorted.
static COMMON_PASSWORDS: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| include_str!("../../data/common-passwords.txt").lines().collect());

/// A password as given by a person. It is never shown: `Debug` prints `Password(***)`, and it has no
/// `Display` and no `Serialize`.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct Password(String);

impl Password {
    /// Wraps a password.
    pub fn new(password: impl Into<String>) -> Self {
        Self(password.into())
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password(***)")
    }
}

impl From<String> for Password {
    fn from(password: String) -> Self {
        Self(password)
    }
}

impl From<&str> for Password {
    fn from(password: &str) -> Self {
        Self(password.to_owned())
    }
}

/// Checks a new password: length and the list of common passwords (compared without regard to case).
pub(crate) fn check_password(password: &Password) -> Result<(), &'static str> {
    let text = password.expose();
    let len = text.chars().count();
    if len < PASSWORD_MIN_LEN {
        return Err(codes::TOO_SHORT);
    }
    if len > PASSWORD_MAX_LEN {
        return Err(codes::TOO_LONG);
    }
    if COMMON_PASSWORDS.contains(text) || COMMON_PASSWORDS.contains(text.to_lowercase().as_str()) {
        return Err(codes::TOO_COMMON);
    }
    Ok(())
}

/// The Argon2id parameters of the instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PasswordParams {
    /// Memory per hash in KiB (Argon2 `m`).
    pub memory_kib: u32,
    /// Passes over the memory (Argon2 `t`).
    pub iterations: u32,
    /// Lanes (Argon2 `p`).
    pub parallelism: u32,
}

impl PasswordParams {
    /// OWASP's recommendation for Argon2id: 19 MiB, 2 passes, 1 lane.
    pub const DEFAULT: PasswordParams = PasswordParams {
        memory_kib: 19 * 1024,
        iterations: 2,
        parallelism: 1,
    };

    /// The most memory per hash an administrator may set: 1 GiB.
    pub const MAX_MEMORY_KIB: u32 = 1024 * 1024;
    /// The most passes an administrator may set.
    pub const MAX_ITERATIONS: u32 = 100;
    /// The most lanes an administrator may set.
    pub const MAX_PARALLELISM: u32 = 16;

    /// Checks the bounds: each value from 1 to its maximum, and at least 8 KiB of memory per lane (an
    /// Argon2 rule).
    pub(crate) fn validate(&self) -> Result<(), Error> {
        let mut v = Validation::new();
        let within = |value: u32, max: u32| {
            if (1..=max).contains(&value) {
                Ok(())
            } else {
                Err(codes::OUT_OF_RANGE)
            }
        };
        v.check(
            "memory_kib",
            within(self.memory_kib, Self::MAX_MEMORY_KIB).and_then(|()| {
                if self.memory_kib >= 8 * self.parallelism {
                    Ok(())
                } else {
                    Err(codes::OUT_OF_RANGE)
                }
            }),
        );
        v.check("iterations", within(self.iterations, Self::MAX_ITERATIONS));
        v.check("parallelism", within(self.parallelism, Self::MAX_PARALLELISM));
        v.finish()
    }

    fn to_argon2(self) -> Result<argon2::Params, argon2::Error> {
        argon2::Params::new(self.memory_kib, self.iterations, self.parallelism, None)
    }

    fn from_argon2(params: &argon2::Params) -> Self {
        Self {
            memory_kib: params.m_cost(),
            iterations: params.t_cost(),
            parallelism: params.p_cost(),
        }
    }

    /// The stored form: `m=19456,t=2,p=1`.
    pub(crate) fn to_meta(self) -> String {
        format!(
            "m={},t={},p={}",
            self.memory_kib, self.iterations, self.parallelism
        )
    }

    pub(crate) fn from_meta(text: &str) -> Option<Self> {
        let mut values = [None; 3];
        for item in text.split(',') {
            let (key, value) = item.split_once('=')?;
            let slot = match key {
                "m" => 0,
                "t" => 1,
                "p" => 2,
                _ => return None,
            };
            values[slot] = Some(value.parse().ok()?);
        }
        let params = Self {
            memory_kib: values[0]?,
            iterations: values[1]?,
            parallelism: values[2]?,
        };
        params.validate().ok().map(|()| params)
    }
}

/// Reads the instance's parameters; a new instance stores `initial` first.
pub(crate) async fn load_params(
    store: &Store,
    initial: PasswordParams,
    now: Timestamp,
) -> Result<PasswordParams, CtxError> {
    let invalid = || CtxError::InvalidSetting { key: PARAMS_KEY };
    if let Some(text) = meta::get(store.reader(), PARAMS_KEY).await? {
        return PasswordParams::from_meta(&text).ok_or_else(invalid);
    }
    initial.validate().map_err(|_| invalid())?;
    let mut tx = store.write().await?;
    meta::set(&mut tx, PARAMS_KEY, &initial.to_meta(), now).await?;
    tx.commit().await?;
    Ok(initial)
}

/// The outcome of a verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verified {
    /// The password matches; `rehash` when the stored hash was made with other parameters.
    Match { rehash: bool },
    /// It does not match, or there was no stored hash to match.
    Mismatch,
}

/// The hashing work done so far, for tests that check that the work does not depend on whether a user
/// exists.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Work {
    /// Hashes made.
    pub hashes: u64,
    /// Verifications run (each one Argon2 computation).
    pub verifications: u64,
    /// The parameters of the last verification's hash.
    pub last_verified: Option<PasswordParams>,
}

/// The password hasher of a context.
pub(crate) struct Passwords {
    state: RwLock<State>,
    permits: Semaphore,
    hashes: AtomicU64,
    verifications: AtomicU64,
    last_verified: Mutex<Option<PasswordParams>>,
}

struct State {
    params: PasswordParams,
    /// A PHC string with the current parameters, a random salt and a random output.
    dummy: Arc<str>,
}

impl fmt::Debug for Passwords {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Passwords")
            .field("params", &self.params())
            .finish_non_exhaustive()
    }
}

impl Passwords {
    pub(crate) fn new(params: PasswordParams) -> Self {
        let cpus = std::thread::available_parallelism().map_or(1, usize::from);
        Self {
            state: RwLock::new(State {
                params,
                dummy: dummy_hash(params).into(),
            }),
            permits: Semaphore::new(cpus),
            hashes: AtomicU64::new(0),
            verifications: AtomicU64::new(0),
            last_verified: Mutex::new(None),
        }
    }

    /// The current parameters.
    pub(crate) fn params(&self) -> PasswordParams {
        self.state.read().unwrap_or_else(|e| e.into_inner()).params
    }

    /// Switches to new parameters (after they were stored).
    pub(crate) fn set_params(&self, params: PasswordParams) {
        let dummy = dummy_hash(params).into();
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        *state = State { params, dummy };
    }

    #[cfg(test)]
    pub(crate) fn work(&self) -> Work {
        Work {
            hashes: self.hashes.load(Ordering::SeqCst),
            verifications: self.verifications.load(Ordering::SeqCst),
            last_verified: *self.last_verified.lock().unwrap_or_else(|e| e.into_inner()),
        }
    }

    /// Hashes a password with the current parameters: a PHC string.
    pub(crate) async fn hash(&self, password: &Password) -> Result<String, Error> {
        let params = self.params();
        let mut salt = [0u8; 16];
        getrandom::fill(&mut salt).map_err(|error| {
            tracing::error!(%error, "no randomness for a password salt");
            Error::Internal
        })?;
        let password = password.clone();
        let hashed = self
            .blocking(move || {
                let params = params.to_argon2().map_err(|e| e.to_string())?;
                let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
                let hash = argon2
                    .hash_password_with_salt(password.expose().as_bytes(), &salt)
                    .map_err(|e| e.to_string())?;
                Ok::<_, String>(hash.to_string())
            })
            .await?;
        self.hashes.fetch_add(1, Ordering::SeqCst);
        hashed.map_err(|error| {
            tracing::error!(error, "password hashing failed");
            Error::Internal
        })
    }

    /// Verifies a password against a stored PHC string, or against the dummy hash when there is none (an
    /// unknown user, a user without a password), so the work is the same either way. A stored hash that
    /// cannot be read is logged and treated as missing.
    pub(crate) async fn verify(&self, password: &Password, stored: Option<&str>) -> Result<Verified, Error> {
        let (current, dummy) = {
            let state = self.state.read().unwrap_or_else(|e| e.into_inner());
            (state.params, Arc::clone(&state.dummy))
        };
        // A hash imported from a Gitea instance (E18.9): verified here, replaced by the next sign-in's rehash.
        if let Some(text) = stored.filter(|t| t.starts_with(crate::migrate::gitea_hash::PREFIX)) {
            let (text, password) = (text.to_owned(), password.clone());
            let matched = self
                .blocking(move || crate::migrate::gitea_hash::verify(&text, password.expose()))
                .await?;
            self.verifications.fetch_add(1, Ordering::SeqCst);
            return Ok(if matched {
                Verified::Match { rehash: true }
            } else {
                Verified::Mismatch
            });
        }
        let parsed = stored.and_then(|text| match parse(text) {
            Some(parsed) => Some(parsed),
            None => {
                tracing::error!("a stored password hash cannot be read; treated as no password");
                None
            }
        });
        let real = parsed.is_some();
        let (hash, params) = match parsed {
            Some(parsed) => parsed,
            None => parse(&dummy).expect("the dummy hash parses"),
        };

        let password = password.clone();
        let matched = self
            .blocking(move || {
                Argon2::default()
                    .verify_password(password.expose().as_bytes(), &hash)
                    .is_ok()
            })
            .await?;
        self.verifications.fetch_add(1, Ordering::SeqCst);
        *self.last_verified.lock().unwrap_or_else(|e| e.into_inner()) = Some(params);

        Ok(if real && matched {
            Verified::Match {
                rehash: params != current,
            }
        } else {
            Verified::Mismatch
        })
    }

    /// Runs CPU-heavy work on the blocking pool, at most one per CPU at a time.
    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, Error> {
        let _permit = self.permits.acquire().await.map_err(|_| Error::Internal)?;
        tokio::task::spawn_blocking(work).await.map_err(|error| {
            tracing::error!(%error, "password hashing task failed");
            Error::Internal
        })
    }
}

/// A stored hash and its parameters, if it is an Argon2id hash of version 19 that this code can verify.
fn parse(text: &str) -> Option<(PasswordHash, PasswordParams)> {
    let hash = PasswordHash::new(text).ok()?;
    if hash.algorithm != ARGON2ID_IDENT || hash.version != Some(Version::V0x13.into()) {
        return None;
    }
    let params = argon2::Params::try_from(&hash).ok()?;
    Some((hash, PasswordParams::from_argon2(&params)))
}

/// A PHC string that verifies with the work of `params` and matches no password: random salt and output.
fn dummy_hash(params: PasswordParams) -> String {
    let mut random = [0u8; 48];
    // Without randomness the dummy is still a valid hash of the same cost; only its bytes are fixed.
    let _ = getrandom::fill(&mut random);
    let argon2_params = params.to_argon2().unwrap_or(argon2::Params::DEFAULT);
    let hash = PasswordHash {
        algorithm: ARGON2ID_IDENT,
        version: Some(Version::V0x13.into()),
        params: ParamsString::try_from(&argon2_params).expect("argon2 parameters format"),
        salt: Some(Salt::new(&random[..16]).expect("16 bytes are a valid salt")),
        hash: Some(Output::new(&random[16..]).expect("32 bytes are a valid output")),
    };
    hash.to_string()
}
