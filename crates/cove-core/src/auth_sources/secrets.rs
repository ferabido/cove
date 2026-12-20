//! Sealing the secrets of authentication sources (client secrets, bind passwords).
//!
//! The instance has one random 256-bit **instance key**, made on first use and kept in the `meta` table
//! (`auth.secret_key`). Secrets are sealed with AES-256-GCM (ring) as `enc:v1:<base64url(nonce || cipher text
//! || tag)>`; the associated data names the purpose, so a sealed value cannot be moved to another use.
//!
//! What this protects: a secret never appears in clear text in a database dump's `auth_sources.config`
//! column read casually, in an export, in a log, an MCP result or a page. What it does not: the key lives
//! in the same database file, so anyone who can read the whole file can unseal (the same trust boundary as
//! the signing keys of the OpenID provider and the TOTP secrets, `docs/dev/auth-sources.md`).

use base64ct::{Base64UrlUnpadded, Encoding};
use cove_store::meta;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};

use crate::ctx::Ctx;
use crate::error::Error;

const KEY_NAME: &str = "auth.secret_key";
const PREFIX: &str = "enc:v1:";
const AAD: &[u8] = b"ferabido-cove auth source secret v1";

/// The instance key; made when it does not exist yet.
pub(crate) async fn instance_key(ctx: &Ctx) -> Result<[u8; 32], Error> {
    if let Some(text) = meta::get(ctx.store().reader(), KEY_NAME).await? {
        return decode_key(&text);
    }
    let mut tx = ctx.store().write().await?;
    // Another request may have made it while this one waited for the writer.
    if let Some(text) = meta::get(&mut tx, KEY_NAME).await? {
        return decode_key(&text);
    }
    let mut key = [0u8; 32];
    SystemRandom::new().fill(&mut key).map_err(|_| Error::Internal)?;
    meta::set(
        &mut tx,
        KEY_NAME,
        &Base64UrlUnpadded::encode_string(&key),
        ctx.now(),
    )
    .await?;
    tx.commit().await?;
    Ok(key)
}

fn decode_key(text: &str) -> Result<[u8; 32], Error> {
    let bytes = Base64UrlUnpadded::decode_vec(text).map_err(|_| Error::Internal)?;
    bytes.try_into().map_err(|_| Error::Internal)
}

fn cipher(key: &[u8; 32]) -> Result<LessSafeKey, Error> {
    UnboundKey::new(&AES_256_GCM, key)
        .map(LessSafeKey::new)
        .map_err(|_| Error::Internal)
}

/// Whether `text` is a sealed value.
pub(crate) fn is_sealed(text: &str) -> bool {
    text.starts_with(PREFIX)
}

/// Seals `plain`.
pub(crate) fn seal(key: &[u8; 32], plain: &str) -> Result<String, Error> {
    seal_for(key, AAD, plain)
}

/// Seals `plain` for the purpose `aad`: a value sealed for one purpose does not open for another.
pub(crate) fn seal_for(key: &[u8; 32], aad: &[u8], plain: &str) -> Result<String, Error> {
    let mut nonce_bytes = [0u8; NONCE_LEN];
    SystemRandom::new()
        .fill(&mut nonce_bytes)
        .map_err(|_| Error::Internal)?;
    let mut buffer = plain.as_bytes().to_vec();
    cipher(key)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(aad),
            &mut buffer,
        )
        .map_err(|_| Error::Internal)?;
    let mut all = nonce_bytes.to_vec();
    all.extend_from_slice(&buffer);
    Ok(format!("{PREFIX}{}", Base64UrlUnpadded::encode_string(&all)))
}

/// Unseals a value made by [`seal`].
pub(crate) fn open(key: &[u8; 32], sealed: &str) -> Result<String, Error> {
    open_for(key, AAD, sealed)
}

/// Unseals a value made by [`seal_for`] with the same `aad`.
pub(crate) fn open_for(key: &[u8; 32], aad: &[u8], sealed: &str) -> Result<String, Error> {
    let encoded = sealed.strip_prefix(PREFIX).ok_or(Error::Internal)?;
    let mut all = Base64UrlUnpadded::decode_vec(encoded).map_err(|_| Error::Internal)?;
    if all.len() < NONCE_LEN + AES_256_GCM.tag_len() {
        return Err(Error::Internal);
    }
    let mut nonce = [0u8; NONCE_LEN];
    nonce.copy_from_slice(&all[..NONCE_LEN]);
    let mut cipher_text = all.split_off(NONCE_LEN);
    let plain = cipher(key)?
        .open_in_place(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(aad),
            &mut cipher_text,
        )
        .map_err(|_| {
            tracing::error!("a sealed authentication source secret does not open (instance key changed?)");
            Error::Internal
        })?;
    String::from_utf8(plain.to_vec()).map_err(|_| Error::Internal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sealed_value_opens_and_hides_the_text() {
        let key = [7u8; 32];
        let sealed = seal(&key, "s3cret").unwrap();
        assert!(is_sealed(&sealed));
        assert!(!sealed.contains("s3cret"));
        assert_eq!(open(&key, &sealed).unwrap(), "s3cret");
        assert_ne!(seal(&key, "s3cret").unwrap(), sealed, "a new nonce each time");
        assert!(open(&[8u8; 32], &sealed).is_err());
        let mut broken = sealed.clone();
        broken.push('A');
        assert!(open(&key, &broken).is_err());
    }
}
