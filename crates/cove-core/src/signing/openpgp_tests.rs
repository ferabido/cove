use super::openpgp::*;

fn read(name: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/src/signing/testdata/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn check(name: &str) -> (Result<(), PgpError>, KeyState) {
    let key = PublicKey::parse(&read(&format!("{name}.pub.asc"))).unwrap();
    let sig = parse_detached(read(&format!("{name}.sig")).as_bytes()).unwrap();
    let payload = read("payload.txt");
    let at = sig.created.unwrap();
    let id = sig.issuer_key_ids()[0];
    let (packet, state) = key.signer(&id, at).expect("issuer known");
    (verify_detached(&sig, packet, payload.as_bytes()), state)
}

#[test]
fn valid_signatures_of_every_algorithm() {
    for name in ["ed25519", "rsa", "p256", "p384"] {
        let (result, state) = check(name);
        assert_eq!(result, Ok(()), "{name}");
        assert_eq!(state, KeyState::Usable, "{name}");
    }
}

#[test]
fn tampered_payload_fails() {
    let key = PublicKey::parse(&read("ed25519.pub.asc")).unwrap();
    let sig = parse_detached(read("ed25519.sig").as_bytes()).unwrap();
    let (packet, _) = key
        .signer(&sig.issuer_key_ids()[0], sig.created.unwrap())
        .unwrap();
    assert_eq!(
        verify_detached(&sig, packet, b"other"),
        Err(PgpError::BadSignature)
    );
}

#[test]
fn expired_and_revoked_keys() {
    assert_eq!(check("expired").1, KeyState::Expired);
    assert_eq!(check("revoked").1, KeyState::Revoked);
}

#[test]
fn key_facts() {
    let key = PublicKey::parse(&read("ed25519.pub.asc")).unwrap();
    assert_eq!(key.emails(), vec!["alice@example.com".to_owned()]);
    assert_eq!(key.fingerprint_hex().len(), 40);
    assert_eq!(key.signing_key_ids().len(), 2);
}

#[test]
fn garbage_is_refused() {
    assert!(PublicKey::parse("hello").is_err());
    assert!(parse_detached(b"-----BEGIN PGP SIGNATURE-----\n\n!!!!\n-----END PGP SIGNATURE-----\n").is_err());
}
