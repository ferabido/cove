//! Fuzz-style target (E20.9): the configuration loader. Mutated TOML files and hostile `COVE_*` values
//! either load or are refused with an error; the loader never panics, and what loads can be shown.
//! Budget: `COVE_FUZZ_SECONDS` (default 2); see `fuzz/README.md`.

#[path = "../../../fuzz/json.rs"]
mod json;
#[path = "../../../fuzz/kit.rs"]
mod kit;

use std::time::Duration;

use ferabido_cove::config::{LoadInput, Settings};

/// The `COVE_*` names the documentation lists.
fn env_names() -> Vec<String> {
    let docs = ferabido_cove::config::docs_markdown();
    let mut names: Vec<String> = docs
        .split('`')
        .filter(|part| {
            part.starts_with("COVE_")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        })
        .map(str::to_owned)
        .collect();
    names.sort();
    names.dedup();
    names
}

#[test]
fn the_loader_never_panics_on_hostile_files_and_environments() {
    let names = env_names();
    assert!(names.len() > 50, "the documentation lists the variables");
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.toml");
    let seeds = kit::corpus(kit::corpus_dir(env!("CARGO_MANIFEST_DIR"), "config"));
    assert!(!seeds.is_empty());
    let cases = kit::run(
        "config",
        &seeds,
        &[
            b"[",
            b"]",
            b"\"",
            b"=",
            b"\n[http]\n",
            b"true",
            b"-1",
            b"99999999999999999999",
            b"\"\\u0000\"",
            b"'''",
            b"[[",
            b"inf",
            b"nan",
        ],
        Duration::from_secs(2),
        |input| {
            std::fs::write(&file, input).unwrap();
            // The environment: a few variables with hostile values, chosen from the input itself.
            let mut env = Vec::new();
            let mut rng = kit::Rng::new(
                input
                    .iter()
                    .fold(7u64, |h, b| h.wrapping_mul(31).wrapping_add(u64::from(*b))),
            );
            for _ in 0..rng.below(4) {
                let name = names[rng.below(names.len())].clone();
                let value = if rng.chance(2) {
                    (*rng.pick(json::NASTY_STRINGS)).to_owned()
                } else {
                    {
                        let n = rng.below(24);
                        String::from_utf8_lossy(&rng.bytes(n)).into_owned()
                    }
                };
                env.push((name, value));
            }
            let loaded = Settings::load(&LoadInput {
                config_file: Some(file.clone()),
                env,
                ..LoadInput::default()
            });
            if let Ok(loaded) = loaded {
                let _ = loaded.sources.get("http.listen");
                let _ = loaded.show();
                let _ = loaded.settings.http.validate_tls();
            }
        },
    );
    assert!(cases > 0);
}
