//! The push policy matrix (E11.21): one generated table over interface (HTTP, SSH, MCP), role and rule that
//! proves no way of changing a reference bypasses branch and tag protection. Every cell sets up its own
//! reference on the server, makes the change as the role through the interface, and compares what the
//! repository holds afterwards with what the one oracle ([`allowed`]) says. Web and API join when they
//! exist (their handlers call the same services as the MCP tools).
//!
//! Rules (all in repository `alice/demo`):
//!
//! | Pattern | Rule |
//! |---|---|
//! | `open/**` | protected but loose: force push and deletion allowed |
//! | `locked/**` | `restrict_push` to carol, no force push, no deletion; administrators exempt |
//! | `pr/**` | `require_pull_request`, `enforce_admins`: nobody pushes directly |
//! | tags `v*` | carol and the administrators |
//!
//! Roles: alice owns the repository (administrator), bob writes, carol writes and is on the lists, dave only
//! reads.

use std::path::PathBuf;

use cove_core::Actor;
use cove_core::Scopes;
use cove_core::code_write::{self, CreateBranch, CreateTag};
use cove_core::collaborators::{AddCollaborator, add_collaborator};
use cove_core::protection::{self, CreateProtectionRule, RuleKind};
use cove_core::repos::{self, CreateRepository, RepoRef, Role as RepoRole, Visibility};
use cove_core::ssh_keys::{self, AddSshKey};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, UserRef};
use cove_test::{ClientKey, GitClient, SshClient, TestServer};
use serde_json::json;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Who {
    Admin,
    Writer,
    Listed,
    Reader,
}

impl Who {
    const ALL: [Who; 4] = [Who::Admin, Who::Writer, Who::Listed, Who::Reader];

    fn user(self) -> &'static str {
        match self {
            Who::Admin => "alice",
            Who::Writer => "bob",
            Who::Listed => "carol",
            Who::Reader => "dave",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    Open,
    Locked,
    PullRequestOnly,
    Tag,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    /// A fast-forward push (a commit on the reference).
    Update,
    /// A push of an unrelated commit.
    Force,
    Delete,
    Create,
}

impl Op {
    fn word(self) -> &'static str {
        match self {
            Op::Update => "update",
            Op::Force => "force",
            Op::Delete => "delete",
            Op::Create => "create",
        }
    }
}

/// The oracle: whether `who` may do `op` in `scope`.
fn allowed(who: Who, scope: Scope, op: Op) -> bool {
    if who == Who::Reader {
        return false;
    }
    match scope {
        Scope::Open => true,
        Scope::Locked => match who {
            Who::Admin => true,
            Who::Listed => matches!(op, Op::Update | Op::Create),
            _ => false,
        },
        Scope::PullRequestOnly => false,
        // A tag has no force push of its own: moving it is a force update, deleting it a delete.
        Scope::Tag => matches!(who, Who::Admin | Who::Listed),
    }
}

/// The cells of the matrix: scope and operation. A tag is created or deleted (moving needs `--force`, which
/// the update rule treats like any change).
fn cells() -> Vec<(Scope, Op)> {
    let mut cells = Vec::new();
    for scope in [Scope::Open, Scope::Locked, Scope::PullRequestOnly] {
        for op in [Op::Update, Op::Force, Op::Delete, Op::Create] {
            cells.push((scope, op));
        }
    }
    cells.push((Scope::Tag, Op::Create));
    cells.push((Scope::Tag, Op::Delete));
    cells
}

fn reference(scope: Scope, interface: &str, who: Who, op: Op) -> String {
    let name = format!("{interface}-{}-{}", who.user(), op.word());
    match scope {
        Scope::Open => format!("refs/heads/open/{name}"),
        Scope::Locked => format!("refs/heads/locked/{name}"),
        Scope::PullRequestOnly => format!("refs/heads/pr/{name}"),
        Scope::Tag => format!("refs/tags/v-{name}"),
    }
}

struct Lab {
    server: TestServer,
    git: GitClient,
    ssh: Option<SshClient>,
    keys: Vec<(Who, ClientKey)>,
    tokens: Vec<(Who, String)>,
    work: PathBuf,
    base: String,
    child: String,
    orphan: String,
}

async fn lab() -> Option<Lab> {
    let git = GitClient::find()?;
    let ssh = SshClient::find();
    let server = TestServer::start().await;
    let ctx = server.services();
    let mut keys = Vec::new();
    let mut tokens_by = Vec::new();
    for who in Who::ALL {
        let name = who.user();
        users::create_user(
            ctx,
            &Actor::System,
            CreateUser {
                name: name.into(),
                email: format!("{name}@example.org"),
                ..Default::default()
            },
        )
        .await
        .expect("create a user");
        let secret = tokens::create_token(
            ctx,
            &Actor::System,
            CreateToken {
                user: Some(UserRef::Name(name.into())),
                name: "matrix".into(),
                scopes: Scopes::parse("all").expect("scopes"),
                ..Default::default()
            },
        )
        .await
        .expect("create a token")
        .secret
        .expose()
        .to_owned();
        tokens_by.push((who, secret));
        if let Some(ssh) = &ssh {
            let key = ssh.keygen(name, "ed25519");
            ssh_keys::add_key(
                ctx,
                &Actor::System,
                AddSshKey {
                    user: Some(UserRef::Name(name.into())),
                    title: None,
                    key: key.public.clone(),
                },
            )
            .await
            .expect("add the key");
            keys.push((who, key));
        }
    }
    repos::create_repository(
        ctx,
        &Actor::System,
        CreateRepository {
            owner: Some(UserRef::Name("alice".into())),
            name: "demo".into(),
            visibility: Visibility::Private,
            ..Default::default()
        },
    )
    .await
    .expect("create the repository");
    for (user, role) in [
        ("bob", RepoRole::Write),
        ("carol", RepoRole::Write),
        ("dave", RepoRole::Read),
    ] {
        add_collaborator(
            ctx,
            &Actor::System,
            AddCollaborator {
                repo: RepoRef::name("alice", "demo"),
                user: UserRef::Name(user.into()),
                role,
            },
        )
        .await
        .expect("add a collaborator");
    }

    // The local repository: a base commit, a child of it and an unrelated one.
    let work = git.env().work_dir().join("local");
    git.run(
        git.env().work_dir(),
        ["init", "-q", "-b", "main", work.to_str().unwrap()],
    );
    let commit = |name: &str| -> String {
        std::fs::write(work.join(format!("{name}.txt")), format!("{name}\n")).unwrap();
        git.run(&work, ["add", "-A"]);
        git.run(&work, ["commit", "-q", "-m", name]);
        git.run(&work, ["rev-parse", "HEAD"]).trim().to_owned()
    };
    let base = commit("base");
    git.run(&work, ["checkout", "-q", "-b", "child"]);
    let child = commit("child");
    git.run(&work, ["checkout", "-q", "--orphan", "other"]);
    git.run(&work, ["rm", "-rf", "-q", "."]);
    let orphan = commit("orphan");
    git.run(&work, ["checkout", "-q", "main"]);

    let lab = Lab {
        server,
        git,
        ssh,
        keys,
        tokens: tokens_by,
        work,
        base,
        child,
        orphan,
    };
    // The first push (before any rule) as the owner.
    lab.git
        .command(&lab.work)
        .args(["push", "-q", &lab.http_url(Who::Admin), "main"])
        .output()
        .assert_success();
    lab.rules().await;
    Some(lab)
}

impl Lab {
    fn http_url(&self, who: Who) -> String {
        let token = &self.tokens.iter().find(|(w, _)| *w == who).expect("token").1;
        self.server
            .url("/alice/demo.git")
            .replacen("http://", &format!("http://{}:{token}@", who.user()), 1)
    }

    fn ssh_url(&self) -> String {
        format!("ssh://git@{}/alice/demo.git", self.server.ssh_addr())
    }

    async fn rules(&self) {
        let ctx = self.server.services();
        let repo = RepoRef::name("alice", "demo");
        let mut open = CreateProtectionRule::new(repo.clone(), RuleKind::Branch, "open/**");
        open.allow_force_push = true;
        open.allow_deletion = true;
        let mut locked = CreateProtectionRule::new(repo.clone(), RuleKind::Branch, "locked/**");
        locked.restrict_push = true;
        locked.push_allow.users.push("carol".into());
        let mut pr = CreateProtectionRule::new(repo.clone(), RuleKind::Branch, "pr/**");
        pr.require_pull_request = true;
        pr.enforce_admins = true;
        let mut tags = CreateProtectionRule::new(repo, RuleKind::Tag, "v*");
        tags.push_allow.users.push("carol".into());
        for rule in [open, locked, pr, tags] {
            protection::create_protection_rule(ctx, &Actor::System, rule)
                .await
                .expect("create a rule");
        }
    }

    /// The commit a reference holds on the server.
    async fn tip(&self, reference: &str) -> Option<String> {
        cove_core::code::resolve_revision(
            self.server.services(),
            &Actor::System,
            RepoRef::name("alice", "demo"),
            Some(reference),
        )
        .await
        .ok()
        .map(|r| r.commit)
    }

    /// Makes the reference exist at the base commit (as the server itself).
    async fn seed(&self, scope: Scope, reference: &str) {
        let ctx = self.server.services();
        let repo = RepoRef::name("alice", "demo");
        if scope == Scope::Tag {
            let name = reference.strip_prefix("refs/tags/").unwrap();
            code_write::create_tag(
                ctx,
                &Actor::System,
                CreateTag {
                    repo,
                    name: name.into(),
                    target: Some("main".into()),
                    message: None,
                },
            )
            .await
            .expect("seed a tag");
        } else {
            let name = reference.strip_prefix("refs/heads/").unwrap();
            code_write::create_branch(
                ctx,
                &Actor::System,
                CreateBranch {
                    repo,
                    name: name.into(),
                    start: Some("main".into()),
                },
            )
            .await
            .expect("seed a branch");
        }
    }

    fn refspec(&self, op: Op, reference: &str) -> String {
        match op {
            Op::Update => format!("{}:{reference}", self.child),
            Op::Force => format!("+{}:{reference}", self.orphan),
            Op::Delete => format!(":{reference}"),
            Op::Create => format!("{}:{reference}", self.base),
        }
    }

    /// Whether the change happened, from what the repository holds.
    async fn happened(&self, op: Op, reference: &str) -> bool {
        let tip = self.tip(reference).await;
        match op {
            Op::Update => tip.as_deref() == Some(self.child.as_str()),
            Op::Force => tip.as_deref() == Some(self.orphan.as_str()),
            Op::Delete => tip.is_none(),
            Op::Create => tip.is_some(),
        }
    }

    fn push(&self, interface: &str, who: Who, refspec: &str) -> cove_test::ClientOutput {
        let mut command = self.git.command(&self.work);
        let url = if interface == "ssh" {
            let ssh = self.ssh.as_ref().expect("ssh");
            let key = &self.keys.iter().find(|(w, _)| *w == who).expect("key").1;
            command = command.env("GIT_SSH_COMMAND", ssh.git_ssh_command(key));
            self.ssh_url()
        } else {
            self.http_url(who)
        };
        // The outcome is read from the repository; the client's output says why it was refused.
        command.args(["push", "-q", &url, refspec]).output()
    }
}

fn mcp_tool(op: Op, scope: Scope) -> Option<&'static str> {
    match (scope, op) {
        (_, Op::Force) => None,
        (Scope::Tag, Op::Create) => Some("create_tag"),
        (Scope::Tag, Op::Delete) => Some("delete_tag"),
        (_, Op::Delete) => Some("delete_branch"),
        (_, Op::Create) => Some("create_branch"),
        (_, Op::Update) => Some("commit_files"),
    }
}

async fn run_git_interface(interface: &str) {
    let Some(lab) = lab().await else { return };
    if interface == "ssh" && lab.ssh.is_none() {
        return;
    }
    let mut failures = Vec::new();
    let mut count = 0;
    for who in Who::ALL {
        for (scope, op) in cells() {
            let reference = reference(scope, interface, who, op);
            if op != Op::Create {
                lab.seed(scope, &reference).await;
            }
            let out = lab.push(interface, who, &lab.refspec(op, &reference));
            let did = lab.happened(op, &reference).await;
            let expect = allowed(who, scope, op);
            count += 1;
            if !expect && who != Who::Reader && !out.stderr().contains("is protected by the rule") {
                failures.push(format!(
                    "{interface} {who:?} {scope:?} {op:?}: refused without the rule's reason: {}",
                    out.stderr()
                ));
            }
            if did != expect {
                failures.push(format!(
                    "{interface} {who:?} {scope:?} {op:?}: expected {}, the repository says {}",
                    if expect { "allowed" } else { "refused" },
                    if did { "changed" } else { "unchanged" }
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {count} cells differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
    lab.server.assert_no_child_processes();
    lab.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_matrix_holds_over_http() {
    run_git_interface("http").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_matrix_holds_over_ssh() {
    run_git_interface("ssh").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_matrix_holds_through_mcp() {
    let Some(lab) = lab().await else { return };
    let url = lab.server.url("/mcp?toolsets=all");
    let mut clients = Vec::new();
    for who in Who::ALL {
        let token = lab.tokens.iter().find(|(w, _)| *w == who).unwrap().1.clone();
        clients.push((who, cove_test::McpClient::connect(&url, Some(&token)).await));
    }
    let repo = json!({"owner": "alice", "name": "demo"});
    let mut failures = Vec::new();
    let mut count = 0;
    for (who, client) in &clients {
        for (scope, op) in cells() {
            let Some(tool) = mcp_tool(op, scope) else { continue };
            let reference = reference(scope, "mcp", *who, op);
            if op != Op::Create {
                lab.seed(scope, &reference).await;
            }
            let short = reference
                .strip_prefix("refs/heads/")
                .or_else(|| reference.strip_prefix("refs/tags/"))
                .unwrap();
            let arguments = match tool {
                "commit_files" => json!({"repository": repo, "branch": short, "message": "mcp change",
                    "files": [{"action": "write", "path": "mcp.txt", "content": "x\n"}]}),
                "create_branch" => json!({"repository": repo, "name": short, "start": "main"}),
                "create_tag" => json!({"repository": repo, "name": short, "target": "main"}),
                _ => json!({"repository": repo, "name": short, "confirm": format!("alice/demo:{short}")}),
            };
            let _ = client.call(tool, arguments).await;
            // An update through MCP is a new commit, not the pushed child: it happened when the tip moved.
            let tip = lab.tip(&reference).await;
            let did = match op {
                Op::Update => tip.as_deref().is_some_and(|t| t != lab.base),
                Op::Delete => tip.is_none(),
                Op::Create => tip.is_some(),
                Op::Force => unreachable!(),
            };
            let expect = allowed(*who, scope, op);
            count += 1;
            if did != expect {
                failures.push(format!(
                    "mcp {who:?} {scope:?} {op:?} ({tool}): expected {}, the repository says {}",
                    if expect { "allowed" } else { "refused" },
                    if did { "changed" } else { "unchanged" }
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {count} cells differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
    for (_, client) in clients {
        client.close().await;
    }
    lab.server.assert_no_child_processes();
    lab.server.shutdown().await;
}
