//! Shared fixture of the code page tests: alice's repositories `demo`, `blank` and `secret` on a server.

use cove_core::repos::{self, CreateRepository, Visibility};
use cove_core::users::{self, CreateUser, UserRef};
use cove_core::{Actor, Ctx};
use cove_test::{GitClient, RepoFixture, TestServer};

const README: &str = "# Demo\n\nSee [the guide](docs/guide.md) and ![logo](img/logo.png).\n";

#[allow(dead_code, reason = "each test file uses some of the fields")]
pub struct World {
    pub server: TestServer,
    /// The commit `main` points at.
    pub tip: String,
}

async fn create(ctx: &Ctx, name: &str, visibility: Visibility) -> cove_core::repos::Repository {
    repos::create_repository(
        ctx,
        &Actor::System,
        CreateRepository {
            owner: Some(UserRef::Name("alice".to_owned())),
            name: name.to_owned(),
            visibility,
            description: Some("A demo".to_owned()),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

/// alice's public `demo` (branches `main`, `feature/alpha/one`, `release`; tags `v1`, `release/1.0`; a
/// symbolic link and a submodule), her empty `blank` and her private `secret`.
pub async fn world(quick_budget_ms: Option<u64>) -> Option<World> {
    let git = GitClient::find()?;
    let server = TestServer::builder()
        .settings(|s| {
            if let Some(ms) = quick_budget_ms {
                s.last_commits.quick_budget_ms = ms;
            }
        })
        .start()
        .await;
    let ctx = server.services();
    let admin = CreateUser {
        name: "root".into(),
        email: "root@example.com".into(),
        password: Some(users::Password::new("a long setup passphrase")),
        ..Default::default()
    };
    users::bootstrap_admin(ctx, &Actor::System, admin).await.unwrap();
    users::create_user(
        ctx,
        &Actor::System,
        CreateUser {
            name: "alice".into(),
            email: "alice@example.org".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let demo = create(ctx, "demo", Visibility::Public).await;
    create(ctx, "blank", Visibility::Public).await;
    let secret = create(ctx, "secret", Visibility::Private).await;

    let work = git.env().work_dir().join("demo-fixture");
    let fixture = RepoFixture::new()
        .commit(
            "first commit",
            &[
                ("README.md", README),
                ("src/main.rs", "fn main() {}\n"),
                ("src/lib.rs", "pub fn lib() {}\n"),
                ("docs/guide.md", "Guide\n"),
                ("a b/space.txt", "with a space\n"),
                ("Makefile", "all:\n"),
            ],
        )
        .tag("v1")
        .tag("release/1.0")
        .branch("feature/alpha/one")
        .commit("branch work", &[("feature.txt", "on the branch\n")])
        .checkout("main")
        .branch("release")
        .checkout("main")
        .build(&git, &work);
    // A symbolic link and a submodule on main.
    std::os::unix::fs::symlink("README.md", work.join("link-to-readme")).unwrap();
    let branch_tip = fixture.rev_parse("feature/alpha/one");
    git.run(
        &work,
        [
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{branch_tip},vendor/lib"),
        ],
    );
    git.run(&work, ["add", "link-to-readme"]);
    git.run(&work, ["commit", "-q", "-m", "links and a submodule"]);
    let tip = git.run(&work, ["rev-parse", "main"]).trim().to_owned();
    for repo in [&demo, &secret] {
        git.run(
            &work,
            [
                "push",
                "-q",
                "--mirror",
                server.repo_dir(repo.id).to_str().unwrap(),
            ],
        );
    }
    Some(World { server, tip })
}
