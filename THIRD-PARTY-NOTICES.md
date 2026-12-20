# Third-party notices

ferabido-cove is licensed under the MIT license (see [LICENSE](LICENSE)). Dependencies are managed by Cargo and
checked by cargo-deny (`deny.toml`); their licenses are those of their crates.

This file lists **code, data and texts ported into this repository** from other projects, for example
from the MIT-licensed Gitea, Gogs and act_runner: a function, the OpenAPI document, a label set, templates
of messages. The MIT license requires that the copyright notice and permission notice of the original stay
with copies of the work, so every entry gives the origin, the license and the copyright, and the ported
code carries a marker comment (see [PROVENANCE.md](PROVENANCE.md)).

Entry format:

```
## <what was ported>

- Origin: <project, repository URL, file or path, revision or tag>
- License: <SPDX identifier>
- Copyright: <copyright line of the original>
- Used in: <path in this repository>
- Changes: <what was adapted>

<full license text, or a reference to the copy below if identical>
```

## Entries

### User name rules, reserved names and e-mail address form (Gitea)

- Origin: Gitea, https://github.com/go-gitea/gitea, tag v1.27.3: `modules/validation/helpers.go`
  (`IsValidUsername`: the valid and invalid name patterns), `models/user/user.go` (`reservedUsernames`,
  `reservedUserPatterns`, `IsUsableUsername`, the e-mail pattern), `models/db/name.go` (`IsUsableName`),
  `models/user/email_address.go` (`validateEmailBasic`), and the length limits of `services/forms`
  (`MaxSize(40)` for names, `MaxSize(254)` for e-mail addresses, `MaxSize(100)` for full names,
  `MaxSize(255)` for passwords)
- License: MIT
- Copyright: Copyright (c) 2016 The Gitea Authors; Copyright (c) 2015 The Gogs Authors
- Used in: `crates/cove-core/src/users/rules.rs`, `crates/cove-core/src/users/password.rs`
- Changes: rewritten in Rust without regular expressions; the e-mail check leaves out the `,` that the range
  `+-/` of Gitea's pattern admits and adds the dot rules of Go's address parser; ferabido-cove reserves
  `healthz` and `mcp` in addition (marked separately in the code).

```
Copyright (c) 2016 The Gitea Authors
Copyright (c) 2015 The Gogs Authors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
THE SOFTWARE.
```

### Repository name rules, reserved repository names and branch name form (Gitea)

- Origin: Gitea, https://github.com/go-gitea/gitea, tag v1.27.3: `models/repo/repo.go`
  (`IsUsableRepoName`: the valid and invalid name patterns, `reservedRepoNames`,
  `reservedRepoNamePatterns`), `models/db/name.go` (`IsUsableName`), `modules/git/ref.go`
  (`IsValidRefPattern`), `modules/validation/binding.go` (the `GitRefName` and `ValidUrl` rules),
  `modules/validation/helpers.go` (`IsValidURL`) and the length limits of `services/forms/repo_form.go`
  (`CreateRepoForm`: `MaxSize(100)` for names, `MaxSize(2048)` for descriptions, `MaxSize(100)` for the
  default branch; `RepoSettingForm`: `MaxSize(1024)` for the website)
- License: MIT
- Copyright: Copyright (c) 2016 The Gitea Authors; Copyright (c) 2015 The Gogs Authors
- Used in: `crates/cove-core/src/repos/rules.rs`
- Changes: rewritten in Rust without regular expressions; for default branches ferabido-cove also refuses a
  leading `-` and the name `HEAD`; a website is parsed with the `url` crate instead of Go's
  `url.ParseRequestURI`, and ferabido-cove also refuses white space, a missing host and a user name or
  password in it (marked separately in the code).

The license text is the one of the entry "User name rules, reserved names and e-mail address form
(Gitea)" above.

### Redirects of renamed repositories (Gitea)

- Origin: Gitea, https://github.com/go-gitea/gitea, tag v1.27.3: `models/repo/redirect.go` (the table
  `repo_redirect` keyed by owner and lowercase name, pointing at the repository id; `NewRedirect`, which
  first drops a redirect of the new name and then records the old one; `DeleteRedirect`, called when a
  repository is created with a name)
- License: MIT
- Copyright: Copyright (c) 2017 The Gitea Authors
- Used in: `crates/cove-store/migrations/0009_repository_settings.sql`, `crates/cove-store/src/repos.rs`
  (`add_redirect`, `delete_redirect`, the redirect in `get_by_name`), `crates/cove-core/src/repos/mod.rs`
  (`create_repository`, `update_repository`)
- Changes: written in Rust and portable SQL; the lookup follows a redirect in the same query as the name;
  a change of case only records no redirect; the redirects of a deleted repository go with it through a
  foreign key.

The license text is the MIT text of the entry "User name rules, reserved names and e-mail address form
(Gitea)" above, with the copyright line given here.

### Organizations: owner kinds, visibility, old names and form limits (Gitea)

- Origin: Gitea, https://github.com/go-gitea/gitea, tag v1.27.3: `models/user/user.go` (users and
  organizations in one table, `UserType`), `models/organization/org.go` (`CreateOrganization`: the creator
  becomes the first owner, the name is checked against users and organizations; `HasOrgOrUserVisible`),
  `models/perm/access/repo_permission.go` (an owner the doer may not see hides its repositories),
  `models/structs/visible_type.go` (public, limited, private), `models/user/redirect.go` (`user_redirect`,
  `NewUserRedirect`, `DeleteUserRedirect`), `services/user/user.go` (`RenameUser`), `services/forms/org.go`
  (the length limits of description and website)
- License: MIT
- Copyright: Copyright (c) 2016 The Gitea Authors
- Used in: `crates/cove-store/migrations/0011_organizations.sql`, `crates/cove-store/src/orgs.rs`
  (`add_owner_redirect`, `delete_owner_redirect`, `get_by_lower_name`), `crates/cove-store/src/repos.rs`
  (`owner_named!`, `push_visibility`), `crates/cove-core/src/orgs/` (`create_organization`,
  `update_organization`, `policy::sees`, `rules.rs`), `crates/cove-core/src/repos/access.rs`
  (`Subject::visibility_for`), `crates/cove-core/src/users/mod.rs` (`create_user`)
- Changes: written in Rust and portable SQL; the owners are the owners team since E05.11 (see "Teams and
  membership of organizations"); one query follows a redirect together with the name; a change of case
  leaves no redirect.

The license text is the MIT text of the entry "User name rules, reserved names and e-mail address form
(Gitea)" above, with the copyright line given here.

### Transfers of repositories (Gitea)

- Origin: Gitea, https://github.com/go-gitea/gitea, tag v1.27.3: `services/repository/transfer.go`
  (`StartRepositoryTransfer`: a direct transfer when the doer may create repositories for the new owner,
  else a pending one; `AcceptTransferOwnership`, `RejectRepositoryTransfer`, `CancelRepositoryTransfer`;
  `transferOwnership`: the redirect from the old owner and name, collaborators who are the new owner or its
  members removed), `models/repo/transfer.go` (one pending transfer per repository)
- License: MIT
- Copyright: Copyright (c) 2021 The Gitea Authors
- Used in: `crates/cove-store/src/transfers.rs`, `crates/cove-store/src/collaborators.rs`
  (`remove_owner_side`), `crates/cove-core/src/repos/transfer.rs`
- Changes: written in Rust; the storage path is by repository id, so nothing moves on disk; starting needs
  owner rights (Gitea's `reqOwner`); a pending transfer to a user does not make them a collaborator; the
  name is checked again on acceptance.

The license text is the MIT text of the entry "User name rules, reserved names and e-mail address form
(Gitea)" above, with the copyright line given here.

### Teams and membership of organizations (Gitea)

- Origin: Gitea, https://github.com/go-gitea/gitea, tag v1.27.3: `models/organization/team.go` (teams with
  an access mode, units, `IncludesAllRepositories`, `CanCreateOrgRepo`; the owners team `Owners` with
  `AccessModeOwner`), `models/organization/team_user.go`, `models/organization/team_repo.go`,
  `models/organization/org_user.go` (`org_user` with `is_public`; membership while in a team; the last
  owner cannot leave), `services/forms/org.go` (`CreateTeamForm`: team name `AlphaDashDot`, `MaxSize(255)`,
  description `MaxSize(255)`), `services/repository/create.go` (a new repository joins the teams of its
  creator that may create repositories)
- License: MIT
- Copyright: Copyright (c) 2016 The Gitea Authors
- Used in: `crates/cove-store/migrations/0012_teams.sql`, `crates/cove-store/src/teams.rs`,
  `crates/cove-store/src/grants.rs`, `crates/cove-core/src/teams/` (`rules.rs`, the services),
  `crates/cove-core/src/repos/mod.rs` (`create_repository`)
- Changes: written in Rust and portable SQL; unit access is stored in one column per unit (0, 1, 2) instead
  of a table; access is computed per query, without Gitea's `access` table; members are added directly
  (no invitations yet); a team over every repository has no list.

### Issue numbers, timeline, content history and issue permissions (Gitea)

- Origin: Gitea, https://github.com/go-gitea/gitea, tag v1.27.3: `models/db/index.go` (`ResourceIndex`,
  `GetNextResourceIndex`: one number sequence per repository for issues and pull requests, the table
  `issue_index`), `models/issues/comment.go` (one table for comments and the other timeline entries,
  with a type), `models/issues/content_history.go` (`issue_content_history`: earlier versions of an issue
  body or comment, the original stored with the first edit), `routers/web/repo/issue_content_history.go` (who may delete a version), `routers/web/repo/issue*.go` and
  `routers/api/v1/repo/issue*.go` (who may open, comment, edit, close and reopen: readers take part,
  authors and writers change)
- License: MIT
- Copyright: Copyright (c) 2016 The Gitea Authors
- Used in: `crates/cove-store/migrations/0015_issues.sql`, `crates/cove-store/src/issues.rs`,
  `crates/cove-core/src/issues/mod.rs`, `crates/cove-core/src/issues/policy.rs`
- Changes: written in Rust; the number is given out by an upsert inside the creating transaction; state
  reasons (GitHub's `completed`, `not_planned`, `duplicate`) added; deleting a comment deletes its
  versions; tokens need `write:issue`; the server (`System`) moderates but authors nothing.

The license text is the MIT text of the entry "User name rules, reserved names and e-mail address form
(Gitea)" above, with the copyright line given here.

### Closing keywords of commits (Gitea)

- Origin: Gitea, https://github.com/go-gitea/gitea: `modules/setting/repository.go` (the default
  `CloseKeywords` and `ReopenKeywords`: `close`, `closes`, `closed`, `fix`, `fixes`, `fixed`, `resolve`,
  `resolves`, `resolved`; `reopen`, `reopens`, `reopened`) and the behaviour of `modules/references` and
  `models/issues/issue_update.go` (`UpdateIssuesCommit`: a keyword before `#n` or `owner/repo#n` closes or
  reopens on the default branch, any other commit only references). Written from the documented behaviour;
  no code was copied.
- License: MIT
- Copyright: Copyright (c) 2016 The Gitea Authors
- Used in: `crates/cove-core/src/issues/closing.rs`, `crates/cove-core/src/issues/commit_refs.rs`
- Changes: written in Rust; one timeline entry per (issue, repository, commit) makes the job idempotent;
  the pusher's own permissions decide, a refusal is skipped; pull requests are never closed by a keyword.
  Also used for the merge of a pull request (`crates/cove-core/src/pulls/merge.rs`, `state.rs`): the merger decides.

The license text is the MIT text of the entry "User name rules, reserved names and e-mail address form
(Gitea)" above, with the copyright line given here.

### List of common passwords (SecLists)

- Origin: SecLists, https://github.com/danielmiessler/SecLists, commit
  9cfd326edb28835f4f3413dfc3532063b483be10, `Passwords/Common-Credentials/10k-most-common.txt`
- License: MIT
- Copyright: Copyright (c) 2018 Daniel Miessler
- Used in: `crates/cove-core/data/common-passwords.txt` (read by `crates/cove-core/src/users/password.rs`)
- Changes: only the 2,087 entries of at least 8 characters (the minimum password length), sorted, without
  duplicates.

```
MIT License

Copyright (c) 2018 Daniel Miessler

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

### Icons (Lucide)

- Origin: Lucide, https://github.com/lucide-icons/lucide, npm package `lucide-static` 1.91.0, `icons/*.svg`
- License: ISC; the icons Lucide derived from Feather also MIT
- Copyright: Copyright (c) 2026 Lucide Icons and Contributors; Copyright (c) 2013-present Cole Bemis (Feather)
- Used in: `crates/cove-web/assets/icons/sprite.svg`
- Changes: only the icons the web UI uses, combined into one SVG sprite (one `<symbol id="i-<name>">` per
  icon with the stroke attributes on the symbol); the drawing paths are unchanged.

```
ISC License

Copyright (c) 2026 Lucide Icons and Contributors

Permission to use, copy, modify, and/or distribute this software for any
purpose with or without fee is hereby granted, provided that the above
copyright notice and this permission notice appear in all copies.

THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
```

Icons derived from Feather (of those in the sprite: arrow-left, arrow-right, check, chevron-down,
chevron-left, chevron-right, clock, code, external-link, info, lock, log-in, log-out, minus, plus, search,
x, among others renamed by Lucide), under this license:

```
The MIT License (MIT)

Copyright (c) 2013-present Cole Bemis

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

### Issue and pull request templates (Gitea)

- Origin: Gitea, https://github.com/go-gitea/gitea, tag v1.27.3: `modules/issue/template/template.go`
  (parsing and validating Markdown templates and YAML issue forms, the field rules, `RenderToMarkdown`
  and the body written from the answers, `ValidateRequired`), `modules/structs/issue.go` (the fields of a
  template), `routers/web/repo/issue_template.go` and the documentation "Issue and Pull Request
  templates" (the places searched, `config.yml` with `blank_issues_enabled` and `contact_links`, the
  examples used in the tests)
- License: MIT
- Copyright: Copyright (c) 2016 The Gitea Authors
- Used in: `crates/cove-core/src/issues/templates.rs`, `template_parse.rs`, `template_form.rs`

### Projects: owners, templates, default column (Gitea)

- Origin: Gitea, https://github.com/go-gitea/gitea, tag v1.27.3: `models/project/project.go` (projects of a
  repository, an organization or a user; the templates `None` and `BasicKanban`), `models/project/column.go`
  (the default column that takes issues without a column; deleting a column moves its issues to the default
  column; the title and colour rules) and `routers/web/repo/projects.go` (who may change projects)
- License: MIT
- Copyright: Copyright (c) 2016 The Gitea Authors
- Used in: `crates/cove-core/src/projects/`, `crates/cove-store/migrations/0044_projects.sql`,
  `0045_project_cards.sql`, `crates/cove-store/src/projects.rs`
- Changes: written in Rust and portable SQL; ordering by sortable positions with renumbering instead of
  Gitea's sorting numbers, a version per board for optimistic updates, an issue may be on several projects,
  and cards of organization and user projects are filtered by what the viewer may read.

The license text is the MIT text of the entry "User name rules, reserved names and e-mail address form
(Gitea)" above, with the copyright line given here.

### Notifications: watching, subscriptions and the inbox (Gitea)

- Origin: Gitea, https://github.com/go-gitea/gitea, tag v1.27.3: `models/activities/notification.go` (one
  notification per user and issue that later events update, the states unread, read and pinned, the
  counters), `models/issues/issue_watch.go` (a subscription per user and issue that a user can switch off;
  automatic subscription of authors, commenters and assignees that does not override an explicit choice),
  `models/repo/watch.go` (watching a repository, the owner and new collaborators watch automatically) and
  `services/notify/` (who is notified by which event)
- License: MIT
- Copyright: Copyright (c) 2016 The Gitea Authors
- Used in: `crates/cove-core/src/notifications/`, `crates/cove-store/src/notifications.rs`, `watching.rs`,
  migrations `0049_watching.sql` and `0050_notifications.sql`
- Changes: written in Rust and portable SQL; a third watch level (`ignoring`) and the rule table of
  `notifications/rules.rs`, the recipients' read access checked at notification time, pinned as a flag that
  survives reading, subscriptions that can be muted explicitly, and a fan-out driven by committed events
  instead of calls inside the services.

The license text is the MIT text of the entry "User name rules, reserved names and e-mail address form
(Gitea)" above, with the copyright line given here.

## Reverse-proxy authentication (Gitea)

- Source: Gitea, `services/auth/reverseproxy.go` (the user is named by a header of a reverse proxy, looked
  up by name, created on demand with the e-mail address and full name of further headers, with an address
  made up when none is sent)
- License: MIT
- Copyright: Copyright (c) 2016 The Gitea Authors
- Used in: `crates/cove-core/src/users/reverse_proxy.rs`
- Changes: written in Rust; the header is believed only from the configured proxy addresses of the socket
  (Gitea trusts whoever reaches it), account creation is governed by the registration policy and the e-mail
  domain allow-list, the result is a real session instead of a per-request user, and every sign-in, creation
  and refusal goes to the security log.

The license text is the MIT text of the entry "User name rules, reserved names and e-mail address form
(Gitea)" above, with the copyright line given here.

### License texts offered when a repository is initialized (SPDX license list)

- Origin: the SPDX license list texts (https://spdx.org/licenses/, data licensed CC0-1.0), as shipped in the
  Arch Linux `licenses` package: `Apache-2.0`, `MPL-2.0`, `Unlicense`, `CC0-1.0`
- License: the texts are the license texts themselves, which their authors allow to be copied verbatim
  (Apache-2.0, MPL-2.0, Unlicense and CC0-1.0 are all permissive for this use and contain no copyright of a
  third party that needs a notice here)
- Copyright: none claimed on the texts; `MIT`, `ISC`, `BSD-2-Clause` and `BSD-3-Clause` are the standard
  short texts written out with `{year}` and `{holder}` placeholders
- Used in: `crates/cove-core/src/code_write/templates/license/`
- Changes: none to the four verbatim texts; the `.gitignore` templates beside them are written for this
  project and port nothing

### Webhook events, headers, payload shapes and signatures (Gitea)

- Origin: Gitea, https://github.com/go-gitea/gitea, branch main (December 2026): `modules/webhook/type.go`
  (event names and the mapping to the `X-*-Event` header), `modules/structs/hook.go`, `repo.go`, `issue.go`,
  `issue_comment.go`, `pull.go`, `pull_review.go`, `user.go`, `label.go`, `milestone.go`, `status.go`
  (field names and nesting of the payloads), `services/webhook/deliver.go` (the headers of a delivery and the
  signatures), `routers/api/v1/utils/hook.go` (event groups), `modules/structs/commit_status.go` and
  `models/git/commit_status.go` (the states and the combination rule of commit statuses)
- License: MIT
- Copyright: Copyright (c) 2016 The Gitea Authors; Copyright (c) 2015 The Gogs Authors
- Used in: `crates/cove-core/src/hooks/` (`events.rs`, `signature.rs`, `payload.rs`, `dispatch.rs`) and
  `crates/cove-core/src/statuses/mod.rs`
- Changes: written in Rust, built as JSON values; e-mail addresses are never sent, `fork`, `wiki`, `release`
  and `package` events do not exist, commits carry no file lists, `verification` is `null`
  (`docs/dev/hooks.md`)

The license text is the MIT text of the entry "User name rules, reserved names and e-mail address form
(Gitea)" above, with the copyright line given here.

### Gitea API description (swagger 2.0, version 1.24.5)

- Origin: Gitea v1.24.5, `templates/swagger/v1_json.tmpl` (https://github.com/go-gitea/gitea)
- License: MIT
- Copyright: Copyright (c) 2016 The Gitea Authors; Copyright (c) 2015 The Gogs Authors
- Used in: `crates/cove-api/gitea/swagger.v1.json` (the license text is `crates/cove-api/gitea/LICENSE`).
  It is the reference of the contract check and the source of the OpenAPI document the server publishes.
- Changes: the template placeholders are filled (version `1.24.5`, empty sub-URL) and the file is
  re-indented; the content is otherwise unchanged. The served document keeps only the operations
  ferabido-cove implements, with their definitions and responses copied as they are.

### CodeMirror 6 (web editor bundle)

- Origin: the npm packages `codemirror` 6.0.2, `@codemirror/view` 6.44.3, `@codemirror/state` 6.7.6 and the
  `@codemirror/*` language packages (https://codemirror.net), bundled with esbuild
- License: MIT
- Copyright: Copyright (C) 2018-2021 by Marijn Haverbeke and others
- Used in: `crates/cove-web/assets/vendor/codemirror.js`, loaded lazily by the file editor only
  (E07.28). The entry file and the build recipe are in `scripts/vendor/codemirror/` (`entry.js`,
  `build.sh`); the bundle is committed, there is no build step in `cargo build`.
- Changes: none to the packages; the entry file only wires the editor and the language modes together.

### Package registry behaviour (Gitea)

- Origin: Gitea v1.24 `routers/api/packages`, `services/packages` (https://github.com/go-gitea/gitea)
- License: MIT
- Copyright: Copyright (c) 2016 The Gitea Authors; Copyright (c) 2015 The Gogs Authors
- Used in: `crates/cove-core/src/packages/` (the URL layout, the cleanup rule model, the supported type
  names and the webhook payload shape follow Gitea; the code is written anew, no source was copied).

### Actions runner protocol (actions-proto-def)

- Origin: `proto/runner/v1/messages.proto` and `services.proto` of https://gitea.com/gitea/actions-proto-def
  (the protocol of Gitea's `act_runner`)
- License: MIT
- Copyright: Copyright (c) The Gitea Authors
- Used in: `crates/cove-core/src/actions/proto.rs` (message and field numbers, method names) and
  `crates/cove-transport/src/runner.rs`
- Changes: the codec is written in Rust by hand (no protobuf compiler or crate); only the messages the
  server needs are decoded, unknown fields are skipped. Error answers follow the Connect protocol.

The license text is the MIT text of the entry "User name rules, reserved names and e-mail address form
(Gitea)" above, with the copyright line given here.

## Actions job state resolution (Gitea)

The rules that move a blocked job to waiting or skipped, and the aggregation of job states into the state
of a run (`crates/cove-core/src/actions/runs.rs`), follow the behaviour of Gitea's `services/actions`
(`job_emitter.go`, `jobStatusResolver`) and `models/actions` (MIT License, Copyright The Gitea Authors).
The code is written independently.
### Gitea password hash formats (E18.9)

- Origin: Gitea (https://github.com/go-gitea/gitea), `modules/auth/password/hash/{pbkdf2,argon2}.go`
- License: MIT
- Copyright: Copyright (c) 2016 The Gitea Authors, Copyright (c) 2015 The Gogs Authors
- Used in: `crates/cove-core/src/migrate/gitea_hash.rs` (the parameter sets of the named algorithms; the
  verification is written anew)
- Changes: only the algorithm names and their default parameters are taken over.

## Actions artifact service (Gitea)

The calls of the artifact service (`CreateArtifact`, `FinalizeArtifact`, `ListArtifacts`,
`GetSignedArtifactURL`, `DeleteArtifact`, the signed `UploadArtifact` and `DownloadArtifact` URLs, blocks and
block lists) and the claims of the runtime token (`crates/cove-core/src/actions/results.rs`) follow the
behaviour of Gitea's `routers/api/actions/artifactsv4.go` and `services/actions/auth.go` (MIT License,
Copyright The Gitea Authors). The code is written independently.
The older artifact protocol (`crates/cove-core/src/actions/results_v3.rs`) follows the routes and messages of
Gitea's `routers/api/actions/artifacts.go` in the same way.

## Actions cache service (act)

The routes, request bodies and answers of the cache service (`crates/cove-core/src/actions/cache.rs`)
follow the cache handler of `github.com/nektos/act` as Gitea uses it (`pkg/artifactcache/handler.go`, MIT
License, Copyright (c) 2022 The Gitea Authors and nektos). The code is written independently.

### Package registry protocols (Gitea)

- Origin: Gitea, https://github.com/go-gitea/gitea (MIT): `routers/api/packages/*` and `modules/packages/*`.
- Use: request paths, response shapes and status codes of the npm, Cargo, PyPI, Maven, NuGet, Go, Composer,
  Helm, Debian, Alpine, RPM, RubyGems, Arch, Pub, Swift and Vagrant registries were followed; the code is our own Rust. The Conan, Conda, CRAN and
  Chef registries (`routers/api/packages/{conan,conda,cran,chef}`) were followed the same way (paths, answers,
  status codes); the code is our own.
- Used in: `crates/cove-core/src/packages/formats/`, `crates/cove-transport/src/formats.rs`.
