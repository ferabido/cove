# Testing and the harness `cove-test`

`cove-test` starts the real server inside the test process and gives tests what they need around it: an
HTTP client, HTML assertions, the real `git` and `ferabido` programs in an isolated environment, repository
fixtures, query budgets and the check that the server started no program. The test layers and the policy
behind them are in [concept 09](../concept/09-testing-and-workflow.md); the database side (query counter,
test databases) in [database.md](database.md).

Add `cove-test` as a dev-dependency (`cove-test.workspace = true`) and write interface tests in `tests/`.
The example test is `crates/cove-test/tests/example.rs`; the harness's own tests are next to it.

## Test policy

- **Locally, run only what you just wrote:** `cargo test -p <crate> <filter>` (`just test-one`). Before a
  commit `cargo fmt` and `cargo clippy -p <crate> --all-targets -- -D warnings` for the touched crates.
- **Everything runs in CI**, on the milestone pull request. Never run `cargo test --workspace` locally.
- Tests use the harness. They never touch the machine: no fixed ports, no shared directories, no
  machine configuration, no programs started any other way than through the harness clients.

## A server in the test

```rust
use cove_test::TestServer;

#[tokio::test]
async fn healthz_answers() {
    let server = TestServer::start().await;          // temp data dir, 127.0.0.1:0
    let client = server.client();                    // own cookie jar
    let response = client.get("/healthz").await;
    response.assert_status(200);
    assert_eq!(response.text(), "ok\n");
    server.shutdown().await;                         // graceful; dropping also stops it
}
```

- `TestServer::start()` runs the same wiring as the binary (`ferabido_cove::Instance`): data directory, store,
  control socket (`ferabido_cove::control::socket_path(server.data_dir())`), HTTP server. Settings are built in code (`cove_test::server::test_settings`): the machine's
  `config.toml` and `COVE_*` variables are never read. `TestServer::builder().settings(|s| ...)` changes
  them; `try_start()` returns the start error instead of panicking.
- `url(path)`, `addr()`, `base_url()`, `data_dir()`, `root()` (the temporary directory, free for test
  files), `instance()`.
- Dropping the server stops it and deletes the temporary directory. `shutdown().await` waits for the
  graceful end (requests drained, store closed, lock released).
- `COVE_TEST_LOG=debug` (any `log.level` filter) prints the server's log on stderr.

### State through the services

Tests create state through the services and assert through an interface. `server.services()` returns the
service context of the instance (`cove_core::Ctx`, docs/dev/services.md); call a service with it and
`Actor::System` to set up:

```rust
use cove_core::users::{self, CreateUser};
use cove_core::Actor;

let alice = users::create_user(server.services(), &Actor::System, CreateUser {
    name: "alice".into(),
    email: "alice@example.com".into(),
    ..Default::default()
}).await?;
```

Tests do not write rows behind the services' back. `server.store()` stays for query counts and for tests
of the database itself.

## HTTP and HTML

`TestClient` wraps reqwest: one cookie jar per client (one client = one browser session), redirects are
**not** followed (assert `response.location()`), the machine's proxy variables are ignored, responses are
buffered.

| Call | Does |
|---|---|
| `client.get(path)`, `post_form(path, fields)`, `post_json(path, &value)` | send, return a `TestResponse` |
| `client.send(client.reqwest().put(url)...)` | any other request, same cookie jar |
| `client.get_page(path)` | GET, assert 200, parse as `Page` |
| `response.assert_status(200)`, `status()`, `header(name)`, `location()`, `text()`, `json::<T>()`, `page()` | inspect; failures show the request and the start of the body |

`Page` asserts by CSS selector (the `scraper` crate):

```rust
let page = client.get_page("/alice").await;
page.assert_exists("ul.repos")
    .assert_count("ul.repos > li", 2)
    .assert_text("h1", "alice")
    .assert_missing(".flash-error");
let href = page.attr("li.repo a", "href");
let names = page.texts("li.repo a");
```

Texts are whitespace-normalized. A failure names the selector and shows a snippet of the page. `Page` is
not `Send`; parse it where you use it.

### CSRF convention (binding for the web UI, M19)

The session layer of `cove-auth-web` (E03.16, [services.md](services.md#browser-sessions)) checks it on
every unsafe request of the sign-in pages and the web UI, following this convention so tests can drive the
forms (`cove_test::csrf`):

- A page with a state-changing form carries `<input type="hidden" name="_csrf" value="...">` in the form;
  pages that send requests from scripts carry `<meta name="csrf-token" content="...">`.
- A state-changing request is accepted with the token in the form field `_csrf` or in the header
  `x-csrf-token`.

`csrf::token(&page)` reads it (form field first, then the meta element). `client.post_form_csrf(path,
&token, fields)` sends it in both places, and `client.submit_form(page_path, form_path, fields)` does what
a browser does: load the page, take the token, post the form.

## git and ferabido clients

```rust
use cove_test::{GitClient, FerabidoClient};

#[test]
fn clone_over_http() {
    let Some(git) = GitClient::find() else { return };   // skipped when git is missing
    let work = git.env().work_dir();
    git.run(&work, ["init", "-q", "repo"]);                // asserts success, returns stdout
    let out = git.output(&work, ["status"]);               // any outcome: out.success(), stdout(), stderr()
    let id = git.command(&work).args(["hash-object", "--stdin"]).stdin("hello").run();
    let ferabido = FerabidoClient::find_in(git.env().clone());     // same environment for both
}
```

These helpers are **the only sanctioned way for tests to start client programs**. Every process runs with
a cleared environment inside a temporary directory (`ClientEnv`):

| Variable | Value |
|---|---|
| `PATH` | kept from the test process (the only variable that is) |
| `HOME` | `<tmp>/home` |
| `XDG_CONFIG_HOME`, `XDG_CACHE_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `TMPDIR` | below `<tmp>` |
| `GIT_CONFIG_NOSYSTEM=1`, `GIT_ATTR_NOSYSTEM=1` | no system configuration or attributes |
| `GIT_CONFIG_GLOBAL` | `<tmp>/home/.gitconfig` (default branch `main`, no auto gc or maintenance) |
| `GIT_CEILING_DIRECTORIES` | `<tmp>`: repository discovery never leaves it |
| `GIT_TERMINAL_PROMPT=0`, `GIT_EDITOR=true`, `GIT_PAGER=cat` | never wait for a person |
| `GIT_AUTHOR_*`, `GIT_COMMITTER_*` | `Cove Test <test@cove.invalid>`, date 2026-01-01T00:00:00Z: reproducible ids |
| `LANG=C`, `LC_ALL=C`, `TZ=UTC` | fixed messages and dates |

Override one variable for one command with `git.command(dir).env("GIT_AUTHOR_DATE", ...)`. Long-running
clients: `command(dir).args(...).spawn()` returns a `RunningClient` (`pid()`, `stdin()`, `wait()`; dropping
it kills the process).

### Missing clients: `COVE_TEST_GIT`, `COVE_TEST_FERABIDO`, `COVE_TEST_REQUIRE_CLIENTS`

- `GitClient::find()` uses `COVE_TEST_GIT` if set, otherwise `git` on `PATH`; `FerabidoClient::find()` uses
  `COVE_TEST_FERABIDO`, otherwise `ferabido` on `PATH`. A variable that names no executable file fails the test.
- When the program is missing, `find()` prints a notice on stderr and returns `None`: the test returns
  early and passes.
- With `COVE_TEST_REQUIRE_CLIENTS=1` a missing program fails the test instead. Use it where the clients are
  installed, so a test cannot pass by skipping:

```
COVE_TEST_FERABIDO=~/Work/ferabido/target/release/ferabido COVE_TEST_REQUIRE_CLIENTS=1 cargo test -p cove-test
```

CI installs the ferabido CLI at the revision pinned in the workspace `Cargo.toml` (`cargo install --git ... --rev
... --locked ferabido-cli`, cached by revision), sets `COVE_TEST_FERABIDO` and `COVE_TEST_REQUIRE_CLIENTS=1`, so no
ferabido cell can pass by skipping there. Locally, point `COVE_TEST_FERABIDO` at an ferabido built from the pinned revision;
without it the ferabido cells print a notice and are skipped.

### Isolation is tested

`tests/example.rs` writes `git config --global user.name x` through the isolated client, lists the
configuration with `--show-origin` and asserts that every origin lies inside the temporary directory, and
that `$HOME/.gitconfig` and `$XDG_CONFIG_HOME/git/config` (or `~/.config/git/config`) have the same
inode, size and modification time before and after. It looks only at their metadata and never reads
them.

## Repository fixtures

```rust
let Some(git) = GitClient::find() else { return };
let repo = RepoFixture::new()                       // first branch `main` (.default_branch("trunk"))
    .commit("Initial commit", &[("README.md", "# Demo\n")])
    .tag("v1")                                      // lightweight; .annotated_tag("v2", "message")
    .branch("dev")                                  // create at HEAD and switch
    .commit("Add code", &[("src/main.rs", "fn main() {}\n")])
    .checkout("main")
    .build_bare(&git, git.env().root().join("demo.git"));   // or .build(...) with a work tree
let dev = repo.rev_parse("dev");
let refs = repo.refs();                             // (name, id), sorted
```

Fixtures are built by the isolated git client. Commit dates start at the fixed time and advance by one
minute per commit, so a fixture always has the same object ids. `build_bare` leaves `HEAD` on the default
branch and no remote in the configuration.

## MCP client and tool coverage

`server.mcp(token)` returns an `McpClient` (rmcp's streamable HTTP client, protocol 2025-11-25) for
`/mcp`; `None` connects anonymously. It records notifications (`tool_list_changed()`,
`wait_tool_list_changed(n)`, `progress()`, `logs()`).

```rust
let client = server.mcp(Some(&token)).await;
let names = client.tool_names().await;                 // or list_tools() for the full definitions
let page = client.call("list_users", json!({})).await?; // Ok: structured content
let err = client.call("get_user", json!({"user": "x"})).await.unwrap_err(); // Err: the `error` object
client.enable_toolset("admin").await?;                 // toolsets() lists them
client.wait_tool_list_changed(1).await;
```

`call_raw` / `try_call_raw` return the whole `CallToolResult` (or the protocol error); `cove_test::mcp` has
the helpers `structured`, `error_of` and `text`. `crates/cove-mcp/tests/support` keeps a custom-registry
server and user/token helpers.

**Every tool is called by a test.** `crates/cove-mcp/tests/tool_coverage.rs` is a static check: it reads the
sources of `crates/*/tests/**/*.rs` and requires a `call("<name>"` / `call_raw("<name>"` (also
`try_call_raw`; whitespace and line breaks are ignored) for every tool of `cove_mcp::tools::registry()`. It
fails listing the uncalled tools. Static, so it needs no order between test binaries and no shared files;
the price is that a call in dead code counts. Call the tool with its real name as a string literal, not
through a variable. The generated reference `docs/mcp/tools.md` and the schema snapshots are checked for
drift by `tests/reference.rs` and `tests/schemas.rs`. The inspector's command line runs against the built
binary in CI (`scripts/mcp-conformance.sh`, see [ci.md](ci.md)).

**Browser smoke tests.** `e2e/` holds a small Playwright suite (setup, sign-in, sign-out, new repository,
German locale) that `scripts/e2e.sh` runs against the built binary; the CI job `e2e` runs it, a local build
and `cargo test` never need it. Select elements by role and label, not by CSS or test ids, and add a flow
for each new critical page (see [ci.md](ci.md)).

## The access matrix of repositories

`cove_test::access_matrix` holds one written-down table of who may do what with a repository (E05.4,
E05.5): rows are personas (anonymous, administrator, owner, collaborator of each role, another user) with
a credential (the user, or a token with scopes, read-only, restricted), cells the outcome of an action
(read with the permission shown, list, change settings, delete, list and add collaborators) on a public,
an internal and a private repository. `World::build(&server)` makes the users, repositories,
collaborators and tokens through the services; `check(&world, &mut transport)` runs every cell without
and with "require sign-in" and fails listing every wrong cell.

A transport implements `Transport::perform(world, who, action, target)`: `None` when it has no way to do
the action yet (the cell is skipped), `Outcome::Unavailable` when it hides the action from this caller (an
MCP tool filtered by the token's scopes; it counts as any refusal). `ServiceTransport` (the services
directly, `crates/cove-test/tests/access_matrix.rs`) is the reference; `McpTransport`
(`crates/cove-mcp/tests/access_matrix.rs`) is the first interface. Git over HTTP is `GitHttpTransport` (real `git` client; fetch is `git ls-remote`, push creates a branch; the
test needs the multi-threaded runtime) and checks the two actions `Fetch` and `Push`, which the other transports
skip. Git asks anonymous clients to sign in (401) instead of hiding a repository, so the anonymous cells of
these two actions are `U` where the other actions say `N`. The credentials go in an `Authorization` header with the first request (`-c http.extraHeader`): from the URL git sends them only after a 401, so a public repository would be read anonymously and the token never checked. Git over SSH is `GitSshTransport` (real `git` client through an isolated OpenSSH; every user gets an Ed25519 key made
on first use and added through the key service): SSH knows neither anonymous callers nor tokens, so those rows
are `None` (skipped) and only the rows of users with their own key are checked; refusals are read from what
the server prints (`repository not found` `N`, `do not have write access` `F`, a refused key `U`). A new
interface (web UI, REST) adds its
transport and a test of three lines; a new repository action adds a column
and a branch in every transport.

## Query budgets

Every query of the store is counted ([database.md](database.md#query-counter)).

```rust
// A direct call (a service from M02): counted on the current task.
let value = cove_test::assert_query_budget(1, meta::get(store.reader(), "k")).await?;
let (value, queries) = cove_test::count_queries(work).await;

// An HTTP request runs on the server's tasks: count through the store total.
let (response, queries) = server.count_queries(client.get("/alice")).await;
assert!(queries <= 5, "{queries} queries");
```

`server.count_queries` measures the difference of `store().query_total()`; it is exact because a test
server belongs to one test.

## Processes started by the server

The server must never start a program (CLAUDE.md). Because it runs inside the test process, any program it
started would be a child of the test process:

```rust
server.assert_no_child_processes();   // panics with pid and command line of each
let found = server.child_processes();
```

The list comes from `/proc/self/task/*/children` (Linux; elsewhere it is empty, CI runs on Linux). Every
client the harness starts is recorded in a registry under the same lock that the check holds while it reads
the process table, so clients of other tests running at the same time in the same binary are never
reported. A program started without the harness in the same test binary would be reported: one more
reason to start clients only through the harness. `cove_test::processes::all_child_processes()` lists every
child, the harness's included.

The static side of the same rule is `scripts/check-no-processes.sh` ([ci.md](ci.md)); `cove-test` is not
scanned by it.

## End-to-end test of the binary

`crates/ferabido-cove/tests/serve.rs` runs the built `ferabido-cove` in an empty working directory with a cleared
environment, reads the start banner for the address, checks `/healthz`, that a second instance on the same
data directory is refused, that SIGTERM ends it with exit code 0 and that the data directory has the
documented layout. It starts the binary and `kill` with `std::process::Command`, which is allowed in
`tests/` (the binary is not a client program).

## Client compatibility over HTTP (E06.6)

`crates/cove-test/tests/git_http_compat.rs` runs the `git` and the `ferabido` client against the served
repositories. Cells the older tests (`git_http_fetch.rs`, `git_http_push.rs`) already check with `git` are run
for `ferabido` only; every test asserts that the server started no child process.

| Cell | git | ferabido |
|---|---|---|
| push, clone, fetch with protocol v0 and v2 | yes | yes |
| shallow clone, deepen, unshallow; partial clone (`blob:none`) | fetch test | yes |
| 100 MB pack (ten incompressible 10 MB blobs, deterministic) up and down | yes | yes |
| 10,000 references: advertise, clone, delete all in one push | yes | yes |
| force push, force-with-lease, reference deletion | push test | yes |
| SHA-256 repository (created with `object_format: sha256`) | yes | yes |
| concurrent pushes to different references | yes | yes |
| concurrent pushes to one reference (one winner) | push test | against git |
| rename (clone and push by the old name), default branch change (`ls-remote --symref`), archive | yes | yes |

The 100 MB pack runs by default; `COVE_TEST_SKIP_LARGE=1` leaves it out on a slow machine. The access matrix over
HTTP is `git_over_http_follows_the_access_matrix` in `tests/access_matrix.rs`. The MCP scenario of E03.7
(`crates/cove-mcp/tests/command_tools.rs`) pushes the repository it creates over HTTP and clones it back.

## Client compatibility over SSH (E06.11)

`crates/cove-test/tests/git_ssh_compat.rs` is the matrix of E06.6 over the built-in SSH server: the same cells
(protocol v0 and v2, shallow and partial, the 100 MB pack with the same `COVE_TEST_SKIP_LARGE=1`, 10,000
references, force push and deletion, SHA-256, concurrent pushes, rename, default branch, archive) with `git`
and `ferabido`. The clients run through an isolated OpenSSH: the lab sets `GIT_SSH_COMMAND` in the clients' shared
environment (`ClientEnv::set_var`), a command's own `.env("GIT_SSH_COMMAND", ...)` wins (another key). Nothing of
`~/.ssh` or an agent is read. `ferabido` is `COVE_TEST_FERABIDO` or on `PATH`, skipped with a notice when missing.

What SSH adds:

| Cell | |
|---|---|
| wrong key (nobody's) | refused (`Permission denied`) with both clients |
| key of another user | private repository and a missing one both "repository not found"; a public one clones but a push says "do not have write access" |
| deleted key | stops at once |
| RSA 3072 and ECDSA P-256/384/521 client keys | clone and push with both clients |
| 32 parallel clones, then 16 parallel pushes | all succeed (the lab raises `ssh.max_connections_per_address` to 64) |

The sign-in throttle counts a failed connection (one that tried a key and never signed in) and allows five per
address; a test that makes failing connections keeps below that or it blocks its own later logins for a few
seconds (see "Git over SSH" in `docs/dev/git.md`). The access matrix over SSH is
`git_over_ssh_follows_the_access_matrix` in `tests/access_matrix.rs`; deploy keys over SSH are
`tests/git_ssh_deploy.rs`.
