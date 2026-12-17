//! Fuzz-style target (E20.9): the input of the REST API. Every operation of Gitea's description, with
//! path parameters, queries and JSON bodies of hostile values, as an administrator, a user and nobody.
//! A request answers below 500 (an input never makes the server fail) and the server is alive afterwards.
//! Budget: `COVE_FUZZ_SECONDS` (default 4); see `fuzz/README.md`.

#[path = "../../../fuzz/json.rs"]
mod json;
#[path = "../../../fuzz/kit.rs"]
mod kit;
mod support;

use std::time::{Duration, Instant};

use support::{Auth, World};

/// The `{name}` placeholders of a path template.
fn placeholders(template: &str) -> Vec<String> {
    template
        .split('{')
        .skip(1)
        .filter_map(|rest| rest.split('}').next().map(str::to_owned))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_input_makes_the_api_fail_with_a_server_error() {
    let world = World::start().await;
    let operations = world.contract.all_operations();
    assert!(operations.len() > 100);
    let mut rng = kit::Rng::new(0xfeed);
    let started = Instant::now();
    let budget = kit::budget().max(Duration::from_secs(4));
    let mut problems = Vec::new();
    let mut cases = 0u32;
    // Names that exist in the world, so some requests get past the first lookup.
    let known = ["alice", "bob", "root", "acme", "1", "x"];
    while started.elapsed() < budget && problems.len() < 5 {
        let operation = &operations[rng.below(operations.len())];
        // Operations that would hold the server (long polls, streams) or are not about input.
        if operation.path.contains("/-/") || operation.path.contains("/logs") {
            continue;
        }
        let values: Vec<(String, String)> = placeholders(&operation.path)
            .into_iter()
            .map(|name| {
                let value = if rng.chance(2) {
                    (*rng.pick(&known)).to_owned()
                } else {
                    (*rng.pick(json::NASTY_STRINGS)).to_owned()
                };
                (name, value)
            })
            .collect();
        let vars: Vec<(&str, &str)> = values.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        let query = match rng.below(3) {
            0 => String::new(),
            1 => format!("page={}&limit={}", rng.below(5) as i64 - 1, rng.below(100_000)),
            _ => format!(
                "q={}&sort={}",
                rng.pick(json::NASTY_STRINGS).replace(['&', '#', ' '], "_"),
                rng.pick(json::NASTY_STRINGS).replace(['&', '#', ' '], "_")
            ),
        };
        let body =
            (!matches!(operation.method.as_str(), "get" | "head" | "delete") || rng.chance(5)).then(|| {
                match json::value(&mut rng, 3) {
                    object @ serde_json::Value::Object(_) => object,
                    other => serde_json::json!({"value": other}),
                }
            });
        let auth = match rng.below(3) {
            0 => Auth::None,
            1 => Auth::Token(&world.alice),
            _ => Auth::Token(&world.root),
        };
        let response = world
            .send(
                &operation.method.to_uppercase(),
                &operation.path,
                &vars,
                &query,
                body.as_ref(),
                auth,
            )
            .await;
        cases += 1;
        if response.status() >= 500 {
            problems.push(format!(
                "{} {} {:?} ?{query} body {:?} -> {}: {}",
                operation.method,
                operation.path,
                vars,
                body.as_ref()
                    .map(|b| b.to_string().chars().take(300).collect::<String>()),
                response.status(),
                response.text().chars().take(200).collect::<String>()
            ));
        }
    }
    #[allow(clippy::print_stdout)] // the case count is the result of a run, shown with --nocapture
    {
        println!("fuzz api input: {cases} requests in {:?}", started.elapsed());
    }
    assert!(problems.is_empty(), "failures:\n  {}", problems.join("\n  "));
    let alive = world.send("GET", "/version", &[], "", None, Auth::None).await;
    assert!(alive.status() < 500, "the server is alive");
}
