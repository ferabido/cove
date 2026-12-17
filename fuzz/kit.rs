//! The shared kit of the fuzz-style tests (E20.9): a deterministic generator, a mutator and a driver that
//! runs a target for a time budget. Included by the test files with
//! `#[path = "../../../fuzz/kit.rs"] mod kit;` (no crate, so the leaf crates need no dependency).
//!
//! It runs on the stable toolchain with no extra dependency. A target is a function over bytes that must
//! never panic, hang or break its own invariants; the driver mutates the corpus files of the target
//! (`<crate>/fuzz-corpus/<target>/`) and a generated stream of input until the budget is spent.
//! `COVE_FUZZ_SECONDS` sets the budget per target (default 2); `COVE_FUZZ_SEED` the start seed (default
//! fixed, so a run is reproducible; the driver prints the seed and, on a crash, the input).
//! A crashing input is written to `target/fuzz-crashes/<target>-<hash>.bin`; copy it into the corpus
//! directory once the bug is fixed so it stays a regression test.

#![allow(dead_code)]

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// xorshift64*: small, fast and good enough to mutate inputs.
#[derive(Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.max(1) ^ 0x9E37_79B9_7F4A_7C15)
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// A number in `0..n` (0 when `n` is 0).
    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u64() % n as u64) as usize
        }
    }

    pub fn chance(&mut self, one_in: usize) -> bool {
        self.below(one_in) == 0
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }

    pub fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next_u64() as u8).collect()
    }
}

/// The time budget of one target.
pub fn budget() -> Duration {
    let seconds = std::env::var("COVE_FUZZ_SECONDS")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(2.0);
    Duration::from_secs_f64(seconds.max(0.0))
}

fn seed() -> u64 {
    std::env::var("COVE_FUZZ_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0x5eed_c0de)
}

/// The files of a corpus directory (sorted by name; none when the directory does not exist).
pub fn corpus(dir: impl AsRef<Path>) -> Vec<Vec<u8>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    files.sort();
    files.into_iter().filter_map(|p| std::fs::read(p).ok()).collect()
}

/// A corpus directory next to the manifest of the crate whose test runs.
pub fn corpus_dir(manifest_dir: &str, target: &str) -> PathBuf {
    PathBuf::from(manifest_dir).join("fuzz-corpus").join(target)
}

/// One mutation of `input`; `others` are the other corpus entries (for splicing), `dictionary` tokens
/// that are interesting for the format.
pub fn mutate(rng: &mut Rng, input: &[u8], others: &[Vec<u8>], dictionary: &[&[u8]]) -> Vec<u8> {
    let mut out = input.to_vec();
    for _ in 0..=rng.below(4) {
        match rng.below(9) {
            0 if !out.is_empty() => {
                let at = rng.below(out.len());
                out[at] ^= 1 << rng.below(8);
            }
            1 if !out.is_empty() => {
                let at = rng.below(out.len());
                out[at] = rng.next_u64() as u8;
            }
            2 => {
                let at = rng.below(out.len() + 1);
                let n = 1 + rng.below(8);
                let junk = rng.bytes(n);
                out.splice(at..at, junk);
            }
            3 if !out.is_empty() => {
                let at = rng.below(out.len());
                let n = (1 + rng.below(16)).min(out.len() - at);
                out.drain(at..at + n);
            }
            4 if !out.is_empty() => {
                // Duplicate a chunk (nesting and repetition).
                let at = rng.below(out.len());
                let n = (1 + rng.below(32)).min(out.len() - at);
                let chunk = out[at..at + n].to_vec();
                let times = 1 + rng.below(8);
                let to = at + n;
                for _ in 0..times {
                    out.splice(to..to, chunk.iter().copied());
                }
            }
            5 if !dictionary.is_empty() => {
                let at = rng.below(out.len() + 1);
                let token = rng.pick(dictionary).to_vec();
                out.splice(at..at, token);
            }
            6 if !others.is_empty() => {
                let other = rng.pick(others);
                if !other.is_empty() {
                    let from = rng.below(other.len());
                    let n = (1 + rng.below(64)).min(other.len() - from);
                    let at = rng.below(out.len() + 1);
                    out.splice(at..at, other[from..from + n].iter().copied());
                }
            }
            7 if !out.is_empty() => {
                let keep = rng.below(out.len());
                out.truncate(keep);
            }
            _ => {
                // Boundary values at a random place.
                if !out.is_empty() {
                    let at = rng.below(out.len());
                    out[at] = *rng.pick(&[0u8, 0xff, 0x7f, 0x80, b'<', b'>', b'"', b'\'', b'\\', b'\n']);
                }
            }
        }
    }
    out.truncate(256 * 1024);
    out
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().take(512).map(|b| format!("{b:02x}")).collect()
}

fn save_crash(name: &str, input: &[u8]) -> Option<PathBuf> {
    let dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"))
        .join("fuzz-crashes");
    std::fs::create_dir_all(&dir).ok()?;
    let sum = input.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3)
    });
    let path = dir.join(format!("{name}-{sum:016x}.bin"));
    std::fs::write(&path, input).ok()?;
    Some(path)
}

/// Runs `target` on every corpus entry, then on mutations of them and on random input until the budget
/// is spent. A panic fails the test and names the input; a single case slower than `slow` fails it too
/// (a hang is a bug). Returns the number of cases run.
pub fn run(
    name: &str,
    seeds: &[Vec<u8>],
    dictionary: &[&[u8]],
    slow: Duration,
    target: impl Fn(&[u8]),
) -> usize {
    let start = Instant::now();
    let budget = budget();
    let mut rng = Rng::new(seed());
    let check = |input: &[u8]| {
        let began = Instant::now();
        let result = catch_unwind(AssertUnwindSafe(|| target(input)));
        let took = began.elapsed();
        if let Err(panic) = result {
            let saved = save_crash(name, input);
            let message = panic
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                .unwrap_or_default();
            panic!(
                "fuzz target {name} panicked: {message}\n  seed {}\n  input ({} bytes, saved to {saved:?}): {}",
                seed(),
                input.len(),
                hex(input)
            );
        }
        assert!(
            took <= slow,
            "fuzz target {name} took {took:?} (limit {slow:?})\n  input ({} bytes, saved to {:?}): {}",
            input.len(),
            save_crash(name, input),
            hex(input)
        );
    };
    let mut cases = 0;
    for seed_input in seeds {
        check(seed_input);
        cases += 1;
    }
    let empty = vec![Vec::new()];
    let pool: &[Vec<u8>] = if seeds.is_empty() { &empty } else { seeds };
    while start.elapsed() < budget {
        let base = rng.pick(pool).clone();
        let input = if rng.chance(8) {
            let n = rng.below(512);
            rng.bytes(n)
        } else {
            mutate(&mut rng, &base, pool, dictionary)
        };
        check(&input);
        cases += 1;
    }
    #[allow(clippy::print_stdout)] // the number of cases is the result of a run, shown with --nocapture
    {
        println!(
            "fuzz {name}: {cases} cases in {:?}, seed {}",
            start.elapsed(),
            seed()
        );
    }
    cases
}
