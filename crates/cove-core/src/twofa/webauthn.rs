//! WebAuthn (W3C Level 2) for passkeys and security keys: the options a browser needs, and the checks of
//! what the authenticator answers. Signatures are verified with `ring`; no attestation is verified (the
//! registration asks for `attestation: "none"`, and a statement that arrives anyway is ignored), so any
//! authenticator is accepted, which is what a self-hosted forge wants.
//!
//! Algorithms: ES256 (ECDSA P-256), EdDSA (Ed25519) and RS256 (RSASSA-PKCS1-v1_5 with SHA-256), the ones
//! the platforms and security keys use.
//!
//! The client script sends JSON of its own (every binary value base64url): registration
//! `{"id", "response": {"clientDataJSON", "attestationObject"}}`, assertion
//! `{"id", "response": {"clientDataJSON", "authenticatorData", "signature", "userHandle"}}`.

use base64ct::{Base64UrlUnpadded, Encoding};
use ring::signature::{self, UnparsedPublicKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use super::cbor::{self, Cbor};

pub(crate) const ALG_ES256: i64 = -7;
pub(crate) const ALG_EDDSA: i64 = -8;
pub(crate) const ALG_RS256: i64 = -257;

const FLAG_USER_PRESENT: u8 = 0x01;
const FLAG_USER_VERIFIED: u8 = 0x04;
const FLAG_ATTESTED: u8 = 0x40;
/// The longest credential id the specification allows.
const MAX_CREDENTIAL_ID: usize = 1023;
/// The longest body of a response this module reads.
const MAX_RESPONSE_BYTES: usize = 64 * 1024;

/// The reason a ceremony failed; never shown to the user, only logged at debug level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Failed(pub(crate) &'static str);

/// What registration produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Registered {
    pub(crate) credential_id: Vec<u8>,
    /// The COSE_Key as sent.
    pub(crate) public_key: Vec<u8>,
    pub(crate) algorithm: i64,
    pub(crate) sign_count: u32,
}

/// A parsed assertion (before the credential is looked up).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Assertion {
    pub(crate) credential_id: Vec<u8>,
    pub(crate) user_handle: Option<Vec<u8>>,
    client_data_json: Vec<u8>,
    authenticator_data: Vec<u8>,
    signature: Vec<u8>,
}

pub(crate) fn b64(bytes: &[u8]) -> String {
    Base64UrlUnpadded::encode_string(bytes)
}

fn unb64(text: &str) -> Result<Vec<u8>, Failed> {
    Base64UrlUnpadded::decode_vec(text).map_err(|_| Failed("bad base64url"))
}

fn field(value: &Value, path: &[&str]) -> Result<Vec<u8>, Failed> {
    let mut at = value;
    for key in path {
        at = at.get(*key).ok_or(Failed("missing field"))?;
    }
    unb64(at.as_str().ok_or(Failed("field is not text"))?)
}

/// What [`creation_options`] needs.
pub(crate) struct CreationOptions<'a> {
    pub(crate) rp_id: &'a str,
    pub(crate) rp_name: &'a str,
    pub(crate) user_handle: &'a [u8],
    pub(crate) user_name: &'a str,
    pub(crate) display_name: &'a str,
    pub(crate) challenge: &'a [u8],
    pub(crate) exclude: &'a [Vec<u8>],
    pub(crate) passkey: bool,
}

/// The options for `navigator.credentials.create`, as JSON the client script converts.
pub(crate) fn creation_options(o: &CreationOptions<'_>) -> Value {
    let passkey = o.passkey;
    json!({
        "challenge": b64(o.challenge),
        "rp": {"id": o.rp_id, "name": o.rp_name},
        "user": {"id": b64(o.user_handle), "name": o.user_name, "displayName": o.display_name},
        "pubKeyCredParams": [
            {"type": "public-key", "alg": ALG_ES256},
            {"type": "public-key", "alg": ALG_EDDSA},
            {"type": "public-key", "alg": ALG_RS256},
        ],
        "timeout": 300_000,
        "attestation": "none",
        "authenticatorSelection": {
            "residentKey": if passkey { "required" } else { "discouraged" },
            "requireResidentKey": passkey,
            "userVerification": if passkey { "required" } else { "discouraged" },
        },
        "excludeCredentials": o.exclude
            .iter()
            .map(|id| json!({"type": "public-key", "id": b64(id)}))
            .collect::<Vec<_>>(),
    })
}

/// The options for `navigator.credentials.get`. Without `allow` any discoverable credential of the site may
/// answer (passkey sign-in).
pub(crate) fn request_options(rp_id: &str, challenge: &[u8], allow: &[Vec<u8>], verify_user: bool) -> Value {
    json!({
        "challenge": b64(challenge),
        "rpId": rp_id,
        "timeout": 300_000,
        "userVerification": if verify_user { "required" } else { "discouraged" },
        "allowCredentials": allow
            .iter()
            .map(|id| json!({"type": "public-key", "id": b64(id)}))
            .collect::<Vec<_>>(),
    })
}

/// Checks the client data: type, challenge and origin.
fn check_client_data(raw: &[u8], expected_type: &str, challenge: &[u8], origin: &str) -> Result<(), Failed> {
    let data: Value = serde_json::from_slice(raw).map_err(|_| Failed("client data is not JSON"))?;
    if data.get("type").and_then(Value::as_str) != Some(expected_type) {
        return Err(Failed("wrong ceremony type"));
    }
    let presented = data
        .get("challenge")
        .and_then(Value::as_str)
        .ok_or(Failed("no challenge"))?;
    let expected = b64(challenge);
    if !bool::from(presented.as_bytes().ct_eq(expected.as_bytes())) {
        return Err(Failed("wrong challenge"));
    }
    if data.get("origin").and_then(Value::as_str) != Some(origin) {
        return Err(Failed("wrong origin"));
    }
    if data.get("crossOrigin").and_then(Value::as_bool) == Some(true) {
        return Err(Failed("cross-origin ceremony"));
    }
    Ok(())
}

/// The fixed part of authenticator data: the relying party hash, the flags and the counter.
fn check_auth_data(data: &[u8], rp_id: &str, require_verified: bool) -> Result<(u8, u32), Failed> {
    if data.len() < 37 {
        return Err(Failed("authenticator data too short"));
    }
    let rp_hash = Sha256::digest(rp_id.as_bytes());
    if !bool::from(data[..32].ct_eq(rp_hash.as_slice())) {
        return Err(Failed("wrong relying party"));
    }
    let flags = data[32];
    if flags & FLAG_USER_PRESENT == 0 {
        return Err(Failed("user not present"));
    }
    if require_verified && flags & FLAG_USER_VERIFIED == 0 {
        return Err(Failed("user not verified"));
    }
    let count = u32::from_be_bytes([data[33], data[34], data[35], data[36]]);
    Ok((flags, count))
}

/// Verifies a registration answer.
pub(crate) fn verify_registration(
    response: &str,
    challenge: &[u8],
    origin: &str,
    rp_id: &str,
    require_verified: bool,
) -> Result<Registered, Failed> {
    if response.len() > MAX_RESPONSE_BYTES {
        return Err(Failed("response too large"));
    }
    let value: Value = serde_json::from_str(response).map_err(|_| Failed("response is not JSON"))?;
    let client_data = field(&value, &["response", "clientDataJSON"])?;
    check_client_data(&client_data, "webauthn.create", challenge, origin)?;
    let attestation = field(&value, &["response", "attestationObject"])?;
    let (object, _) = cbor::decode(&attestation).ok_or(Failed("bad attestation object"))?;
    let auth_data = object
        .get_text("authData")
        .and_then(Cbor::as_bytes)
        .ok_or(Failed("no authenticator data"))?;
    let (flags, sign_count) = check_auth_data(auth_data, rp_id, require_verified)?;
    if flags & FLAG_ATTESTED == 0 {
        return Err(Failed("no credential data"));
    }
    // aaguid (16), credential id length (2), credential id, COSE key.
    let rest = auth_data.get(37..).ok_or(Failed("short"))?;
    let length_bytes = rest.get(16..18).ok_or(Failed("short"))?;
    let id_len = usize::from(u16::from_be_bytes([length_bytes[0], length_bytes[1]]));
    if id_len == 0 || id_len > MAX_CREDENTIAL_ID {
        return Err(Failed("bad credential id length"));
    }
    let credential_id = rest.get(18..18 + id_len).ok_or(Failed("short"))?.to_vec();
    let key_bytes = rest.get(18 + id_len..).ok_or(Failed("short"))?;
    let (key, used) = cbor::decode(key_bytes).ok_or(Failed("bad public key"))?;
    let algorithm = key
        .get_int(3)
        .and_then(Cbor::as_int)
        .ok_or(Failed("no algorithm"))?;
    // Reject keys we could not verify with later.
    verification_key(&key, algorithm)?;
    Ok(Registered {
        credential_id,
        public_key: key_bytes[..used].to_vec(),
        algorithm,
        sign_count,
    })
}

/// Parses an assertion answer.
pub(crate) fn parse_assertion(response: &str) -> Result<Assertion, Failed> {
    if response.len() > MAX_RESPONSE_BYTES {
        return Err(Failed("response too large"));
    }
    let value: Value = serde_json::from_str(response).map_err(|_| Failed("response is not JSON"))?;
    let credential_id = field(&value, &["id"])?;
    if credential_id.is_empty() || credential_id.len() > MAX_CREDENTIAL_ID {
        return Err(Failed("bad credential id"));
    }
    let user_handle = match value.pointer("/response/userHandle") {
        Some(Value::String(text)) if !text.is_empty() => Some(unb64(text)?),
        _ => None,
    };
    Ok(Assertion {
        credential_id,
        user_handle,
        client_data_json: field(&value, &["response", "clientDataJSON"])?,
        authenticator_data: field(&value, &["response", "authenticatorData"])?,
        signature: field(&value, &["response", "signature"])?,
    })
}

/// Verifies an assertion with the stored key. Returns the signature counter the authenticator reported.
pub(crate) fn verify_assertion(
    assertion: &Assertion,
    challenge: &[u8],
    origin: &str,
    rp_id: &str,
    public_key: &[u8],
    algorithm: i64,
    require_verified: bool,
) -> Result<u32, Failed> {
    check_client_data(&assertion.client_data_json, "webauthn.get", challenge, origin)?;
    let (_, count) = check_auth_data(&assertion.authenticator_data, rp_id, require_verified)?;
    let (key, _) = cbor::decode(public_key).ok_or(Failed("bad stored key"))?;
    let (algorithm, raw) = verification_key(&key, algorithm)?;
    let mut message = assertion.authenticator_data.clone();
    message.extend_from_slice(&Sha256::digest(&assertion.client_data_json));
    UnparsedPublicKey::new(algorithm, raw)
        .verify(&message, &assertion.signature)
        .map_err(|_| Failed("bad signature"))?;
    Ok(count)
}

/// The signature algorithm of `ring` and the public key in the form it takes.
fn verification_key(
    key: &Cbor,
    algorithm: i64,
) -> Result<(&'static dyn signature::VerificationAlgorithm, Vec<u8>), Failed> {
    let kty = key.get_int(1).and_then(Cbor::as_int);
    match algorithm {
        ALG_ES256 => {
            let curve = key.get_int(-1).and_then(Cbor::as_int);
            let x = key.get_int(-2).and_then(Cbor::as_bytes);
            let y = key.get_int(-3).and_then(Cbor::as_bytes);
            match (kty, curve, x, y) {
                (Some(2), Some(1), Some(x), Some(y)) if x.len() == 32 && y.len() == 32 => {
                    let mut point = Vec::with_capacity(65);
                    point.push(0x04);
                    point.extend_from_slice(x);
                    point.extend_from_slice(y);
                    Ok((&signature::ECDSA_P256_SHA256_ASN1, point))
                }
                _ => Err(Failed("bad ES256 key")),
            }
        }
        ALG_EDDSA => {
            let curve = key.get_int(-1).and_then(Cbor::as_int);
            match (kty, curve, key.get_int(-2).and_then(Cbor::as_bytes)) {
                (Some(1), Some(6), Some(x)) if x.len() == 32 => Ok((&signature::ED25519, x.to_vec())),
                _ => Err(Failed("bad EdDSA key")),
            }
        }
        ALG_RS256 => {
            let n = key.get_int(-1).and_then(Cbor::as_bytes);
            let e = key.get_int(-2).and_then(Cbor::as_bytes);
            match (kty, n, e) {
                (Some(3), Some(n), Some(e))
                    if (256..=1024).contains(&n.len()) && !e.is_empty() && e.len() <= 8 =>
                {
                    Ok((&signature::RSA_PKCS1_2048_8192_SHA256, rsa_public_key_der(n, e)))
                }
                _ => Err(Failed("bad RS256 key")),
            }
        }
        _ => Err(Failed("unsupported algorithm")),
    }
}

/// DER of RSAPublicKey ::= SEQUENCE { modulus INTEGER, publicExponent INTEGER }.
fn rsa_public_key_der(n: &[u8], e: &[u8]) -> Vec<u8> {
    fn length(out: &mut Vec<u8>, len: usize) {
        if len < 0x80 {
            out.push(len as u8);
        } else if len < 0x100 {
            out.extend_from_slice(&[0x81, len as u8]);
        } else {
            out.extend_from_slice(&[0x82, (len >> 8) as u8, len as u8]);
        }
    }
    fn integer(out: &mut Vec<u8>, bytes: &[u8]) {
        let start = bytes
            .iter()
            .position(|b| *b != 0)
            .unwrap_or(bytes.len().saturating_sub(1));
        let bytes = &bytes[start..];
        let pad = bytes.first().is_some_and(|b| b & 0x80 != 0);
        out.push(0x02);
        length(out, bytes.len() + usize::from(pad));
        if pad {
            out.push(0);
        }
        out.extend_from_slice(bytes);
    }
    let mut body = Vec::new();
    integer(&mut body, n);
    integer(&mut body, e);
    let mut out = vec![0x30];
    length(&mut out, body.len());
    out.extend_from_slice(&body);
    out
}
