#![allow(clippy::print_stdout, clippy::print_stderr)]
//! Measures the database-backed services on a synthetic large instance (M47, E14.18; docs/dev/scale.md).
//! Make the instance with `cargo run --release -p cove-store --example synthetic_instance`, then:
//!
//! ```text
//! cargo run --release -p cove-core --example scale_measure -- --dir DATA [--hot-repo owner/name] [--runs 7]
//! ```
//!
//! Every operation is run once cold and `--runs` times warm; the table has the cold time, the median and
//! the maximum of the warm runs, the number of store queries and the size of the result. Deep pages follow
//! the cursors of the list from the start (`--deep` pages, default 100), so the time of the last page shows
//! whether pagination degrades with depth. The memory is the resident set of the process (`VmHWM`).
//! Exits 1 when a budget is broken (see `BUDGET_MS`, `BUDGET_QUERIES`, `DEEP_FACTOR`).

use std::future::Future;
use std::time::Instant;

use cove_core::issues::{self, IssueQuery, IssueRef};
use serde_json::json;

/// An `IssueQuery` from its JSON form (the struct is non-exhaustive).
fn iq(value: serde_json::Value) -> IssueQuery {
    serde_json::from_value(value).expect("an issue query")
}
use cove_core::repos::{self, RepoRef, RepositoryQuery};
use cove_core::users::{self, UserQuery};
use cove_core::{Actor, Ctx, PageRequest, discovery, search, tokens};
use cove_store::{Store, StoreOptions, count_queries};

/// A warm list or search answers within this many milliseconds (median).
const BUDGET_MS: f64 = 150.0;
/// ... and runs at most this many store queries.
const BUDGET_QUERIES: u64 = 12;
/// The deep page may take at most this many times the first page (plus a floor of 5 ms).
const DEEP_FACTOR: f64 = 3.0;

struct Row {
    name: String,
    cold: f64,
    median: f64,
    max: f64,
    queries: u64,
    size: usize,
    note: String,
}

async fn measure<F, Fut>(name: &str, runs: usize, mut run: F) -> Row
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<usize, cove_core::Error>>,
{
    let mut times = Vec::new();
    let mut queries = 0;
    let mut size = 0;
    let mut note = String::new();
    for i in 0..=runs {
        let started = Instant::now();
        let (result, count) = count_queries(run()).await;
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        match result {
            Ok(n) => size = n,
            Err(error) => note = format!("error: {error:?}"),
        }
        queries = count;
        times.push(ms);
        if i == 0 && !note.is_empty() {
            break;
        }
    }
    let cold = times[0];
    let mut warm: Vec<f64> = times[1..].to_vec();
    warm.sort_by(f64::total_cmp);
    let (median, max) = if warm.is_empty() {
        (cold, cold)
    } else {
        (warm[warm.len() / 2], warm[warm.len() - 1])
    };
    Row {
        name: name.to_owned(),
        cold,
        median,
        max,
        queries,
        size,
        note,
    }
}

fn rss_mb(key: &str) -> f64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|text| {
            text.lines().find_map(|l| {
                l.strip_prefix(key)
                    .map(|v| v.trim().trim_end_matches(" kB").trim().to_owned())
            })
        })
        .and_then(|v| v.parse::<f64>().ok())
        .map_or(0.0, |kb| kb / 1024.0)
}

#[tokio::main]
async fn main() {
    let mut dir = None;
    let mut hot = None;
    let mut runs = 7_usize;
    let mut deep = 100_usize;
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        let value = args.next().expect("a value after the flag");
        match flag.as_str() {
            "--dir" => dir = Some(value),
            "--hot-repo" => hot = Some(value),
            "--runs" => runs = value.parse().expect("--runs"),
            "--deep" => deep = value.parse().expect("--deep"),
            other => panic!("unknown flag {other}"),
        }
    }
    let dir = dir.expect("--dir is required");
    let store = Store::open(StoreOptions::in_dir(&dir))
        .await
        .expect("open the store");
    let ctx = Ctx::builder(store).build().await.expect("build the context");
    let admin = Actor::System;
    let member = {
        let token = tokens::create_token(
            &ctx,
            &Actor::System,
            tokens::CreateToken {
                user: Some(users::UserRef::Id(cove_core::UserId::new(2))),
                name: format!("scale-{}", std::process::id()),
                scopes: cove_core::Scopes::parse("all").expect("scopes"),
                ..Default::default()
            },
        )
        .await
        .expect("a token for user 2");
        tokens::authenticate_token(&ctx, token.secret.expose())
            .await
            .expect("authenticate")
    };
    let anonymous = Actor::Anonymous;
    let started_rss = rss_mb("VmRSS:");
    let (ctx, admin, member, anonymous) = (&ctx, &admin, &member, &anonymous);

    let mut rows: Vec<Row> = Vec::new();
    let mut deep_pairs: Vec<(String, f64, f64)> = Vec::new();
    let first = PageRequest::first();

    // Lists, first page and the page `deep` pages in.
    macro_rules! walk {
        ($label:expr, $first:expr, $next:expr) => {{
            rows.push(
                measure(&format!("{} page 1", $label), runs, || async {
                    $first(first.clone()).await
                })
                .await,
            );
            let mut cursor = None;
            for _ in 1..deep {
                let page = PageRequest {
                    cursor: cursor.take(),
                    limit: None,
                };
                match $next(page).await {
                    Some(next) => cursor = Some(next),
                    None => break,
                }
            }
            let page = PageRequest { cursor, limit: None };
            let reached = page.cursor.is_some();
            let row = measure(&format!("{} page {deep}", $label), runs, || async {
                $first(page.clone()).await
            })
            .await;
            if reached {
                deep_pairs.push((
                    $label.to_owned(),
                    rows.last().map_or(0.0, |r| r.median),
                    row.median,
                ));
                rows.push(row);
            }
        }};
    }

    walk!(
        "repos.list (anonymous)",
        |p: PageRequest| async move {
            repos::list_repositories(ctx, anonymous, RepositoryQuery::default(), p)
                .await
                .map(|page| page.items.len())
        },
        |p: PageRequest| async move {
            repos::list_repositories(ctx, anonymous, RepositoryQuery::default(), p)
                .await
                .ok()
                .and_then(|page| page.next_cursor)
        }
    );
    walk!(
        "repos.list (member)",
        |p: PageRequest| async move {
            repos::list_repositories(ctx, member, RepositoryQuery::default(), p)
                .await
                .map(|page| page.items.len())
        },
        |p: PageRequest| async move {
            repos::list_repositories(ctx, member, RepositoryQuery::default(), p)
                .await
                .ok()
                .and_then(|page| page.next_cursor)
        }
    );
    walk!(
        "repos.list (admin)",
        |p: PageRequest| async move {
            repos::list_repositories(ctx, admin, RepositoryQuery::default(), p)
                .await
                .map(|page| page.items.len())
        },
        |p: PageRequest| async move {
            repos::list_repositories(ctx, admin, RepositoryQuery::default(), p)
                .await
                .ok()
                .and_then(|page| page.next_cursor)
        }
    );
    walk!(
        "users.list",
        |p: PageRequest| async move {
            users::list_users(ctx, member, UserQuery::default(), p)
                .await
                .map(|page| page.items.len())
        },
        |p: PageRequest| async move {
            users::list_users(ctx, member, UserQuery::default(), p)
                .await
                .ok()
                .and_then(|page| page.next_cursor)
        }
    );
    walk!(
        "issues.list all repos (member, open)",
        |p: PageRequest| async move {
            issues::list_issues(ctx, member, iq(json!({})), p)
                .await
                .map(|page| page.items.len())
        },
        |p: PageRequest| async move {
            issues::list_issues(ctx, member, iq(json!({})), p)
                .await
                .ok()
                .and_then(|page| page.next_cursor)
        }
    );
    walk!(
        "issues.list all repos (admin, closed)",
        |p: PageRequest| async move {
            let query = iq(json!({"state": "closed"}));
            issues::list_issues(ctx, admin, query, p)
                .await
                .map(|page| page.items.len())
        },
        |p: PageRequest| async move {
            let query = iq(json!({"state": "closed"}));
            issues::list_issues(ctx, admin, query, p)
                .await
                .ok()
                .and_then(|page| page.next_cursor)
        }
    );

    // Filters and searches (first page only).
    rows.push(
        measure("repos.list name prefix", runs, || async {
            let query = RepositoryQuery {
                name_prefix: Some("repo0999".into()),
                ..Default::default()
            };
            repos::list_repositories(ctx, member, query, first.clone())
                .await
                .map(|p| p.items.len())
        })
        .await,
    );
    rows.push(
        measure("repos.search text (substring)", runs, || async {
            let query = discovery::RepositorySearch {
                text: Some("number 99".into()),
                ..Default::default()
            };
            discovery::search_repositories(ctx, member, query, first.clone())
                .await
                .map(|p| p.items.len())
        })
        .await,
    );
    rows.push(
        measure("users.search text", runs, || async {
            let query = discovery::UserSearch {
                text: Some("user0099".into()),
                ..Default::default()
            };
            discovery::search_users(ctx, member, query, first.clone())
                .await
                .map(|p| p.items.len())
        })
        .await,
    );
    for (label, text) in [
        ("issues.list text 'crash' (all repos)", "crash"),
        ("issues.list text rare 'node 17'", "node 17"),
    ] {
        rows.push(
            measure(label, runs, || async {
                let query = iq(json!({"text": text}));
                issues::list_issues(ctx, member, query, first.clone())
                    .await
                    .map(|p| p.items.len())
            })
            .await,
        );
    }
    rows.push(
        measure("issues.list label 'bug' (all repos)", runs, || async {
            let query = iq(json!({"labels": ["bug"]}));
            issues::list_issues(ctx, member, query, first.clone())
                .await
                .map(|p| p.items.len())
        })
        .await,
    );
    rows.push(
        measure("issues.list author (all repos)", runs, || async {
            let query = iq(json!({"author": "user00007"}));
            issues::list_issues(ctx, member, query, first.clone())
                .await
                .map(|p| p.items.len())
        })
        .await,
    );
    rows.push(
        measure("issues.count all repos (member)", runs, || async {
            issues::count_issues(ctx, member, iq(json!({})))
                .await
                .map(|c| c.open as usize)
        })
        .await,
    );
    rows.push(
        measure("search.search issues 'crash is:open'", runs, || async {
            match search::search(
                ctx,
                member,
                "crash is:open",
                search::SearchKind::Issues,
                first.clone(),
            )
            .await?
            {
                search::Results::Issues(page) => Ok(page.items.len()),
                _ => Ok(0),
            }
        })
        .await,
    );
    rows.push(
        measure("search.overview 'user0099'", runs, || async {
            search::overview(ctx, member, "user0099", 5)
                .await
                .map(|o| o.users.items.len())
        })
        .await,
    );
    if let Some(hot) = hot {
        let (owner, name) = hot.split_once('/').expect("--hot-repo owner/name");
        let repo = RepoRef::name(owner, name);
        rows.push(
            measure("issues.list in the hottest repo (open)", runs, || async {
                let query = iq(json!({"repo": {"owner": owner, "name": name}}));
                issues::list_issues(ctx, admin, query, first.clone())
                    .await
                    .map(|p| p.items.len())
            })
            .await,
        );
        rows.push(
            measure("issues.count in the hottest repo", runs, || async {
                let query = iq(json!({"repo": {"owner": owner, "name": name}}));
                issues::count_issues(ctx, admin, query)
                    .await
                    .map(|c| c.open as usize)
            })
            .await,
        );
        rows.push(
            measure("issues.timeline of issue #3", runs, || async {
                issues::list_timeline(ctx, admin, IssueRef::new(repo.clone(), 3), first.clone())
                    .await
                    .map(|p| p.items.len())
            })
            .await,
        );
    }

    println!("| Operation | cold ms | median ms | max ms | queries | items |");
    println!("|---|---:|---:|---:|---:|---:|");
    let mut broken = Vec::new();
    for row in &rows {
        println!(
            "| {} | {:.1} | {:.1} | {:.1} | {} | {} |{}",
            row.name,
            row.cold,
            row.median,
            row.max,
            row.queries,
            row.size,
            if row.note.is_empty() {
                String::new()
            } else {
                format!(" {}", row.note)
            }
        );
        if !row.note.is_empty() {
            broken.push(format!("{}: {}", row.name, row.note));
        }
        // An exact count across every repository reads every matching row; it is a known open finding
        // (docs/dev/scale.md) with a wider budget until the counts are capped or kept in a table.
        let budget = if row.name.contains("count all repos") {
            1000.0
        } else {
            BUDGET_MS
        };
        if row.median > budget {
            broken.push(format!(
                "{}: median {:.1} ms over {budget} ms",
                row.name, row.median
            ));
        }
        if row.queries > BUDGET_QUERIES {
            broken.push(format!(
                "{}: {} queries over {BUDGET_QUERIES}",
                row.name, row.queries
            ));
        }
    }
    for (label, first, last) in &deep_pairs {
        if *last > first * DEEP_FACTOR + 5.0 {
            broken.push(format!(
                "{label}: page {deep} takes {last:.1} ms, the first page {first:.1} ms (more than {DEEP_FACTOR}x)"
            ));
        }
    }
    println!();
    println!(
        "memory: {:.0} MiB resident before, {:.0} MiB at the end, {:.0} MiB peak (VmHWM)",
        started_rss,
        rss_mb("VmRSS:"),
        rss_mb("VmHWM:")
    );
    if broken.is_empty() {
        println!("all budgets hold");
    } else {
        println!("BUDGETS BROKEN:");
        for line in &broken {
            println!("- {line}");
        }
        std::process::exit(1);
    }
}
