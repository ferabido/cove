# Activity and social (M35)

Code: `cove-core/src/activity/`, SQL `cove-store/src/activity.rs` (migration 0125), tools in
`cove-mcp/src/tools/activity.rs` (toolset `social`), pages `cove-web/src/pages/activity.rs`.

## The activity stream (E17.5)

`activity::record` runs in the outbox (`hooks::outbox`, `UnitOfWork::commit`) next to the event feed
(`event-feed.md`), inside the transaction of the command that caused the event. The feed is a 30-day log of
every repository event for pollers; the activity stream keeps one row per *action of a person* for 400 days
(`activity::RETENTION`, purged by the maintenance task), long enough for the year of the heatmap.

| Event | Kind(s) |
|---|---|
| `repository.created`, `repository.forked`, `repository.starred` | `repository_created`, `repository_forked`, `repository_starred` |
| `repository.pushed` | one per reference: `push`, `branch_created`, `branch_deleted`, `tag_created`, `tag_deleted` |
| `issue.opened`, `issue.closed`, `issue.reopened`, `issue.comment_created` | `issue_*` or, when the thread is a pull request, `pull_*` (`*_commented`) |
| `pull_request.merged`, `pull_request.review_submitted` | `pull_merged`, `pull_reviewed` |
| `release.published` | `release_published` |

Only actions of a user (or a token of a user) are recorded. Titles are not stored; a read joins the issue.

**Who sees what.** Every read applies the repository visibility of the actor in SQL (the filter of the
repository lists, `Visible`), hides issue, pull request and release actions of repositories whose unit is
off, and hides the actions of users who keep their activity private (`set_activity_private`,
table `user_activity_settings`) from everyone but themself and administrators. Because visibility is
evaluated at read time, a repository that turns private hides its past activity at once and one that
turns public shows it.

Reads (all cursor-paginated by the stream position, newest first, three queries at most): `list_user_activity`,
`list_organization_activity`, `list_repository_activity`, `list_dashboard_activity` (the user's own actions,
what happened in their repositories and in those they watch at level `all`), `repository_activity_summary`
(counts per kind and the most active users for a period), `contribution_heatmap` (E17.6).

MCP tools: `list_activity`, `get_repository_activity`, `set_activity_privacy`. Web: `/-/activity`.

## Heatmap and profile tabs (E17.6)

`activity::contribution_heatmap(user)`: the days of the last 365 days (UTC) on which the user did something
the actor may see, with the number of actions; days without actions are left out. The same visibility rules
as the feeds apply, so private repositories and private activity are not counted.
`activity::get_profile_readme(user)`: the README (`README.md`, `readme.md`, `README`) of the user's
`.profile` repository, when the actor may read it (at most 64 KiB, Markdown source). Tools
`get_contribution_heatmap` and `get_profile_readme`. The profile page `/{user}` has the tabs overview
(heatmap, README, repositories), `?tab=activity` and `?tab=starred`.

## Following and topics (E17.7)

- `user_follows` (migration 0126) holds who follows whom; `cove_core::follows` follows, unfollows and lists.
  Following yourself is invalid; following twice changes nothing. The dashboard activity scope also covers the
  actions of followed users, still filtered by what the viewer may see.
- `repository_topics` (migration 0127) holds topics. `cove_core::topics` normalizes them (lowercase, letters,
  digits and `-`, at most 35 characters, at most 25 per repository). Setting needs repository admin access;
  search counts only repositories the viewer may see. `RepositorySearch.topic` filters discovery.
- MCP tools of toolset `social`: `follow_user`, `unfollow_user`, `get_follow_state`, `list_followers`,
  `list_following`, `list_repository_topics`, `set_repository_topics`, `search_topics`; `search_repositories`
  takes a `topic`.
- Web: follow button and counts on a profile, `/{user}/-/followers|following`, `/explore/topics`,
  `/explore/repos?topic=`, topics form in the repository settings.

## Repository insights (E17.8)

- `cove_core::insights` computes, for the default branch, the contributors (by author e-mail), commits per
  week, lines added and removed per week, and the newest 100 commits with graph lanes. The job
  `insights.compute` walks the log (at most 20 000 commits) and counts the diff of the newest 400 non-merge
  commits; the result is one JSON document per repository in `repository_insights` (migration 0128).
- Reading never walks: `get_repository_insights` returns the stored document with a state (`current`,
  `stale`, `pending`, `empty`) and queues the job when the tip moved. Access is the read permission of the
  code unit.
- MCP tool `get_repository_insights` (toolset `social`); web page `/{owner}/{repo}/insights` with SVG charts
  and the lane graph.
- No ferabido gap: the log and diff totals of the library are enough.

## Feeds (E17.9)

- `cove_core::feeds` builds a `Feed` and renders it with `render_atom` (Atom 1.0) or `render_rss` (RSS 2.0);
  all text is XML-escaped and characters XML 1.0 forbids are dropped. At most 30 entries.
- Account feed (`account_feed`): the activity stream of a user or organization, filtered like the activity
  pages. Repository feeds: `commits_feed` (default branch), `releases_feed` (no drafts), `issues_feed` (by
  last change). Each checks the read permission; a private repository is `NotFound` for strangers.
- URLs: `/-/feeds/{name}.atom|rss`, `/{owner}/{repo}/feeds/{commits|releases|issues}.atom|rss`. These differ
  from Gitea's `/{user}.atom` to stay clear of the profile route.
- Feed texts are English; no MCP tool (feeds are for readers, the lists have tools already).

## Template repositories (E17.10)

- `cove_core::templates::generate_from_template` makes a repository from one with `is_template`. It reads the
  template's default branch through `list_directory` and `read_raw` with the acting user's rights (so an
  unreadable template is `NotFound`), creates the repository, and writes one commit
  ("Initial commit from template ...") with `commit_files`. A failure after the creation deletes the new
  repository again. Limits: 5000 files, 64 MiB, 32 directory levels.
- `.gitea/template` lists glob patterns (`*` without `/`, `**` with, `?`; `#` comments). Only matching
  files have text content and path expanded; binary files and links are copied unchanged.
- Variables as in Gitea: `REPO_NAME`, `TEMPLATE_NAME`, `REPO_OWNER`, `TEMPLATE_OWNER`, `REPO_DESCRIPTION`,
  `TEMPLATE_DESCRIPTION`, `REPO_LINK`, `TEMPLATE_LINK`, `REPO_HTTPS_URL`, `TEMPLATE_HTTPS_URL`,
  `REPO_SSH_URL`, `TEMPLATE_SSH_URL`, each with `_CAMEL`, `_KEBAB`, `_LOWER`, `_PASCAL`, `_SNAKE`, `_TITLE`,
  `_UPPER`; `$NAME` and `${NAME}`; the longest name at a position wins; unknown names stay as written.
- MCP `generate_repository_from_template` (toolset `repositories`); web form `/{owner}/{repo}/generate`
  with a button in the header of a template. Migration 0129 is not used (no template origin is stored).
