#![allow(clippy::print_stderr)]
//! A synthetic large instance (M47, E14.18; docs/dev/scale.md): users, repositories, issues, comments,
//! labels and stars written straight into a new database with set-based SQL, so a million issues take
//! minutes, not hours. The rows are valid for the services (every NOT NULL column, the per-repository
//! issue numbers, `issue_indexes`, the search tables through their triggers); the repositories have no git
//! directory on disk, so only the database-backed services (lists, searches, counters) can be measured.
//!
//! ```text
//! cargo run --release -p cove-store --example synthetic_instance -- \
//!     --dir /path/to/data [--users 10000] [--repos 100000] [--issues 1000000] [--scale 0.1]
//! ```
//!
//! The data is deterministic. The distribution is skewed on purpose: a few users own many repositories, a
//! few repositories hold many issues, 70 % of the repositories are public, 85 % of the issues are closed.

use std::path::PathBuf;
use std::time::Instant;

use cove_store::{Store, StoreOptions};

struct Args {
    dir: PathBuf,
    users: i64,
    repos: i64,
    issues: i64,
}

fn parse() -> Result<Args, String> {
    let mut dir = None;
    let (mut users, mut repos, mut issues) = (10_000_i64, 100_000_i64, 1_000_000_i64);
    let mut scale = 1.0_f64;
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "--dir" => dir = Some(PathBuf::from(value()?)),
            "--users" => users = value()?.parse().map_err(|e| format!("--users: {e}"))?,
            "--repos" => repos = value()?.parse().map_err(|e| format!("--repos: {e}"))?,
            "--issues" => issues = value()?.parse().map_err(|e| format!("--issues: {e}"))?,
            "--scale" => scale = value()?.parse().map_err(|e| format!("--scale: {e}"))?,
            other => return Err(format!("unknown flag {other}")),
        }
    }
    let scaled = |n: i64| ((n as f64 * scale) as i64).max(1);
    Ok(Args {
        dir: dir.ok_or("--dir is required")?,
        users: scaled(users),
        repos: scaled(repos),
        issues: scaled(issues),
    })
}

/// A recursive series 1..=n as a CTE named `n(i)`.
const SERIES: &str = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < $1)";

#[tokio::main]
async fn main() {
    let args = match parse() {
        Ok(args) => args,
        Err(message) => {
            eprintln!("error: {message}");
            std::process::exit(2);
        }
    };
    std::fs::create_dir_all(&args.dir).expect("create the directory");
    let store = Store::open(StoreOptions::in_dir(&args.dir))
        .await
        .expect("open the store");
    let t0 = Instant::now();
    let step = |what: &str| eprintln!("[{:>7.1}s] {what}", t0.elapsed().as_secs_f64());
    let now: i64 = 1_800_000_000_000;
    let day: i64 = 86_400_000;

    let mut tx = store.write().await.expect("begin");
    // Users: user 1 is the administrator. Names `user00001`; every 50th is an organization.
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "{SERIES} INSERT INTO users (id, name, lower_name, email, lower_email, display_name, is_admin, state, \
         password_hash, created_at, updated_at, kind, visibility) \
         SELECT i, 'user' || printf('%05d', i), 'user' || printf('%05d', i), \
                'user' || printf('%05d', i) || '@example.org', 'user' || printf('%05d', i) || '@example.org', \
                'User ' || i, CASE WHEN i = 1 THEN 1 ELSE 0 END, 'active', NULL, \
                $2 - (($1 - i) * 3600000), $2 - (($1 - i) * 3600000), \
                CASE WHEN i % 50 = 0 THEN 'organization' ELSE 'user' END, 'public' FROM n"
    )))
    .bind(args.users)
    .bind(now)
    .execute(&mut tx)
    .await
    .expect("users");
    step(&format!("{} users", args.users));

    // Repositories: the owner is skewed (the square puts a tenth of the repositories on the first percent
    // of the users); 70 % public, the others private.
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "{SERIES} INSERT INTO repositories (id, owner_id, name, lower_name, description, default_branch, \
         object_format, is_empty, git_size, created_at, updated_at, visibility, star_count, languages) \
         SELECT i, 1 + ((i % 10 = 0) * ((i * i) % MAX(1, $2 / 100)) + (i % 10 <> 0) * (i % $2)), \
                'repo' || printf('%06d', i), 'repo' || printf('%06d', i), \
                'Synthetic repository number ' || i || ' for the large instance tests', 'main', 'sha1', 0, \
                (i % 1000) * 1024, $3 - (($1 - i) * 600000), $3 - (($1 - i) * 600000), \
                CASE WHEN i % 10 < 7 THEN 'public' ELSE 'private' END, 0, '' FROM n"
    )))
    .bind(args.repos)
    .bind(args.users)
    .bind(now)
    .execute(&mut tx)
    .await
    .expect("repositories");
    // The name is unique per owner: make it so (the generator's owner function may repeat a name only if
    // two repositories got the same number, which cannot happen).
    step(&format!("{} repositories", args.repos));

    // Issues: the repository is skewed (a tenth of the issues on the first percent of the repositories);
    // the number is the rank inside the repository.
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "{SERIES} INSERT INTO issues (id, repository_id, number, kind, title, body, author_id, is_closed, closed_at, \
         comment_count, created_at, updated_at) \
         SELECT i, repo, ROW_NUMBER() OVER (PARTITION BY repo ORDER BY i), 'issue', \
                'Issue ' || i || ' ' || CASE i % 8 WHEN 0 THEN 'crash on start' WHEN 1 THEN 'slow page load' \
                  WHEN 2 THEN 'wrong colour' WHEN 3 THEN 'cannot push' WHEN 4 THEN 'docs typo' \
                  WHEN 5 THEN 'feature request' WHEN 6 THEN 'timeout in webhook' ELSE 'login problem' END \
                  || ' in module ' || (i % 97), \
                'The problem number ' || i || ' happens when the user opens module ' || (i % 97) \
                  || ' and waits. See also the logs of node ' || (i % 31) || '.', \
                1 + (i % $3), CASE WHEN i % 100 < 85 THEN 1 ELSE 0 END, \
                CASE WHEN i % 100 < 85 THEN $4 - (($1 - i) * 1000) + 3600000 ELSE NULL END, \
                CASE WHEN i % 3 = 0 THEN 1 ELSE 0 END, \
                $4 - (($1 - i) * 1000), $4 - (($1 - i) * 1000) \
         FROM (SELECT i, 1 + ((i % 10 = 0) * ((i * i) % MAX(1, $2 / 100)) + (i % 10 <> 0) * (i % $2)) AS repo FROM n)"
    )))
    .bind(args.issues)
    .bind(args.repos)
    .bind(args.users)
    .bind(now)
    .execute(&mut tx)
    .await
    .expect("issues");
    step(&format!(
        "{} issues (the search index is filled by triggers)",
        args.issues
    ));

    sqlx::query(
        "INSERT INTO issue_indexes (repository_id, max_index) SELECT repository_id, MAX(number) FROM issues GROUP BY repository_id",
    )
    .execute(&mut tx)
    .await
    .expect("issue indexes");

    // One comment on every third issue (the count is on the issue already).
    sqlx::query(
        "INSERT INTO issue_timeline (issue_id, kind, actor_id, body, created_at, updated_at) \
         SELECT id, 'comment', 1 + ((id * 7) % $1), 'A comment on issue ' || id || ': thanks, will look into it.', \
                created_at + 60000, created_at + 60000 FROM issues WHERE id % 3 = 0",
    )
    .bind(args.users)
    .execute(&mut tx)
    .await
    .expect("comments");
    step("comments");

    // Three labels per repository, and one of them on every other issue.
    sqlx::query(
        "INSERT INTO labels (repository_id, name, lower_name, color, created_at, updated_at) \
         SELECT r.id, l.name, l.name, l.color, r.created_at, r.created_at FROM repositories r \
         CROSS JOIN (SELECT 'bug' AS name, 'd73a4a' AS color UNION ALL SELECT 'feature', 'a2eeef' \
                     UNION ALL SELECT 'docs', '0075ca') l",
    )
    .execute(&mut tx)
    .await
    .expect("labels");
    sqlx::query(
        "INSERT INTO issue_labels (issue_id, label_id, created_at) \
         SELECT i.id, (SELECT lb.id FROM labels lb WHERE lb.repository_id = i.repository_id \
                       AND lb.lower_name = CASE i.id % 3 WHEN 0 THEN 'bug' WHEN 1 THEN 'feature' ELSE 'docs' END), \
                i.created_at FROM issues i WHERE i.id % 2 = 0",
    )
    .execute(&mut tx)
    .await
    .expect("issue labels");
    step("labels");

    // Stars: three per repository from pseudo-random users, and the counters that go with them.
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "{SERIES} INSERT OR IGNORE INTO repository_stars (repository_id, user_id, created_at) \
         SELECT 1 + ((i - 1) % $2), 1 + ((i * 7919 + ((i - 1) / $2) * 101) % $3), $4 FROM n"
    )))
    .bind(args.repos * 3)
    .bind(args.repos)
    .bind(args.users)
    .bind(now)
    .execute(&mut tx)
    .await
    .expect("stars");
    sqlx::query(
        "UPDATE repositories SET star_count = (SELECT COUNT(*) FROM repository_stars s WHERE s.repository_id = repositories.id)",
    )
    .execute(&mut tx)
    .await
    .expect("star counts");
    step("stars");
    tx.commit().await.expect("commit");
    let _ = day;

    // The planner's statistics, as `PRAGMA optimize` leaves them after the first real use.
    sqlx::query("ANALYZE").execute(store.reader()).await.ok();
    step("done");
    eprintln!("data directory: {}", args.dir.display());
}
