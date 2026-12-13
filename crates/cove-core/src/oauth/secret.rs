//! The secret values of the flow: random, shown once, never printed.

use std::fmt;

use crate::error::Error;

const BASE62: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// `len` random base62 characters from the system's random source, every character equally likely.
pub(crate) fn random_base62(len: usize) -> Result<String, Error> {
    let mut out = String::with_capacity(len);
    let mut bytes = [0u8; 64];
    while out.len() < len {
        getrandom::fill(&mut bytes).map_err(|error| {
            tracing::error!(%error, "no randomness for an OAuth secret");
            Error::Internal
        })?;
        for byte in bytes {
            // 248 = 4 * 62: larger bytes are skipped.
            if byte < 248 && out.len() < len {
                out.push(char::from(BASE62[usize::from(byte % 62)]));
            }
        }
    }
    Ok(out)
}

macro_rules! secret_type {
    ($(#[$doc:meta])* $name:ident, $prefix:literal, $len:literal) => {
        $(#[$doc])*
        #[derive(Clone, PartialEq, Eq)]
        pub struct $name(String);

        impl $name {
            /// The value, to hand to whoever it is meant for.
            pub fn expose(&self) -> &str {
                &self.0
            }

            pub(crate) fn generate() -> Result<Self, Error> {
                Ok(Self(format!("{}{}", $prefix, random_base62($len)?)))
            }

            /// Whether `value` has the form of this kind of secret.
            #[allow(dead_code, reason = "not every kind of secret is looked up by its form")]
            pub(crate) fn well_formed(value: &str) -> bool {
                value
                    .strip_prefix($prefix)
                    .is_some_and(|rest| rest.len() == $len && rest.bytes().all(|b| b.is_ascii_alphanumeric()))
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($name), "(***)"))
            }
        }
    };
}

secret_type!(
    /// The secret of a confidential application, shown once when it is created or rotated. `Debug` prints
    /// `ClientSecret(***)`; no `Display`, `Serialize` or `Deserialize`.
    ClientSecret,
    "cove_cs_",
    40
);
secret_type!(
    /// An authorization code, for the redirect to the client. `Debug` prints `AuthorizationCode(***)`.
    AuthorizationCode,
    "cove_ac_",
    40
);
secret_type!(
    /// A refresh token. `Debug` prints `RefreshSecret(***)`.
    RefreshSecret,
    "cove_rt_",
    40
);

/// The id of an authorization request waiting for consent: 40 base62 characters.
pub(crate) fn new_request_id() -> Result<String, Error> {
    random_base62(40)
}

pub(crate) fn well_formed_request_id(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// The id of a public client: `cove_app_` and 24 base62 characters.
pub(crate) fn new_client_id() -> Result<String, Error> {
    Ok(format!("cove_app_{}", random_base62(24)?))
}
