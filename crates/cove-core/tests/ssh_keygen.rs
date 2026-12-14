//! Fingerprints and the size check against `ssh-keygen` (E06.8): keys generated in a temporary directory
//! get the fingerprint `ssh-keygen -lf` prints. Its own test binary because it starts a client program,
//! which the unit tests inside `src/` may not do.

use std::path::Path;
use std::process::Command;

use base64ct::{Base64, Encoding};
use cove_core::ssh_keys::fingerprint;

fn keygen(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("ssh-keygen")
        .args(args)
        .current_dir(dir)
        .env("HOME", dir)
        .output()
        .expect("ssh-keygen is installed");
    assert!(
        output.status.success(),
        "ssh-keygen {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn fingerprints_match_what_ssh_keygen_prints() {
    let dir = tempfile::tempdir().unwrap();
    for (name, args) in [
        ("ed25519", &["-t", "ed25519"][..]),
        ("p256", &["-t", "ecdsa", "-b", "256"]),
        ("p384", &["-t", "ecdsa", "-b", "384"]),
        ("p521", &["-t", "ecdsa", "-b", "521"]),
        ("rsa3072", &["-t", "rsa", "-b", "3072"]),
        ("rsa4096", &["-t", "rsa", "-b", "4096"]),
    ] {
        let file = dir.path().join(name);
        let file = file.to_str().unwrap();
        let mut generate = vec!["-q", "-N", "", "-C", name, "-f", file];
        generate.extend_from_slice(args);
        keygen(dir.path(), &generate);

        let public = std::fs::read_to_string(format!("{file}.pub")).unwrap();
        let printed = keygen(dir.path(), &["-l", "-E", "sha256", "-f", &format!("{file}.pub")]);
        // `256 SHA256:... comment (ED25519)`
        let expected = printed.split_whitespace().nth(1).unwrap();
        let blob = Base64::decode_vec(public.split_whitespace().nth(1).unwrap()).unwrap();
        assert_eq!(fingerprint(&blob), expected, "{name}");
    }
}
