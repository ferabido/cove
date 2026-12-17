//! Fuzz-style targets (E20.9) for the parsers of what a stranger sends: CBOR, WebAuthn answers, OpenPGP
//! keys and signatures, TOTP input. Time budget `COVE_FUZZ_SECONDS` (default 2 per target); see
//! `fuzz/README.md`. A parser never panics or hangs; the verifiers never accept a tampered input.

#[path = "../../../../fuzz/kit.rs"]
pub(super) mod kit;

use std::time::Duration;

use serde_json::json;

use crate::signing::openpgp::{self, PublicKey};
use crate::twofa::testing::Authenticator;
use crate::twofa::{cbor, totp, webauthn};

fn corpus(target: &str) -> Vec<Vec<u8>> {
    let seeds = kit::corpus(kit::corpus_dir(env!("CARGO_MANIFEST_DIR"), target));
    assert!(!seeds.is_empty(), "the corpus of {target} is missing");
    seeds
}

#[test]
fn cbor_decoding_never_panics() {
    kit::run(
        "cbor",
        &corpus("cbor"),
        &[
            &[0xbf],
            &[0x9f],
            &[0xff],
            &[0x5f],
            &[0x7f],
            &[0x1b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
            &[0x59, 0xff, 0xff],
        ],
        Duration::from_secs(1),
        |input| {
            if let Some((value, used)) = cbor::decode(input) {
                assert!(used <= input.len());
                let _ = value.get_int(3).and_then(cbor::Cbor::as_int);
                let _ = value.get_text("authData").and_then(cbor::Cbor::as_bytes);
            }
        },
    );
}

/// Registration and assertion answers: any JSON text is refused or accepted without a panic, and an
/// answer for another challenge, origin or relying party is never accepted.
#[test]
fn webauthn_answers_never_panic_and_wrong_context_is_refused() {
    let origin = "https://forge.example";
    let mut authenticator = Authenticator::new(7);
    let challenge = [9u8; 32];
    let creation = json!({"challenge": webauthn::b64(&challenge), "rp": {"id": "forge.example"}});
    let request = json!({"challenge": webauthn::b64(&challenge), "rpId": "forge.example"});
    let registration = authenticator.register(&creation, origin, false);
    let registered = webauthn::verify_registration(&registration, &challenge, origin, "forge.example", false)
        .expect("the seed registration verifies");
    let assertion = authenticator.assert(&request, origin, false);
    let seeds = vec![
        registration.into_bytes(),
        assertion.into_bytes(),
        b"{}".to_vec(),
        b"[]".to_vec(),
    ];
    kit::run(
        "webauthn",
        &seeds,
        &[
            b"\"id\"",
            b"\"response\"",
            b"\"clientDataJSON\"",
            b"\"authenticatorData\"",
            b"\"signature\"",
            b"AAAA",
            b"\\u0000",
        ],
        Duration::from_secs(1),
        |input| {
            let text = String::from_utf8_lossy(input);
            let _ = webauthn::verify_registration(&text, &challenge, origin, "forge.example", false);
            if let Ok(parsed) = webauthn::parse_assertion(&text) {
                let ok = webauthn::verify_assertion(
                    &parsed,
                    &challenge,
                    origin,
                    "forge.example",
                    &registered.public_key,
                    registered.algorithm,
                    false,
                );
                // Whatever was accepted was signed for this very challenge and origin: the same input
                // never verifies for another one.
                if ok.is_ok() {
                    for (other_challenge, other_origin, other_rp) in [
                        ([8u8; 32], origin, "forge.example"),
                        (challenge, "https://evil.example", "forge.example"),
                        (challenge, origin, "evil.example"),
                    ] {
                        assert!(
                            webauthn::verify_assertion(
                                &parsed,
                                &other_challenge,
                                other_origin,
                                other_rp,
                                &registered.public_key,
                                registered.algorithm,
                                false
                            )
                            .is_err()
                        );
                    }
                }
            }
        },
    );
}

#[test]
fn openpgp_parsers_never_panic_and_nothing_forged_verifies() {
    let keys: Vec<PublicKey> = corpus("openpgp")
        .iter()
        .filter_map(|bytes| PublicKey::parse(&String::from_utf8_lossy(bytes)).ok())
        .collect();
    assert!(keys.len() >= 4, "the seed keys parse");
    kit::run(
        "openpgp",
        &corpus("openpgp"),
        &[
            b"-----BEGIN PGP PUBLIC KEY BLOCK-----\n",
            b"-----BEGIN PGP SIGNATURE-----\n",
            b"\n\n",
            b"-----END PGP SIGNATURE-----",
            b"=ABCD",
        ],
        Duration::from_secs(1),
        |input| {
            let text = String::from_utf8_lossy(input);
            if let Ok(key) = PublicKey::parse(&text) {
                let _ = key.fingerprint_hex();
                let _ = key.emails();
                let _ = key.signing_key_ids();
            }
            if let Ok(sig) = openpgp::parse_detached(input) {
                // A signature, mutated or not, does not verify a payload nobody signed.
                for key in &keys {
                    for id in sig.issuer_key_ids() {
                        if let Some((packet, _state)) = key.signer(&id, sig.created.unwrap_or(0)) {
                            assert!(
                                openpgp::verify_detached(&sig, packet, b"a payload nobody signed").is_err(),
                                "a signature verified a payload nobody signed"
                            );
                        }
                    }
                }
            }
        },
    );
}

#[test]
fn totp_input_never_panics() {
    let secret = [7u8; 20];
    kit::run(
        "totp",
        &[
            b"123456".to_vec(),
            b"000000".to_vec(),
            b"12 34-56".to_vec(),
            vec![0xff; 40],
        ],
        &[b"0", b" ", b"-", b"\xe2\x80\x8b"],
        Duration::from_secs(1),
        |input| {
            let text = String::from_utf8_lossy(input);
            let code = totp::normalize(&text);
            for last in [0, 5, i64::MAX] {
                let _ = totp::matching_step(&secret, &code, 1000, last);
                let _ = totp::matching_step(&secret, &code, i64::MIN, last);
            }
            let _ = totp::otpauth_uri(&text, &text, input);
            let _ = totp::base32(input);
        },
    );
}
