# Third-party notices

rgit-cove is licensed under the MIT license (see [LICENSE](LICENSE)). Dependencies are managed by Cargo and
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
  `+-/` of Gitea's pattern admits and adds the dot rules of Go's address parser; rgit-cove reserves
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
- Changes: rewritten in Rust without regular expressions; for default branches rgit-cove also refuses a
  leading `-` and the name `HEAD`; a website is parsed with the `url` crate instead of Go's
  `url.ParseRequestURI`, and rgit-cove also refuses white space, a missing host and a user name or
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
