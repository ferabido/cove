//! Fuzz-style target (E20.9): the arguments of every tool. Schema-shaped arguments with values replaced
//! by type confusion, huge numbers, long strings and hostile text, sent through the MCP endpoint as an
//! administrator (the most a caller can reach). A call answers with a result (success or an error
//! result) or a protocol error for invalid parameters, never with an internal error, and the server is
//! still alive afterwards. Budget: `COVE_FUZZ_SECONDS` (default 4); see `fuzz/README.md`.

#[path = "../../../fuzz/json.rs"]
mod json;
#[path = "../../../fuzz/kit.rs"]
mod kit;
mod support;

use std::time::{Duration, Instant};

use cove_core::collaborators::Role;
use cove_core::repos::Visibility;
use cove_test::access_matrix::{Credential, Credentials, Persona, Who, World};
use cove_test::{McpClient, TestServer};
use serde_json::Value;
use support::schema_args::arguments;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_arguments_make_a_tool_fail_internally() {
    let server = TestServer::start().await;
    let world = World::build(&server).await;
    let target = world.target(Visibility::Public).clone();
    let url = server.url("/mcp?toolsets=all");
    let token_of = |persona| {
        let who = Who {
            persona,
            credential: Credential::User,
        };
        match world.credentials(&who) {
            Credentials::User { token, .. } => token.to_owned(),
            _ => unreachable!(),
        }
    };
    let admin = McpClient::connect(&url, Some(&token_of(Persona::Admin))).await;
    let reader = McpClient::connect(&url, Some(&token_of(Persona::Collaborator(Role::Read)))).await;
    let registry = cove_mcp::tools::registry();
    let tools: Vec<_> = registry.tools().iter().collect();
    // Tools that stop or change the server for everyone are left out: the point is the arguments.
    let skip = [
        "delete_account",
        "disable_user",
        "create_backup",
        "run_doctor",
        "rotate_oidc_signing_key",
    ];

    let started = Instant::now();
    let budget = kit::budget().max(Duration::from_secs(4));
    let mut rng = kit::Rng::new(0xabcdef);
    let mut cases = 0u32;
    let mut problems = Vec::new();
    while started.elapsed() < budget {
        let tool = tools[rng.below(tools.len())];
        let name = tool.spec().name;
        if skip.contains(&name) {
            continue;
        }
        let base = arguments(tool.input_schema(), &target.owner, &target.name);
        let args = match rng.below(6) {
            0 => match json::value(&mut rng, 3) {
                object @ Value::Object(_) => object,
                other => serde_json::json!({"value": other}),
            },
            1 => Value::Object(Default::default()),
            _ => json::mutate(&mut rng, &base),
        };
        let args = if args.is_object() {
            args
        } else {
            serde_json::json!({"value": args})
        };
        let client = if rng.chance(3) { &reader } else { &admin };
        match client.try_call_raw(name, args.clone()).await {
            Ok(result) => {
                // An error result must be structured (`{"error": {"code": ...}}`), and `internal` is
                // the one code that means a bug.
                if result.is_error.unwrap_or(false) {
                    let text = cove_test::mcp::text(&result);
                    let code = serde_json::from_str::<Value>(&text)
                        .ok()
                        .and_then(|v| v["error"]["code"].as_str().map(str::to_owned));
                    match code.as_deref() {
                        Some("internal") => problems.push(format!("{name}: internal error for {args}")),
                        None => problems.push(format!("{name}: unstructured error {text} for {args}")),
                        Some(_) => {}
                    }
                }
            }
            Err(error) => {
                let text = error.to_string();
                // Invalid parameters (-32602) and a tool hidden from the caller are fine.
                if !text.contains("-32602") && !text.contains("unknown tool") {
                    problems.push(format!("{name}: protocol error {text} for {args}"));
                }
            }
        }
        cases += 1;
        if problems.len() >= 5 {
            break;
        }
    }
    #[allow(clippy::print_stdout)] // the case count is the result of a run, shown with --nocapture
    {
        println!("fuzz tool arguments: {cases} calls in {:?}", started.elapsed());
    }
    assert!(problems.is_empty(), "failures:\n  {}", problems.join("\n  "));
    // The server answers still.
    admin
        .call("whoami", serde_json::json!({}))
        .await
        .expect("alive after the run");
    admin.close().await;
    reader.close().await;
    server.shutdown().await;
}
