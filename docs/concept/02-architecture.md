# 02 – Architecture

## Layers

```
            MCP clients        browsers          REST clients, CI        git and ferabido clients
                 │                 │                    │                        │
           ┌─────▼─────┐     ┌─────▼─────┐        ┌─────▼─────┐          ┌───────▼────────┐
interfaces │ cove-mcp  │     │ cove-web  │        │ cove-api  │          │ cove-transport │  + CLI (ferabido-cove)
           │ tools,    │     │ pages,    │        │ /api/v1   │          │ smart HTTP,    │
           │ resources │     │ templates │        │ (Gitea)   │          │ SSH, LFS       │
           └─────┬─────┘     └─────┬─────┘        └─────┬─────┘          └───────┬────────┘
                 └────────────┬────┴────────────────────┴────────────────────────┘
                              ▼
functions            ┌─────────────────┐   every business rule: commands, queries,
                     │    cove-core    │   permission checks, validation, events
                     └────────┬────────┘
              ┌───────────────┼───────────────┐
foundations ┌─▼──────────┐ ┌──▼───────┐ ┌─────▼─────┐
            │ cove-store │ │ cove-git │ │ cove-jobs │
            │ SQLite     │ │ ferabido lib │ │ queue     │
            └────────────┘ └──────────┘ └───────────┘
```

Dependencies point downwards only. The rule that keeps functions and interfaces apart
([ADR 0003](../adr/0003-functions-first-mcp-first.md)) is enforced by a test: an interface crate depends on
`cove-core` and on nothing below it, and contains no SQL and no ferabido call.

## Crates

| Crate | Content | Added in |
|---|---|---|
| `ferabido-cove` | The binary: command line (clap), wiring, `admin`, `backup`, `doctor`, `mcp` subcommands | M00 |
| `cove-core` | Services: commands and queries per domain, `Actor`, permission model, typed errors, events | M00, M02 |
| `cove-store` | Database access (sqlx, SQLite), migrations, typed ids | M00 |
| `cove-git` | The only crate that depends on ferabido: executor, repository cache, forge-level git operations | M00, M03 |
| `cove-jobs` | Persistent job queue, workers, scheduler | M00, M06 |
| `cove-transport` | Smart HTTP, built-in SSH server, later LFS | M03, M08 |
| `cove-mcp` | MCP server: transports, authorization, tool framework, toolsets, resources, prompts | M04 |
| `cove-web` | Web UI: templates, assets, page handlers | M19 |
| `cove-markup` | Markdown, sanitizer, syntax highlighting (a leaf foundation: no workspace dependency) | M22 |
| `cove-api` | REST API v1 | M27 |
| `cove-test` | Test harness: server in the test process, clients, fixtures | M00 |

Later subsystems (`cove-actions`, `cove-registry`) get their own crates when their milestones start.
Each interface can be switched off by a setting; `cove-web` and `cove-api` are also cargo features, so a
headless binary can be built.

## The service layer

A service function has this shape:

```rust
pub async fn create_issue(ctx: &Ctx, actor: &Actor, input: CreateIssue) -> Result<Issue, Error>;
pub async fn list_issues(ctx: &Ctx, actor: &Actor, query: IssueQuery, page: Cursor) -> Result<Page<IssueSummary>, Error>;
```

- `Actor` is who acts: a user, a token with scopes and restrictions, anonymous, or the system (jobs, hooks).
- A **command** checks permission, validates, changes state in one transaction and publishes events after
  the commit. A **query** checks permission and returns bounded data with a cursor.
- Errors are typed codes (`NotFound`, `Forbidden`, `Conflict`, `Invalid { fields }`, `RateLimited`); the
  texts belong to the interfaces, which translate them.
- Private things answer `NotFound` to those who may not see them.
- Services return structured data (a diff model, a timeline, a tree listing), never HTML or Markdown output.

The interfaces only translate: arguments in, results out, in their own format. The binding conventions (context, actor
and scopes, permission helpers, errors, pagination, events) are in [docs/dev/services.md](../dev/services.md).

## Sync library in an async server

ferabido is synchronous and its `Repository` handle is `Send + Sync`. `cove-git` bridges:

- Short reads run on a bounded blocking pool behind a semaphore, with a deadline that triggers `ferabido::Cancel`.
- Streaming operations (upload-pack, receive-pack, archives, large blobs) run on a dedicated blocking thread
  with a synchronous bridge around the request body and a bounded channel for the response, so a slow
  client applies back-pressure and a disconnected client cancels the work.
- Open repositories are cached by repository id; one handle serves all threads. Handles are opened isolated
  from the process environment and from the machine's git configuration.

## Storage

One data directory ([07](07-setup-and-operations.md)): an SQLite database in WAL mode with one writer
connection and a pool of readers; repositories as bare repositories stored **by id**; a content-addressed
store for attachments (later LFS, packages, artifacts); a cache directory that may be deleted at any time.

Forks share objects with a per-network object pool through alternates (M15). Deleting a repository moves
it to a trash directory that a job empties after a grace period.

## Events and jobs

Services publish typed events after their transaction commits. Subscribers (statistics, closing keywords,
mergeability checks, webhooks, notifications, the activity stream, the agent event feed) run inline when
cheap and as persistent jobs otherwise. Jobs are rows in SQLite with uniqueness, priorities, delays,
retries with backoff and a scheduler for periodic tasks. There is no external broker.

## Why it is fast

| Technique | Where |
|---|---|
| No process creation, no parsing of command output | every git operation |
| One shared repository handle with mapped packs and caches | `cove-git` |
| Immutable caches keyed by object id | last-commit maps, highlighted blobs, rendered Markdown, diffs, archives, mergeability |
| Cursor (keyset) pagination, never a count of an unbounded history | all list queries |
| Query budget per call, asserted in tests | services and pages |
| Streaming with back-pressure and cancellation | packs, archives, diffs, blame, large files |
| Conditional requests (ETag from reference tips and object ids) | pages, raw files, API |
| Compiled templates, precompressed hashed assets, no web fonts, small scripts | web UI |
| Result size budgets and continuation cursors | MCP tools |

## Budgets

Targets on the reference hardware (the workstation), warm, for the large reference repository (100,000
commits, 50,000 files). They are confirmed or corrected by the first benchmark in M09 and become gates in
M49.

| What | Target |
|---|---|
| Service call without git work (get repository, list issues page) | under 2 ms, at most 5 queries |
| Directory listing, file content, commit, log page | under 10 ms |
| Diff of a typical commit, blame of a 1,000-line file | under 30 ms |
| Web page on top of a service | service time plus 3 ms |
| Clone and fetch throughput | not slower than ferabido's command line |
| Start to ready | under 100 ms |
| Idle memory | under 50 MB |
| Default MCP tool list | under 40,000 tokens (instance, repositories, code, pulls; E03.21) |
| Script and style on a code page | under 20 KB and 30 KB compressed |
