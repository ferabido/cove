# The web UI (`cove-web`)

The web UI is the second interface ([ADR 0003](../adr/0003-functions-first-mcp-first.md)) and follows
[ADR 0005](../adr/0005-web-ui.md) and [concept 05](../concept/05-web-ui.md): pages rendered on the server
from compiled askama templates, enhanced by a few ES modules, every asset embedded in the binary. `cargo
build` is the whole build: no Node.js, no bundler.

## Layout of the crate

| Path | Content |
|---|---|
| `src/lib.rs` | `router(ctx)`: all routes plus the security headers; `ferabido-cove` merges it at `/` |
| `src/pages/<area>.rs` | Template structs and handlers of one area, and its `routes()` |
| `src/render.rs` | `render(&template)`: HTML response (`no-cache`), 500 on a template error |
| `src/i18n.rs`, `locales/*.toml` | Message catalogues (en, de with the forms formal and informal), locale of the request, plurals, dates, error texts |
| `src/error_pages.rs` | 403/404/500/503 pages and JSON errors, by `Accept` |
| `src/assets.rs` | The embedded assets: `url(path)`, the `/assets/` handler |
| `src/security.rs` | The content security policy and the other security headers |
| `build.rs` | The asset pipeline: content hashes, gzip and brotli variants, the import map |
| `templates/layout/base.html` | The base layout every page extends |
| `templates/pages/<area>/` | The page templates |
| `assets/css/`, `assets/icons/`, `assets/js/` | Styles, the icon sprite, the ES modules |

## Rules

- **A thin adapter.** `cove-web` depends on `cove-core` only. A handler parses the request, calls a
  service with the request's `Actor`, and renders the result; no SQL, no repository access, no permission
  decision. The architecture test (`crates/cove-test/tests/architecture.rs`) checks the dependencies and
  scans the sources.
- **Pages work without JavaScript.** Forms are real forms (`GET` for queries, `POST` for commands), links are
  real links. Scripts only improve that.
- **No inline script or style.** The content security policy forbids both; the only inline script is the
  import map, allowed by its hash. Use classes, `data-*` attributes and modules.
- **State in the URL**: filters, sorting, pages, tabs.
- **Switchable.** `interfaces.web = false` serves no web route; building `ferabido-cove` with
  `--no-default-features` leaves the crate out entirely.

## Adding a page

1. A template under `templates/pages/<area>/`, extending the base layout:

   ```html
   {% extends "layout/base.html" %}
   {% block title %}Repositories{% endblock %}
   {% block content %}
   <h1>Repositories</h1>
   {% for repo in repos %}<a href="/{{ repo.owner }}/{{ repo.name }}">{{ repo.name }}</a>{% endfor %}
   {% endblock %}
   ```

   Blocks of the base layout: `title` (required), `head` (extra stylesheets or module scripts),
   `content` (inside `<main id="main">`). Output is HTML-escaped; `|safe` only for HTML the server
   generated and sanitized itself.

2. A template struct and a handler in `src/pages/<area>.rs`; the struct's fields are the template's data:

   ```rust
   #[derive(askama::Template)]
   #[template(path = "pages/repos/list.html")]
   struct RepoList { repos: Vec<RepoView> }

   async fn list(State(ctx): State<Ctx>, Query(q): Query<ListQuery>) -> Response {
       // call the service, map its result (or its error code) to the template's data
       render(&RepoList { repos })
   }

   pub(crate) fn routes() -> Router<Ctx> {
       Router::new().route("/-/repos", get(list))
   }
   ```

3. Merge the area's routes in `src/pages/mod.rs` (`.merge(repos::routes())`, one line per module).

4. A test in `crates/cove-web/tests/` with the harness: start a `TestServer`, create state through the
   services, `client.get_page(path)` and assert on the `Page` (selectors, texts); test the form without
   JavaScript by requesting the URL or posting the form the way a browser would.

Routes of the UI's own machinery live under `/-/` (as in Gitea), so they never collide with owner names;
`/assets/` is reserved for the asset handler. `/-/sample` is the sample page of the pipeline.

## Assets

Every file under `assets/` is embedded. `build.rs` hashes each file (SHA-256, 10 hex digits) and names it
`<dir>/<stem>.<hash>.<ext>`; text files also get gzip and brotli variants, compressed once at build time
and kept when smaller. Names are restricted to ASCII letters, digits, `.`, `_` and `-`.

- In templates, link an asset by its logical path: `{{ crate::assets::url("icons/sprite.svg") }}` gives
  `/assets/icons/sprite.<hash>.svg`. Unknown paths panic in debug builds.
- `/assets/<hashed name>` is served with `Cache-Control: public, max-age=31536000, immutable`, an `ETag`,
  `Vary: accept-encoding` and the brotli or gzip variant when `Accept-Encoding` allows it.
- `/assets/<logical path>` is served too, with `no-cache`, for files that refer to their neighbours
  relatively (the style gallery). Pages never link it.
- The base layout links every `css/*.css` (not subdirectories) in file name order; prefix names with
  numbers if the order matters. Page-specific styles go into a subdirectory and the page's `head` block.
- The icon sprite is `icons/sprite.svg`: `<svg class="icon" aria-hidden="true"><use
  href="{{ crate::assets::url("icons/sprite.svg") }}#name"></use></svg>`.

Budgets (concept 05): core style under 30 KB and scripts under 20 KB compressed; the script budget is a
test (`the_scripts_stay_within_the_budget`). Vendored libraries live under `assets/vendor/` and are loaded on demand
only (the CodeMirror editor bundle, see `docs/dev/code-write.md`); they do not count against the script budget.

## Scripts and the enhancement runtime

ES modules under `assets/js/` without a bundler. The base layout inlines an import map that maps
`cove/<file>` to the hashed URL of `js/<file>`, so modules import each other by bare specifier:
`import { fetchPage } from "cove/fragment.js";`. The entry module `js/cove.js` is loaded on every page; a
page-specific module goes into the page's `head` block as
`<script type="module" src="{{ crate::assets::url("js/editor.js") }}"></script>`.

The runtime is driven by attributes:

| Attribute | Effect with JavaScript | Without |
|---|---|---|
| `<form data-swap="id1 id2">` | Submits with `fetch`, replaces the elements with these ids by those of the response; `GET` forms push the URL | Normal submission, full page |
| `<a data-swap="id" href>` | Loads the link and replaces the element | Normal navigation |
| `<section id="x" data-defer="/url">` | Replaced by the element `#x` of `/url` (immediately, or with `data-defer-on="visible"` when scrolled into view) | Shows its content, usually a link to `/url` |
| `data-prefetch` on a link or an ancestor | Same-origin links are prefetched after a short hover, on touch or on focus (not `download`, `target`, `data-swap`, `data-no-prefetch`) | Nothing |
| `<main data-boost>` (set by the base layout) | Instant navigation (`boost.js`): a plain click on a same-origin link in `<main>` loads the page and swaps `#app-header` and `#main` in a view transition; `pushState`, back/forward swap again, the scroll position is stored in the history state and restored | Normal navigation |
| `data-no-boost` on a link | The link is always a full navigation | |

The swap target is taken from a complete page: the server renders the same page either way, so every
swapped URL also works as a normal page. Swaps use view transitions when the browser has them and the
user does not prefer reduced motion. On any failure (network, a non-HTML or non-2xx response, a missing
target) the runtime falls back to what the browser would have done.

### Instant navigation (E08.7)

The base layout puts `data-boost data-prefetch` on `<main>`, so every ordinary link there is prefetched on
hover or touch and then swapped in place. A page is boosted only when it has `#app-header` and a boosted
`#main` and loads no script that the current page lacks; missing stylesheets are added first (otherwise the browser navigates, so
module-specific pages like the editor keep working). Modified clicks (Ctrl, Shift, Meta, Alt), other mouse
buttons, other origins, `target`, `download` and links on the current URL are left alone. The interaction
budget (click to new content under 1.5 s on a local server, same document kept) is checked by
`e2e/tests/smoke2-instant.spec.js`. Script budget: `boost.js` is part of the 20 KB compressed total
(`tests/pipeline.rs`).

## Security headers

Every response of the web router carries (unless the handler set its own):

- `Content-Security-Policy: default-src 'none'; script-src 'self' '<import map hash>'; style-src 'self';
  img-src 'self'; font-src 'self'; connect-src 'self'; manifest-src 'self'; form-action 'self';
  base-uri 'none'; frame-ancestors 'none'; object-src 'none'`
- `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: same-origin`,
  `Cross-Origin-Opener-Policy: same-origin`, `Cross-Origin-Resource-Policy: same-origin`.

Hashes instead of nonces: the only inline script is the import map, which is fixed at build time, so its
hash is known and pages need no per-request value.

One exception: the file editor page. CodeMirror creates `<style>` elements at run time, which `style-src 'self'`
blocks. That page (`code_pages/edit.rs`, `render_edit`) sends the policy with `style-src 'self' 'nonce-<n>'`
(`security::content_security_policy_with_style_nonce`), `<n>` a fresh `cove_core::random::csp_nonce()` per
response, carried in `data-csp-nonce` on the form; `code-editor.js` hands it to `mount(..., nonce)` of the
bundle, which sets `EditorView.cspNonce`. No `unsafe-inline`, no other page is affected. The bundle is built
by `scripts/vendor/codemirror/build.sh`.

## Texts, languages and error pages

Every visible text lives in `crates/cove-web/locales/` (nested tables flatten to dotted keys, `{name}`
placeholders, plural messages as `one`/`other`). Templates call the helpers by path; the locale of the
request (cookie `cove_lang`, then `Accept-Language`, else English) is set by the router, so a template needs
no extra field:

```html
<html lang="{{ crate::i18n::lang() }}">
{{ crate::i18n::t("layout.skip") }}                      {# plain text #}
{{ crate::i18n::tf("sample.hello", "name", name) }}      {# one placeholder; tf2 for two #}
{{ crate::i18n::tn("sample.items", count) }}             {# plural, {n} is the count #}
{{ crate::i18n::date(ts) }} {{ crate::i18n::datetime(ts) }} {{ crate::i18n::ago(ts) }}   {# unix seconds #}
```

In Rust: `i18n::current()` (the locale of the request: language **and** form of address; use it instead of
`Locale::for_request(&headers)`, which knows neither the user's settings nor the form), then `locale.t(key)`,
`locale.format(key, &[(name, value)])`, `locale.tn(key, n)`, `i18n::error_message(locale, &error)` (service
error to text; field and conflict codes are `error.code.<code>`, error kinds `error.<kind>`). Unit tests check
that every language and form has the same keys and placeholders, that every key used in a template or source
exists and that every code of `cove_core::codes` has a text: a new code needs a text in every language.

### Forms of address in German (E08.11)

German has two complete forms, **formal** (Sie, `Ihr`, `Ihnen`) and **informal** (du, `dein`, `dich`). A form is
a *variant of a language*, not a language of its own: `de` stays one language (`lang="de"`,
`Content-Language: de`, one cookie value), and the form decides only which words address the reader.

- **Files.** `locales/de.toml` holds the texts that do not address the reader (shared by both forms, so they are
  written once). `locales/de.formal.toml` and `locales/de.informal.toml` hold the texts that do, with *the same
  keys*: a form is complete by itself and nothing is overridden (a key is either shared or in every form, never
  both). Neutral wording (an infinitive: "Bitte erneut versuchen", a noun: "Anmelden") belongs in the base file;
  an imperative or a pronoun belongs in the forms. `locale.default_form` in `de.toml` names the form used when
  nobody chose one (`formal`). The same layout is used by the e-mail templates
  (`crates/cove-core/locales/mail/`, see `docs/dev/mail.md`) and the texts of the built-in sign-in and consent
  pages (`crates/cove-auth-web/locales/`).
- **Which form applies.** The signed-in user's own choice (`german_address` of the preferences, stored in
  `user_profiles` next to the language and the theme), else the instance default (`ui.german_address`, default
  `formal`, `docs/config.md`), else `locale.default_form`. `Accept-Language` and the cookie choose the
  *language* only. English and every other language without form files ignore the form. The router sets the
  instance default (`i18n::layer`), `prefs::layer` (behind the session layer) puts the user's choice on top and
  records the locale on the response, so the error page layer renders 403/500 pages in the same form. The one
  gap: the 404 page of a URL that no route matches is made outside the session layer and uses the instance
  default.
- **Choosing.** The appearance settings page (`/user/settings/appearance`) has the select "Form of address in
  German" next to language and theme. It is always shown, with the label and a hint that only German texts
  change, because the language may come from the browser and then no field of the form says German. The
  options come from the files (`Locale::forms()`), their labels from `form.<lang>.<form>`; the empty option
  means "instance default". Over MCP: `get_preferences` and `update_preferences` (`german_address`).
- **Adding a third form** (say `de.casual.toml`) or **a language**: add the file(s), nothing else. `build.rs`
  finds the files (`crates/cove-core/build/locales.rs`), the loader (`cove_core::text::Catalogues`) groups them,
  the selector, the validation of the preference and of `ui.german_address` read the forms from the catalogue.
  For a third German form also add `form.de.<form>` (label) to `en.toml` and `de.toml`, and the same form files
  to `crates/cove-core/locales/mail/` and `crates/cove-auth-web/locales/`; the checks below fail until it
  is complete everywhere. A new language needs `<lang>.toml` with `locale.name` and the same keys as `en.toml`
  in each of the three directories.
- **Checks.** `Catalogues::problems` (run by the catalogue tests of `cove-web`, `cove-auth-web` and the mail
  module) fails if a key is missing in a language or in a form, if a key is in the base and in a form, if the
  placeholders differ, if a text is empty. `cove_core::text::german_address_problems` fails if the informal form
  contains `Sie`, `Ihr`, `Ihre`, `Ihrem`, `Ihren`, `Ihrer`, `Ihres`, `Ihnen`, or the formal form `du`, `dein...`,
  `dich`, `dir` (whole words; a text may list `(key, word)` pairs that are no address, e.g. "Sie werden
  angezeigt" for "they are shown"). The check sees pronouns, not imperatives without a pronoun: put such
  sentences into the forms by hand ("Lade es neu" is du, "Laden Sie es neu" is Sie).
- **Tests.** `crates/cove-web/tests/german_address.rs` runs both forms against a real server (visitors with the
  instance default, the user's choice, the settings form, error pages, the sign-in pages, English untouched);
  `crates/cove-test/tests/mail_notifications.rs` the mails.

A handler answers a bare 403, 404, 500 or 503 (no content type); the router turns it into the error page or,
when `Accept` prefers JSON, `{"error": {"code", "message", "detail", "request_id"}}` (the request id on 500
and 503). A response with its own content type is left alone. The router's fallback answers 404, so unknown
paths get the page too. `/-/sample/status/{403,500,503}` produce the statuses for tests.

## Design system (2026-12 redesign)

The source is the handoff in `design/` (`design/cove.css` is binding, `design/*.dc.html` are the views). The CSS
lives in `crates/cove-web/assets/css/`: `tokens.css` (tokens), `base.css` (reset, type, layout helpers, top bar,
footer), `components.css` (components), `pages.css` and the per-area folders (page specifics),
`highlight.css`/`markdown.css` (code and Markdown). All sheets are linked on every page; nothing is scoped under
`.cove` (that wrapper only exists on the design canvas). No inline `style`, no inline script: a colour that
varies per element comes from a class that sets a custom property (`lc-<hex>` of `/-/labels.css` sets `--c`).

### Tokens

Dark is the default on `:root`; the light values apply under `@media (prefers-color-scheme: light)` and a
`data-theme="light|dark"` attribute (user preference) fixes either. Use only these names in new CSS:

| Group | Tokens |
|---|---|
| Surfaces | `--bg` page, `--bg-alt` top bar / inputs / footers, `--panel` cards, `--panel-2` raised, hover and chips, `--line`, `--line-2` borders |
| Text | `--text`, `--text-2` (secondary), `--text-3` (meta, placeholder) |
| Accent | `--rust-1/2/3`, `--grad` (primary button, active tab, bars), `--on-accent` (text on the gradient), `--accent-text` (links), `--accent-soft` (selection, hover), `--focus` |
| Status | `--ok` (open), `--err` (closed), `--merged`, `--warn` (running), `--neutral`, `--neutral-2` (draft) |
| Diff, syntax | `--add-bg`, `--add-hi`, `--del-bg`, `--del-hi`, `--syn-k/s/c/f/n` (`highlight.css` maps `hl-*` onto them) |
| Shape, space, type | `--r-card` 16, `--r-sm` 10, `--r-pill`; `--s1..s8` (4 to 72 px); `--fs-xs..3xl` (12 to 40 px); `--sans`, `--mono`; `--content` 1180 px; `--shadow-1`, `--shadow-2` (overlays only), `--overlay` |

The old names (`--color-*`, `--space-*`, `--text-*` sizes, `--radius-*`, `--font-*`) still exist as aliases in
`tokens.css` ("Legacy names"), so old rules follow the design. Do not use them in new CSS; rewrite a rule to the
design names when you touch it. Phone breakpoint: `@media (max-width: 720px)`.

### Components (class names)

Design names are used as they are. Existing names that stay (restyled to the design) are in the same table.

| Component | Classes |
|---|---|
| Layout | `.wrap` (= `.container`, max 1180), `.row` (flex, wrap, gap), `.grow`, `.stack`, `.cluster`, `.split` + `.main` + `.side` (side drops below on a phone), `.page-header`, `.hide-sm` |
| Type | `.h1 .h2 .h3`, `.eyebrow`, `.dim`, `.muted`, `.mono`, `.title`, `.meta` |
| Buttons | `.btn` + `.btn-primary` (gradient), `.btn-danger`, `.btn-danger-solid`, `.btn-ghost`, `.btn-sm`, `.btn-lg`, `.btn-icon`, `.iconbtn` (36 px icon button) |
| Forms | `.field` (label + control + `.hint`), `.input`, `.select`, `.textarea` (or `textarea.input`), `.check`, `.field-error`, `.form`, `.form-actions`, `.input-group`, `.input-search` |
| Pills and state | `.pill` (outlined), `.badge` (tinted; `.badge-accent/-success/-warning/-danger/-done`, or `.badge.open/.closed/.merged/.draft/.running`), `.state`, `.count` / `.counter`, `.kbd` / `kbd`, `.label-chip` (issue label, colour from `--c`), `.hex` (+ `.sm`, `.lg`) and `.avatar` (hexagon, initials or image) |
| Cards and lists | `.box` (= `.card`), `.box-header` (= `.card-h`), `.box-body` (= `.card-b`), `.list` (any child is a row; `.list-main`, `.list-title`, `.list-meta`), `.table` (+ `.table-wrap`), `.empty` (+ `.empty-icon`) |
| Navigation | `.tabs` + `.tab` (active: `aria-current="page"` or `.on`), `.segmented` (= `.seg2`), `.pager` (numbered, `a.on`) and `.pagination` (list), `.nav` (top bar), `.tree` (side navigation, file tree) |
| Overlays | `.menu` (`<details>`) + `.menu-panel` + `.menu-item`, `.dialog`, `.palette`, `.toasts` / `.toast` |
| Messages | `.alert` (+ `.alert-info/-success/-warning/-danger`, optional icon first) |
| Timeline | `.tl` + `.ev`, `.react` (= `.reaction`), `.seg` + `.seg-h` (side column groups), `.bar` |
| Code | `.markdown` (= design `.md`), `pre`, `.hl-*`, `.diff` + `.dl.add/.del` + `.hunk` + `.ln` (design diff and line grid; the existing `diff-*` classes follow the tokens too) |

### Old to new names

| Old | New / decision |
|---|---|
| `.app-header`, `.app-header-inner` | `.topbar` (id `app-header` stays, boost.js needs it), `.wrap` |
| `.app-brand`, `.app-brand-mark` | `.brand` with the logo SVG inline in `layout/base.html`; `.app-brand-instance` stays |
| `.app-nav`, `.app-header-actions`, `.app-search` | `.nav` (`a.on`), `.grow` + `.search` (a real form with an input) |
| header buttons (`btn-ghost` bell, plus, user) | `.iconbtn`; user avatar is `.hex`; unread count is `.counter#notifications-count` in the bell |
| `.container` | `.wrap` (both work) |
| `.box*` | `.card*` are aliases, `.box*` stays (224 uses) |
| `.label` (form label) | stays: the design's `.label` chip is `.label-chip` here |
| `.segmented` | `.seg2` is an alias |
| `.settings`, `.settings-nav` | `.split.settings` with `aside.side > nav.tree` and `.main.stack.settings-body` |
| `.repo-header` / `.repo-title` | `.repo-header > .repo-head.row` (hex, `.repo-id`, `.repo-actions`) + `.tabs`; ids (`repo-header`, `star-button`, `watch-menu`, `repo-description`) unchanged |
| `.reaction`, `.reaction-mine` | look of `.react` / `.react.on` |
| avatars (`.avatar`) | hexagon shape (design), sizes `-xs -sm -lg` |
| `.state-open/-merged/-closed` | stay (icon colours); `.badge.open` etc. for the pill |
| label colours `lc-<hex>` | now only `--c`; tint, border and dot derive from it |

### Page patterns

- **Page**: `layout/app.html` gives topbar, `<main>`, `.wrap.app-main`, footer. A page starts with `.page-header` (`.h1` left, `.row` of actions right) or, in a repository, the shared `repo/header.html` (hexagon, `owner / name`, visibility badge, description, watch / star / fork, tabs).
- **Lists**: one `.box.list` (or `.table`), row = `.badge` state, `.grow` with `.title` over `.meta`, trailing meta. Empty list: `.empty` inside the box. Pagination below.
- **Detail pages**: `.split` with `.main.stack` (cards, `.tl`) and `.side` (`.seg` groups with `.seg-h`).
- **Forms**: `.card` with `.card-h` title and `.card-b.stack`; each control in a `.field`; a `.row` with the primary `.btn-primary` last.
- **Settings**: `layout/settings.html` and `layout/repo_settings.html` give the shell (side `.tree`, `.main.stack`); fill the block `section` with `.card`s.
- **Overlays**: the command palette (`#palette`, `layout/app.html`) is a `<dialog class="palette">`; `palette.js` fills `#palette-list` with `.palette-item`.

### Building a page in the new style

1. Extend `layout/app.html` (or `settings`/`repo_settings`), fill `title` and `page`; include `repo/header.html` for repository pages.
2. Compose with the classes above; write no colour, size or spacing outside the tokens, no `style` attribute.
3. Icons: `{{ m::icon("name") }}` from `assets/icons/sprite.svg` (add a `<symbol id="i-name">` and show it in `assets/gallery.html`; a test checks both).
4. Texts through `crate::i18n::t`, English and German. Keep ids, form names and `aria` attributes that tests and scripts use.
5. Check light, dark and 390 px wide.

## Application pages, sign-in and first-run setup

- **Layout.** Application pages extend `layout/app.html` (the base layout plus instance name, navigation and
  user menu) and fill the block `page`. The struct has a field `shell: pages::shell::Shell`, built by
  `Shell::new(ctx, &viewer, path, active)` (one query: the user's name) or `Shell::minimal` (no
  navigation: setup, sign-in, consent). Icons come from the macros of `layout/macros.html`
  (`{{ m::icon("plus") }}`).
- **Sessions.** `cove_web::router(ctx, auth, setup_token)` is mounted at `/` and puts its pages behind
  `auth.protect(..)` itself (the assets and the fallback stay outside, so `POST /mcp` of a switched-off endpoint
  answers 404, not a CSRF 403); handlers
  take `Viewer` or `SignedInUser`. `cove_web::styled(auth)` gives the `AuthWeb` a `PageRenderer`, so
  `/user/login`, sign-out and consent are rendered with the design system (templates in
  `templates/pages/auth/`, same forms and element ids as the plain pages of `cove-auth-web`).
- **First-run setup.** While the instance has no administrator and `setup_token` is `Some`, every page
  except `/assets/` and `/-/` redirects to `/-/setup`. The token is made at start (`SetupToken::generate`),
  printed in the serve banner and kept in memory only; the page calls `cove_core::setup::complete_setup`
  (administrator through `users::bootstrap_admin`, instance name and base URL in `meta`), signs the
  administrator in and redirects to `/`. Afterwards `/-/setup` answers `404`. The cookie mode of the
  sessions follows the base URL given at start, so a changed scheme or host is complete after a restart.
- **Dashboard** (`/`) and **new repository** (`/repo/new`): searches and creates through
  `discovery::search_repositories` and `repos::create_repository`; filter, sort and cursor in the URL
  (`q`, `sort=<field>-<asc|desc>`, `cursor`); field errors are the service's codes, written by
  `i18n::error_text`. A created repository leads to `/?created=<owner>/<name>` until the repository page
  exists.
- **Repository pages** share the header `repo/header.html` (owner/name, visibility badge, tabs) built by
  `pages::repo_header::load`, which goes through `repos::get_repository`: a repository the viewer may not see,
  or whose issues unit is off, is a plain 404; an anonymous viewer of something that needs a session is sent
  to sign in. `RepoHeader::can_write` only decides which controls are shown; the services decide.
- **Issues** (E10.10, E10.12, E10.13): `/{owner}/{repo}/issues` (list), `/issues/new`, `/labels` (+ `/{id}/edit`,
  `/{id}/delete`), `/milestones` (+ `/new`, `/{id}`, `/{id}/edit`, `/{id}/toggle`, `/{id}/delete`) and the
  user page `/issues` (tabs `assigned`, `created`, `mentioned`). Filters are plain `GET` parameters
  (`state`, `q`, `label` repeated, `milestone` or `!none`, `assignee`, `no_assignee`, `author`, `mentioned`,
  `sort`, `cursor`, `tab`), parsed by `pages::issue_list::Params`, which also builds the links that keep them.
  A list page costs the service queries of `issues::list_issues_detailed` (labels, assignees and milestone of
  the whole page in three queries), `count_issues` and the filter options; tests pin the budgets and that
  more issues do not mean more queries. Deleting asks first on a page of its own (`issues/confirm.html`).
- **Templates** (E10.14, `pages/issue_templates.rs`): the list's "New issue" button leads to
  `/{owner}/{repo}/issues/new/choose`, which lists the templates of the default branch, a blank issue where `config.yml`
  allows it and its contact links, and redirects to the plain form when the repository has none.
  `/issues/new?template=<file>` pre-fills the ordinary form from a Markdown template (title, body, labels,
  assignees) and shows a page of its own for a YAML issue form (`issues/new_form.html`, controls named
  `form-field-<key>`); the POST with a hidden `template` turns the answers into the body through
  `issues::render_template_issue`, shows required fields as field errors (422) and opens the issue.
- **Edit history** (E10.20, `pages/issue_history.rs`): the "edited" marker of the issue body and of a comment links to
  `/{owner}/{repo}/issues/{number}/history[?comment=<id>]`, which lists the versions (`issues::list_content_versions`, 20 a
  page, text only). A version other than the newest has a delete link to a confirmation page and a `POST`
  (`.../history/{version}/delete`); the service decides who may (author of the content, admin of the repository).
- **Label colours** cannot be inline styles (the policy forbids them): a page links `/-/labels.css?c=<rrggbb>&c=..`,
  a generated stylesheet with a class `lc-<rrggbb>` per colour (background and the black or white text with the
  better contrast), immutable and served outside the session layer like avatars (`pages::label_css`).
- **Registration** (`/user/sign_up`, E04.6): the policy is an instance setting in `cove_core::users`
  (`RegistrationPolicy`: `closed` by default, `open`, `approval`; `update_registration_settings` also takes an
  allow-list of e-mail domains; migration 0022 keeps the sign-ups that wait). `users::register` creates the
  account (disabled and pending under `approval`), `users::approve_user` (MCP tool `approve_user`) or
  `enable_user` approves it. Closed: the page is 404 and the sign-in page has no link; open: the new account is
  signed in; approval: the page says an administrator has to approve first.
- **Two-factor** (E04.8, E04.9): `/user/settings/security` (`pages/security.rs`): authenticator app (QR code as inline
  SVG, key, confirming code, recovery codes shown once), passkeys and security keys (the module
  `js/webauthn.js`, loaded by `js/cove.js`, runs the ceremony for buttons with `data-webauthn`; the JSON
  endpoints are `POST /user/settings/security/credentials[/options]`), and the second step of the sign-in
  (`/user/login/second-factor`, `/user/login/passkey`, in `cove-auth-web`). Rules: `docs/dev/services.md`.
- **Settings** (`/user/settings`, E04.7): `profile`, `account` (password), `appearance`, `keys` (placeholder
  until M08), `applications` (access tokens on `cove_core::tokens`; connected applications (OAuth grants, with revoke) and
  the user's own OAuth applications with a one-time client secret are on `cove_core::oauth`, E03.17). The profile, the preferences (language `en`/`de` or empty for the browser's, theme
  `system`/`light`/`dark`) and the avatar are in `cove_core::users` (migration 0023). The avatar upload is a
  multipart form whose CSRF token is in the action's query (`?_csrf=`); the service decodes it (`image`
  crate, pure Rust: PNG, JPEG, GIF, WebP, at most 1 MiB and 8192 px a side), crops it square, scales it to
  256 px and stores a freshly encoded PNG, so no metadata survives. `/-/avatar/{name}` serves it, or an SVG
  identicon, outside the session layer. `prefs::layer` (behind the session layer, one query for a signed-in
  user) puts the user's language before the cookie and `Accept-Language` and sets `data-theme` on `<html>`;
  saving the language also sets the `cove_lang` cookie for the pages outside the session.

## Issue page and the Markdown editor (E10.11)

- `/{owner}/{repo}/issues/{number}` (`pages/issue_page.rs`): timeline from `issues::list_timeline` (cursor in
  `?cursor=`, 30 entries a page), comments rendered by `pages/markup.rs` (`cove-markup` in comment mode, cache
  key = entry plus a hash of the text), then `@name` and `#123` linked per request for users and issues the
  viewer may see (`link_references`; lookups capped at 24 per page). Every change is a plain `POST` form
  (`comment`, `title`, `state`, `labels`, `milestone`, `assignees`, `comments/{id}/edit`, `comments/{id}/delete`
  with a confirmation page) that redirects back; a refused form re-renders the page with status 422. The page
  only hides controls (`can_write`, author); the services decide.
- The editor is the macro `layout/editor.html` (a textarea; the toolbar and tabs are `hidden` until
  `js/editor.js` runs) and three endpoints behind the session layer (`pages/editor.rs`): `POST /-/preview`
  (CSRF header from the page's `<meta name="csrf-token">`), `GET /-/complete/mentions` (participants, then
  user search) and `GET /-/complete/issues` (number prefix or title words). Pages that use the editor add
  the meta tag and the module script in their `head` block.

## Projects and boards (E21.3)

`pages/projects.rs`, templates in `templates/pages/projects/`, script `js/board.js`, styles `css/projects/board.css`.
Service: `docs/dev/projects.md`.

- **Routes**, one handler set for three owners: `/{owner}/{repo}/projects`, `/org/{name}/projects` and
  `/{owner}/-/projects` (a user's projects; `-` is not a repository name, so it never collides), each with `/new`,
  `/{id}` (the board), `/{id}/edit`, `/toggle`, `/delete` (confirmation page), `/columns` (add),
  `/columns/{column}/{edit,move,delete}` and `/cards` (quick add), `/cards/{card}/{move,remove}`. The `Req`
  extractor reads the owner and numbers from the path; a project whose owner is not the one in the URL is a 404.
  The repository header has a Projects tab; the issue page's sidebar section links the board.
- **No JavaScript needed.** Every change is a plain `POST` that redirects back to the board; a refused change
  redirects with `?notice=<code>` (the text of `error.code.<code>`). The card forms (in a `<details>` per card) move
  to a column at the top or bottom or one place up or down, the column menu edits, reorders and deletes; quick add
  takes `12`, `#12`, `repo#12` or `owner/repo#12`. The filter (`q`, `state`) is a `GET` form the server applies too.
  The cards of a column are cut at 100 (`get_board`), with a note.
- **`board.js`** (loaded on the board page only; forms with `data-swap="board"` swap the `#board` element):
  - pointer: `pointerdown` on a card (not on its links and buttons), after 5 px a ghost follows the pointer and the
    card is placed live between the cards under it; Escape cancels;
  - keyboard: focus a card (roving tabindex, arrows move the focus), Space or Enter picks it up, arrows move it
    (up and down within, left and right between columns), Space or Enter drops, Escape cancels; every step is
    announced in `#board-live` (texts in `data-msg-*` attributes of `#board`, localized);
  - a drop `POST`s `column`, the neighbours `above` and `below` and `if_version` (the `data-version` of the board) to
    `{cards}/{card}/move` with `Accept: application/json`; the answer carries the new version. Moves are sent one
    after the other. `409 stale_board` or any error loads the page again, swaps `#board` and shows a notice;
  - the text and state filter also applies live on the loaded cards.
- **Controls are only hidden** for readers (`can_write`: the repository permission, or
  `projects::can_change` for organizations and users); the services decide.
- Cards show number, title, state, kind and (on organization and user boards) the repository. Labels and
  assignees are not on the service's `Card` yet, so they are not shown.

## Stars (E13.6)

`pages/stars.rs`, templates in `templates/pages/stars/`. Service: `docs/dev/stars.md`.

- **The star button** is part of the repository header (`repo/header.html`): a plain `POST` form to
  `/{owner}/{repo}/star` or `/unstar` with the CSRF field and a hidden `return_to` (the page the header is on; only
  paths of this site are followed, anything else leads to the stargazers page), next to the count, which links to
  `/{owner}/{repo}/stargazers`. Anonymous visitors see the count only. With JavaScript the form swaps `#repo-header`.
  The header costs one query more for "did the viewer star it" (`stars::is_starred`).
- **Stargazers** (`/{owner}/{repo}/stargazers`) and the **starred repositories of a user** (`/{user}/-/stars`; there is
  no profile page yet, so the stars have a page of their own) are cursor pages (`?cursor=`, 30 a page). Both show
  what the service shows the viewer: a private repository's stargazers are a 404 for outsiders, and the starred list
  leaves out repositories the viewer may not read.
- The dashboard links to the own starred list and offers the sort "Most stars" (`sort=stars-desc`).
## Inbox, watch and subscribe controls (E13.7)

- **`/notifications`** (`pages/notifications.rs`, `templates/pages/notifications/inbox.html`): the inbox of the
  signed-in user (anonymous visitors are sent to sign in). Tabs `?state=unread` (default), `read`, `pinned`;
  entries grouped by repository in the order of the newest event; cursor pages (`?cursor=`). One list query
  and one counter query.
- **Forms** (plain `POST`, `_csrf`, answered with `303` back to the tab): `POST /notifications/read`
  (`scope` = `all` | `repository` + `repository` | `id` + `id`) and `POST /notifications/{id}/pin`
  (`pinned` = `1` | `0`). The page holds no rule: the services check the owner of an entry.
- **A visit reads the entry:** the issue page calls `notifications::mark_thread_read` for a signed-in viewer
  before it builds the header, so the counter already shows the new value. It costs one read query when nothing
  is unread.
- **Header counter:** `Shell::unread` (`get_notification_counts`, one query, signed-in only), shown as a bell
  with a badge in `layout/app.html` (`#notifications-link`, `#notifications-count`).
- **Watch menu** in the repository header (`#watch-menu`, signed-in only; `get_watch_level`, one query): three
  buttons post `level` and a `back` path to `POST /{owner}/{repo}/watch`. A `back` that is not a single-slash
  path falls back to the issue list.
- **Subscribe control** in the issue sidebar (`#side-notifications`; `get_thread_subscription`, one query):
  `POST /{owner}/{repo}/issues/{number}/subscribe` with `action` = `subscribe` | `unsubscribe`.
- **Query budgets** of the page tests grew by these queries; tests that count queries wait for the event bus
  (`events().wait_idle()`) first, because the fan-out of earlier events runs in the background.

## Code pages (E07.15, E07.16, E24.8)

`crates/cove-web/src/code_pages/` (templates `templates/pages/code/`, partials `templates/code/`, styles
`assets/css/code/code.css`, script `assets/js/copy.js`). The module documentation of `code_pages/mod.rs` is the
contract for the pages that build on it (file view, raw, language bar).

| Route | Page |
|---|---|
| `/{owner}/{repo}` | the root of the default branch (the tree view with `home`), or the empty-repository page when there is no branch |
| `/{owner}/{repo}/src/{branch,tag,commit}/{ref}/{path}` | a directory; a path that is not a directory goes to `code_pages::file::file_page` |
| `/{owner}/{repo}/-/last-commits?kind&ref&path&cursor&n` | the deferred fragment (a complete page; the runtime takes `#tree-list`) |
| `/{owner}/{repo}/-/refs?kind&q&rk&ref&path&cursor` | the ref switcher's list (branches or tags), a plain `GET` page |

- **Reference and path.** A reference may contain slashes, so the URL is split by asking
  `code::resolve_revision` with `refs/heads/<name>` or `refs/tags/<name>` for the longest prefix of the segments
  (at most 8) first. A commit is one segment (4+ hex digits, a full id in the links). Unknown reference, path or
  a wrong kind is a plain 404.
- **Listing.** `code::list_directory` with `last_commits`, 100 entries a page (`?cursor=`). Directories come first,
  symbolic links and submodules are marked (`.tree-note`; a submodule has no link). The latest-commit bar is
  `list_commits` with limit 1 (with the path for a subdirectory). The README is the first of `README.md`,
  `.markdown`, `.mdown`, `.rst`, `.txt`, bare `README` on the first page of the listing, rendered by `cove-markup`
  with the links of the reference.
- **Last commits.** Complete from the cache: inline. Otherwise the entries are shown without them and
  `#tree-list` has `data-defer` (and a link `#tree-pending` without JavaScript) to the fragment URL, which polls
  the cache's job up to 3 x 400 ms and defers again at most 3 rounds (`n`) before it shows a note.
- **Switcher.** `<details id="ref-switcher">` in the code bar: the default branch (when not on it), the tabs
  Branches/Tags, the filter form (`GET /-/refs`) and `#ref-list`, a fragment loaded when the panel opens
  (`data-defer-on="visible"`, `data-keep-title`: the page title stays). Without JavaScript the tabs and the form
  lead to the refs page, which lists up to 50 names (default branch first when it matches the filter) with
  `More` as a cursor link. The code pages never list references themselves (so their ETag does not depend on
  them).
- **Clone widget.** `code/macros.html` (`clone_widget`, `copy_row`): HTTP and SSH URLs from
  `Repository::clone_urls` in read-only inputs; the copy buttons are `hidden` in the markup and shown by
  `copy.js`. The empty-repository page shows them with the push instructions for people who may push.
- **Conditional requests.** See the module documentation of `code_pages`: the ETag covers the commit, the URI,
  the signed-in user, the CSRF token, theme, language and form, the repository header state and a 10-minute
  bucket (relative times); a final page is `private, no-cache` with `ETag` and `Vary: Cookie, Accept-Language`;
  the 304 is answered before any git work. Pages whose last commits are still missing have no ETag. A code
  page that shows more state than the commit must add it to `page_key`.
- **Tests.** `cargo test -p cove-web --test code_pages` (slashes, tags, commits, symbolic links, submodules,
  README, deferred fragment with `last_commits.quick_budget_ms = 0`, the switcher without JavaScript, the empty
  repository, 304) and the budgets `pages.*` (`cargo test -p cove-test --test budgets_pages`).

## Raw and media endpoints (E07.18)

`code_pages/raw.rs`: `GET|HEAD /{owner}/{repo}/raw/{branch|tag|commit}/{ref}/{path}` (also under
`/-/user-content/` so a separate content host can serve it, `security.user_content_host`). The bytes come from
`code::read_raw` (streamed, flat memory); the response is **user content** built by
`security::user_content_response`, never a page of this site.

- **Reference and path** are one URL tail. `locate` takes the longest prefix that names a branch (`refs/heads/..`)
  or tag (`refs/tags/..`); a commit is the first segment (7 to 64 hex digits, abbreviations allowed). The same
  function serves the file view. No match, a directory, a link or a submodule is a plain 404.
- **Types**: by extension (images, PDF, audio, video), else from the first 8,000 bytes (PNG, JPEG, GIF, WebP and
  PDF signatures; no NUL byte and valid UTF-8 means text, a byte order mark sets the UTF-16 charset), else
  `application/octet-stream`. HTML, XML, scripts, style sheets and Markdown are `text/plain`; SVG is
  `image/svg+xml` and is only embedded as `<img>`. Every response has `nosniff` and
  `Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; img-src data:; sandbox`. The one
  exception is PDF (the browser's viewer does not run in a sandboxed document): `default-src 'none';
  frame-ancestors 'self'` and `X-Frame-Options: SAMEORIGIN`, so only this site frames it.
- **Disposition**: `inline` for text, images, PDF, audio and video; `attachment` for other binaries and with
  `?download=1`.
- **Conditional and range**: `ETag` is the blob id (`"<hex>"`), `If-None-Match` (lists, `W/`, `*`) answers 304;
  one `Range` is honoured (206, `Content-Range`), an unsatisfiable one is 416, a malformed or multiple range
  gets the whole file; `If-Range` is honoured for the ETag only. `Cache-Control: private, max-age=0,
  must-revalidate` (the cache may keep it but must ask).
- Tests: `cargo test -p cove-web --test code_raw`.

## File view (E07.17)

`code_pages/file.rs`, template `pages/code/file.html`, script `js/file-lines.js`, style `css/code/file.css`.
`file_page(ctx, viewer, header, FileTarget { kind, ref_name, revision, path, here }, &FileQuery)` renders a path that
is a file at a resolved revision (404 for anything else); the route of the tree view calls it. Until that route
exists `file::interim_routes` serves `/{owner}/{repo}/src/{branch|tag|commit}/{ref}/{path}` (remove it then).

- **Text**: `code::read_file`, highlighted by `cove-markup` (cache key: blob id) on the blocking pool; one table
  row per line, `tr#L<n>` with a link `a[data-line]` whose number is drawn by CSS (copying code does not copy
  numbers). `#L10-L20` marks a range (`file-lines.js`; click sets, shift-click extends, the permalink button
  follows); without the script `:target` marks one line. `?wrap=1` wraps lines (a link, no script).
- **Limits**: over 512 KiB (`MAX_VIEW_BYTES`) or 20,000 lines (`MAX_VIEW_LINES`) the page shows a note with the raw
  and download buttons. Binary files likewise. The highlighter's own limit (2 MiB, 2 s) cannot be reached.
- **Permalink**: on branch and tag URLs the button leads to `/src/commit/<id>/<path>`.
- **Previews** are embedded from the raw endpoint (`#preview`): `<img>` for images and SVG (never inline SVG; the
  raw response is sandboxed and an image cannot run scripts), `<audio>`, `<video>` and, for PDF, an `<iframe>`.
  Those pages (only) extend the content security policy by `media-src 'self'` or `frame-src 'self'`.
- **Links** show the target (a link when the path stays inside the repository), **submodules** their commit,
  **LFS pointers** a placeholder with object id and size (`#lfs`).
- Tests: `cargo test -p cove-web --test code_file` (helpers in `tests/code_support/`).

## Diff component (E07.21, E07.23)

`code_pages/diff.rs`, templates `templates/code/diff.html` (the component), `code/diff_rows.html` (row macros) and
`pages/code/diff_context.html` (the expansion fragment), style `css/code/diff.css`, script `js/diff.js`. The module
documentation of `diff.rs` is the contract; in short, a page that shows a diff (the commit page, the compare view,
later the pull request pages) does this:

1. `DiffOptions::from_query(&DiffQuery)`: `view=split`, `w=1` (ignore white space), `path=` (one file or
   directory), `cursor=` and `chunk=` of a later chunk. State is in the URL; every toggle is a plain link.
2. Calls `get_diff` or `compare` with `DiffOptions::service_view()` (hunks with intra-line marks, 50 files or
   2,000 lines per chunk) and, on the first chunk of a diff that has more chunks, once more with
   `stats_view()` (statistics of up to 300 files) for the tree.
3. `diff::build(&Source { owner, name, page: PageUrl }, &diff, stats, &opts)` gives the `DiffBlock`; the page's
   template has the field `diff` and `{% include "code/diff.html" %}`, and adds the stylesheet and `js/diff.js`.

- **Highlighting** is per hunk and side (old side: context and deleted lines; new side: context and added
  lines), by `cove-markup`, cached by blob id and line range, on the blocking pool. **Intra-line** marks of the
  service are laid over the highlighted HTML (`mark_changes`): a mark never spans a tag.
- **Context** is expanded lazily: hidden lines before, between and after hunks are `tbody.diff-gap` rows with
  links to `GET /{owner}/{repo}/-/diff-context?commit&path&from&to&d&dir=all|up|down&view&id`, a complete page
  holding the element `#<id>` with the lines (read from the new side with `code::read_file` at the new commit;
  `d` is the offset to the old line numbers). Up to 100 hidden lines expand at once, more by 50 from either side;
  the end of a file is unknown and expands downwards. `js/diff.js` replaces the gap in place
  (`a[data-diff-swap]`, no history entry); without it the link opens the fragment page.
- **Images** (by extension) are shown before and after from the raw endpoint, next to the text diff (SVG).
- **Beyond the limits**: the next chunk is `#diff-chunk-N`, a link with the service's cursor
  (`?cursor=..&chunk=N`) that `js/diff.js` loads in place; it is also an ordinary page. A file continued on the
  next chunk says so (and its anchor gets the number of the first hunk as a suffix).
- **Collapse**: every file is a `<details open>`.
- **Tree** (E07.23): nested `<details>` of the changed files (open to the first level, entirely up to 60
  files) beside the diff; a file on the current chunk links to its anchor `#diff-<hash of path>`, others to
  `?path=` (a one-file view). It lists at most 300 files and says how many more there are. Narrow screens put
  it above the diff. Every file header has previous and next links (anchors).
- **Tests**: `cargo test -p cove-web --lib code_pages::diff` (marks, split pairing, gaps, ids) and the page
  tests of the commit page, `cargo test -p cove-web --test code_commit`.

## Commit page (E07.22)

`code_pages/commit.rs`, templates `pages/code/commit.html` and `commit_refs.html`.

| Route | Page |
|---|---|
| `/{owner}/{repo}/commit/{sha}` | the commit: message, author and committer, parents, statistics, diff, link to the tree |
| `/{owner}/{repo}/commit/{sha}.diff`, `.patch` | the unified diff (against the first parent, `?parent=N` for another), `.patch` with a mail header |
| `/{owner}/{repo}/-/commit-refs/{sha}` | the branches and tags that contain the commit (the deferred fragment of the page) |

- An abbreviated id (4 hex digits or more) redirects (303, query kept) to the full id; an unknown id, a name that is
  not a commit and a repository the viewer may not see are a plain 404. A merge commit shows a diff against one parent
  at a time and links the others (`?parent=N`); a root commit compares with the empty tree.
- The message is escaped text (`white-space: pre-wrap`), with `@name`, `#123` and commit ids linked through
  `pages::markup::link_text` (see "Commit references in text").
- `#containing` is `data-defer-on="visible"`: the page never walks references itself (`get_commit` without
  `containing`); without JavaScript the section is a link to the fragment page.
- `.diff` and `.patch` are built from the structured model page by page (300 files, 20,000 lines) up to 32 MiB
  (`413` beyond), `Content-Type: text/plain`, an `ETag` of commit, parent and form. They match `git diff -M` of the
  parent and the commit apart from the abbreviated ids of the `index` lines (test). A hunk the model cut at 1,000
  lines is cut in the download as well; the model carries no `--binary` data, so binary files are the
  `Binary files ... differ` line.
- ETag and 304: as for the other code pages (`page_key` plus the commit), answered before any git work for a full id.
- Tests: `cargo test -p cove-web --test code_commit` (message, people, hunks, gaps, images, views, white space,
  chunks, root and merge commits, unknown ids, redirect, 304, private repositories, downloads against `git diff`,
  containing references, German texts).

### Navigation of a diff (E07.23)

The tree and the anchors work without JavaScript (see above). `js/diff.js` adds, per page path:

- **Viewed marks**: the checkbox of a file header (hidden in the markup, shown by the script) is kept in
  `localStorage` under `cove:viewed:<path of the page>` (the file paths); a viewed file is collapsed, its tree entry
  dimmed (`is-viewed`), and the tree header counts them (`#diff-viewed-count`, text template in `data-msg`). Marks are
  applied again to chunks loaded in place (`cove:swapped`).
- **Keys**: `j` and `k` go to the next and the previous file (the anchor is put in the URL and the file header
  gets the focus); ignored while typing and with modifier keys.
- Test: `cargo test -p cove-web --test code_commit navigation` (anchors, chain of previous and next links, hidden
  checkbox, the script's storage and keys); the script itself has no browser test (the server tests check what the
  server sends).

## Commit references in text (E07.24)

`pages/markup.rs`: `#123` and `@name` were linked per request already; commit ids join them. `cove-markup` reports
`Reference::Commit(id)` and `Reference::RepoCommit { owner, repo, sha }` (`docs/dev/markup.md`);
`markup::resolve` looks each distinct id up with `code::resolve_revision` (the viewer's actor, the current
repository or the one in the reference; only a *commit* counts) and `markup::link` writes
`<a class="commit-ref" href="/{owner}/{repo}/commit/{full id}"><code>{as typed}</code></a>`. A commit that does not exist,
an ambiguous abbreviation and a repository the viewer may not read stay text. Everything that goes through
`resolve` and `link` gets this: issue pages and comments, the editor preview, and `markup::link_text` for plain
text such as commit messages (`link_text(ctx, actor, repo, owner, name, text)` escapes the text, links it and returns
HTML to show with `white-space: pre-wrap`; the commit page uses it, the commit lists can too). Tests:
`cargo test -p cove-markup`, `cargo test -p cove-web --lib markup`, `cargo test -p cove-web --test code_refs`
(public, private and unknown commits for anonymous, unrelated and authorized viewers).

## Compare view (E07.27)

`code_pages/compare.rs`, template `pages/code/compare.html`.

| Route | Page |
|---|---|
| `/{owner}/{repo}/compare/{base}...{head}` | what `head` did since the merge base of the two (three dots) |
| `/{owner}/{repo}/compare/{base}..{head}` | the difference of the two trees (two dots) |
| `/{owner}/{repo}/compare?base=&head=&mode=three\|two` | the pickers' form: redirects (303) to the canonical URL when both names are given, else shows the form |

- A name is a branch, a tag or a commit id (resolved by the service) and may contain slashes. Names never contain
  `..`, so the first `..` of the tail is the separator (`parse_spec`); a tail without it, an unknown name and a
  repository the viewer may not read are a plain 404.
- The pickers are text inputs with a `<datalist>` of up to 100 branches and 100 tags (no script needed).
- Identical tips (same commit) show `#compare-same` and no diff. Unrelated histories under three dots
  (`Invalid base/no_merge_base`) show `#compare-unrelated` with a link to the two-dot form, which works.
  Otherwise: ahead and behind counts, the merge base, the first 20 commits of `head` that `base` lacks (a note and
  a link to the history of `head` when there are more), a link that switches the mode, and the diff component
  (`PageUrl` is the compare URL, so toggles, chunks and `?path=` stay on it).
- ETag over the two resolved commits, the mode and `page_key` (304 before the comparison runs). Budget:
  `pages.compare` (`tests/budgets_pages.rs`).
- Tests: `cargo test -p cove-web --test code_compare` (three and two dots, slashes on both sides, tags and ids, identical
  tips, unrelated histories, the form redirect, unknown names, private repositories, 304, German).
  The push hint of the repository (M13) can link `/compare/{default}...{branch}`; the pull request form builds on this page.
## Commit list (E07.20)

`code_pages/commits.rs`, template `pages/code/commits.html`, style `css/code/history.css`.
`/{owner}/{repo}/commits/{branch|tag|commit}/{ref}/{path}` (`/{owner}/{repo}/commits` redirects to the default
branch) is `code::list_commits` on the resolved reference; the reference is split from the path like on the tree
route (slashes allowed).

- **Pagination** is the service's keyset cursor, never a count: "Older commits" links to `?cursor=..`, a page
  costs what the first page costs. Every link keeps the filters (a cursor belongs to its filters; one used with
  other filters answers 422 with a note). "Newer" is the browser's back button.
- **Path history**: a file follows renames by default; `?follow=0` switches that off (a link, so it works
  without script; the toggle `#follow-toggle` is shown only when the path is a file at the reference). When
  the walk passed a rename the page says under which name the older commits were found (`#history-renamed`).
  A directory, or a path deleted at the tip, has a history without the toggle.
- **Search**: `q` (a line of the message) and `author` (`Name <email>`), case-insensitive substrings, as plain
  GET fields of `#history-search`.
- **Authors** are mapped from the e-mail address to an account by `users::commit_authors` (one batched query
  per page: verified addresses of active accounts, `cove_store::mail::verified_names`); the author links to
  `/{user}`, anyone else is a plain name. A failed lookup leaves plain names.
- Rows are grouped by the committer's day (UTC), show the short id, a merge badge, "committed by" when the
  committer is another person, and link to `/{owner}/{repo}/commit/{id}` and to the tree at that commit.
  Error states: `422` for invalid filters or cursor, `504` when the service ran out of time, both with a note
  and without an `ETag`.
- **Conditional**: like the other code pages (`304` for an unchanged tip; the URI with filters and cursor is in
  the tag).
- The ref switcher on this page still leads to the `src` pages of the other reference.
- Tests: `cargo test -p cove-web --test code_history` (history, renames, search, paging, slashes, 304),
  `cargo test -p cove-core --lib commit_authors`, and the budget `pages.commits`
  (`cargo test -p cove-test --test budgets_pages_history pages_commits`): the first and second page of
  `main`, the hot file, a renamed file and a message search on the reference repository.

## Branches and tags (E07.25)

`code_pages/branches.rs`, templates `pages/code/{branches,tags,ref_delete}.html` (rows in `code/macros.html`, the
tab bar in `code/ref_tabs.html`), style `css/code/history.css`. Routes: `GET|POST /{owner}/{repo}/branches`,
`GET|POST /{owner}/{repo}/branches/delete`, and the same under `/tags`.

- **Branches**: `code::list_branches` with `divergence: true` (ahead/behind against the default branch, one shared
  walk per page), 50 a page in name order with the keyset cursor, filter `?q=` (substring of the name). The
  default branch is shown on top of the first page (when it matches the filter; its last commit through
  `get_commit`) and left out of the groups. **Active** and **stale** groups: a branch is stale when its tip is
  older than `STALE_DAYS` = 90 days (committer time against the server's clock; no date counts as active). The
  split is per page, because names, not dates, order the pages. Rows link to the tree, the history and
  `/compare/{default}...{branch}`.
- **Tags**: `code::list_tags` (page of 50, same cursor and filter). An annotated tag shows its message (cut at
  2 KiB, a signature block removed), the tagger and the date of tagging (`Tag::annotation`, from
  `cove_git::code::TagAnnotation`, read from the tag object of the page's annotated tags only); a lightweight tag
  shows its commit's date.
- **Create / delete**: plain forms with the `_csrf` field, shown to those with `RepoHeader::can_write` on a repository
  that is not archived; the services (`code_write::create_branch`, `create_tag`, `delete_branch`, `delete_tag`)
  decide again (a reader gets 403, an anonymous visitor the sign-in redirect). A refused create re-renders the page
  with the form's values and the error under its field (`422`; the field `from` is the services' `start` / `target`).
  Delete asks on a page of its own (`GET .../delete?name=..`, so it works without script); the branch's form carries
  the tip that was shown as `expected`, and a branch that moved meanwhile answers `reference_changed` (a note,
  nothing deleted). The default branch has no delete link; posting it answers `default_branch`.
- No `ETag`: the lists change with every push.
- Tests: `cargo test -p cove-web --test code_branches` (groups, ahead/behind, search, annotated tags, create and
  delete with moved branch, permissions) and the budget `pages.branches` with 1,000 branches
  (`cargo test -p cove-test --test budgets_pages_history pages_branches`: first page, ten deeper pages, a search, the
  tags page).

## Blame view (E07.26)

`code_pages/blame.rs` serves `/{owner}/{repo}/blame/{kind}/{ref}/{path}` on `code::blame_file`.

- Rows are grouped by commit: a run of lines of one commit has one info cell (`rowspan`) with the short id,
  summary, author, age and a "blame before this change" link. Every row carries `data-commit` and `id="L<n>"`.
  The age bands (`age-1` to `age-6`: a week, a month, three months, a year, three years, older) are absolute.
- "Blame before this change" is `/{owner}/{repo}/blame/-/before/{sha}?path=&line=`: it redirects (303) to the
  blame at the first parent of `sha`, at the path and line the commit knew. A root commit has no link.
- Streaming: the first window (400 lines) is blamed before the response starts, so errors are real status
  codes. The rest of the page (up to 4,000 lines; `?from=` pages further) follows window by window in a
  hand-written `Stream` that owns the pending service call. When the client leaves, the body is dropped, the
  call's future with it, and the executor cancels the library work (`ExecutorStats.abandoned`). A window failing
  mid-stream appends a note and aborts the response. Highlighting is per window.
- Binary files, LFS pointers and files over 16 MiB get a note instead of a blame. `?w=1` ignores white space.
- Budget: `pages.blame` (`crates/cove-test/budgets.toml`). `Ctx::git_stats()` exposes the executor counters.

## Pull request pages (M23)

Services: `docs/dev/pulls.md`. Code: `code_pages/compare.rs` (the form), `pages/pull_*.rs` (the pages), templates in
`templates/pages/pulls/`, style `assets/css/pulls/pulls.css`.

### Opening a pull request (E11.22)

- **The form** is part of the compare view (`/{owner}/{repo}/compare/{base}...{head}`, three dots, first chunk): a
  signed-in viewer of a repository whose pull requests unit is on and that is not archived gets `#pull-form` between
  the commit list and the diff, filled from `pulls::suggest_pull_request` (one commit: its subject and message; several:
  the branch name and a list of subjects). It is not shown when the two names are no branches (tags, ids), with two
  dots, for anonymous viewers or when nothing is ahead. An open pull request of the pair replaces it with
  `#pull-existing`, a link. The page's `ETag` carries whether the form is there and the number of the open pull
  request, so an unchanged page is still a 304.
- **Posting** `POST /{owner}/{repo}/pulls/new` (`base`, `head`, `title`, `body`, `draft=1`) calls
  `pulls::create_pull_request` and answers 303 to `/{owner}/{repo}/pulls/{n}`. A refusal (empty title, a pair that
  has a pull request now, no commits) renders the compare page again with status 422, the typed texts and the reason
  under the field (`#pull-title-error`, `#pull-body-error`, `#pull-error`).
- **The banner** of recently pushed branches: the root page of a repository has `#recent-pushes` for signed-in
  viewers, a deferred fragment (`data-defer`, a `<noscript>` link without script) of
  `/{owner}/{repo}/-/recent-pushes`. The fragment lists `pulls::list_recent_branches`: the branches the viewer pushed
  in the last two hours (record: `branch_pushes`, migration 0078, written by the push hook for HTTP and SSH pushes
  and the writing services, deleted with the branch and after seven days) that are not the default branch, have no
  open pull request and are not in the default branch yet, each with the link to the compare view. The page itself
  stays cacheable (the banner is not part of its `ETag`).
- **Header**: the repository header has a "Pull requests" tab (`/{owner}/{repo}/pulls`) while the unit is on
  (`Repository::pull_requests_enabled`, not serialized).
- Tests: `cargo test -p cove-web --test pull_create`, `cargo test -p cove-core --lib tests::pulls_marks`.

### The pull request page (E11.23)

A pull request is an issue, so `/{owner}/{repo}/pulls/{n}` is the issue page (`pages/issue_page.rs`) with a
`PullPage` (`pages/pull_page.rs`): header with branches and the tabs conversation, commits
(`/pulls/{n}/commits`) and files changed (`/pulls/{n}/files`, the diff component on `get_pull_diff`). `/issues/{n}`
of a pull request answers `303` to `/pulls/{n}` and the other way round, keeping the query. Sidebar and comment
forms still post to `/issues/{n}/...` (the redirect chain keeps the fragment). Closing and reopening a pull request
goes through `close_pull_request`/`reopen_pull_request`.

The timeline shows pushes, force pushes, head deletion/restoration, base changes, merges, draft changes, review
requests and dismissals. Head changes show up live: `#pull-live` carries the URL of `/pulls/{n}/-/state` and the
tag of the state the page was built from; `js/pull.js` polls it every 20 seconds with `If-None-Match` and reveals
`#pull-changed` (a `data-swap` link to `#pull-main`) when the tag changes. Without script a `<noscript>` reload link
is shown. The endpoint reads the pull request only (no git work).

### The merge box (E11.24)

See the module documentation of `pages/pull_page.rs`: blockers (`.blocker[data-code]`) hide the forms, gates
(`.gate`) are advisory today. Extension points: M16 adds a gate `checks` in `merge_box`, M17 turns gates into
blockers from the branch protection rules. One form per allowed merge style (works without script), with
`expected_head`/`expected_base` so a push in between is refused. Conflicts of a merge or of an update-branch come
back as `#merge-notice` with the file list.

### Reviews on the files tab (E11.25)

`pages/pull_review.rs` (module documentation has the routes). The diff component got review hooks, all off
for pages that do not set them: `PageUrl::comment` makes every line number a "+" link to
`?cpath=..&side=..&line=..#review-form`; `FileView::after` is trusted HTML shown after a file's table (the
threads); `FileView::viewed` renders the viewed form (see below). Comments go to the viewer's pending review
(`mode=review`, which starts one when needed) or are published at once (`mode=single`); the panel finishes or
discards the pending review; threads have reply and resolve/reopen forms. A refused form re-renders the files
tab with status 422 and the comment text. The conversation shows submitted reviews and replies as cards with
their threads, and the sidebar the review decision, reviewers and open requests with a request form
(user names; teams stay a service/MCP feature). Lines of scoped diffs (commit, range) and the context expansion
fragments have no comment links.

### Review experience (E11.26)

Viewed marks are server-side (`pull_viewed_files`, migration 0077): one form per file, the mark stores the
file's blob id, so a file that changed shows `[data-viewed-stale]` and counts as not viewed. The script marks of
the plain diff component (local storage) stay for pages without server marks. The scope form
(`?scope=since-review|commit:<id>`, `?from=&to=`) chooses what the diff shows; "since my last review" needs a
submitted review of the viewer whose commit is not the head. j/k (next/previous file) come from `diff.js`.

### Pull request lists (E11.27)

`pages/pull_list.rs`: `/{owner}/{repo}/pulls` and `/pulls` ("your pull requests": created by me, assigned to me,
review requested from me; anonymous visitors are sent to sign in). Filters are the issue list's (text, labels,
milestone, author, assignee, sort) plus `state` (open, merged, closed, all), `draft` (yes/no) and `review`
(approved, changes_requested, required), all in the URL with open/finished counters. Rows show state, branches,
comment count; label chips are not shown because `ListedPullRequest` carries no label details (the filter
works). Budget `pages.pulls` (list 11 queries, files tab 23, conversation 47 in the CI profile).

## Administration (E14.11 to E14.13)

`pages/admin.rs` and `pages/admin_system.rs`, templates `pages/admin/`, navigation `partials/admin_nav.html`.
Every page is for administrators; the services decide, and a refusal is a `404` (the pages do not exist for
others; the older security log answers `403`). Handlers that parse a form check the administrator first so the
answer does not depend on the body.

| Path | What |
|---|---|
| `/-/admin` | dashboard: version, uptime, counts, storage, job counters |
| `/-/admin/users`, `/new`, `/{name}` | list and search (name prefix, cursor), create, edit, disable, enable, delete (account deletion with grace), batch (`action` + repeated `name`, delete needs `confirm=1`) |
| `/-/admin/orgs` | organizations with their owners (the owners team) |
| `/-/admin/repos`, `/{id}` | repositories with owner and size, size limit, delete, batch delete |
| `/-/admin/settings` | runtime instance settings (form) and the settings fixed at start, read only, with their source |
| `/-/admin/jobs` | the queue, retry of dead jobs, delete |
| `/-/admin/tasks` | scheduled tasks, "run now" |
| `/-/admin/logs`, `/-/admin/tool-calls` | recent log entries (in memory), the MCP tool-call trail |

The authorization matrix of these routes is `crates/cove-web/tests/admin.rs`: a table of every route with the
expected answers for anonymous visitors, users and administrators, and a test that fails when a route the
source declares is missing from the table. A repository's features page (`/{owner}/{repo}/settings/features`,
`pages/repo_settings.rs`) is for the repository's administrators.

## Profiles, organizations and repository settings (M24: E05.18 to E05.21)

All pages are thin adapters: they call the services of `cove-core` with the request's `Actor` and show what
those answer. Forms are plain `POST`s that redirect with `?saved=1`; a refused form is re-rendered with
status 422 and the texts of the service's error codes under the fields (`repo_header::FormErrors`).
Tests: `crates/cove-web/tests/profiles_orgs_settings.rs`.

| Path | Page | Services |
|---|---|---|
| `/{name}` | Profile of a user (avatar, biography, website, visible repositories) or, when the name is an organization, its profile | `users::get_user`, `get_profile`, `orgs::get_organization`, `discovery::search_repositories` |
| `/explore/repos`, `/explore/users`, `/explore/orgs` | Discovery with text filter, sort and cursor pages | `discovery::*` |
| `/org/new` | Create an organization | `orgs::create_organization` |
| `/org/{name}/members` | Members; owners remove, a member leaves or sets the visibility of the membership | `teams::list_organization_members`, `remove_organization_member`, `leave_organization`, `set_membership_visibility` |
| `/org/{name}/teams`, `/org/{name}/teams/{team}` | Teams, and a team with its members and repositories (owners change, add, remove, delete) | `teams::*` |
| `/org/{name}/settings` | Change and delete the organization (the name is typed to confirm) | `orgs::update_organization`, `delete_organization` |
| `/{owner}/{repo}/settings` | General: description, website, default branch | `repos::update_repository` |
| `/{owner}/{repo}/settings/features` | Units and merge styles (E05.22) | `repos::update_repository_features`, `pulls::set_merge_settings` |
| `/{owner}/{repo}/settings/collaborators` | Collaborators and roles | `collaborators::*` |
| `/{owner}/{repo}/settings/branches[/{id}]` | Protection rules of branches and tags (M17) | `protection::*` |
| `/{owner}/{repo}/settings/hooks[/{id}[/deliveries/{id}]]` | Webhooks, test delivery, deliveries with request and response, redelivery (M16). Secrets are never shown: an empty field keeps the stored one | `hooks::*` |
| `/{owner}/{repo}/settings/keys` | Deploy keys | `ssh_keys::*_deploy_key` |
| `/{owner}/{repo}/settings/danger` | Rename, visibility (a confirmation page names who gains or loses access), transfer (start, cancel), archive, delete (the full name is typed to confirm) | `repos::update_repository`, `preview_visibility_change`, `change_visibility`, `start_transfer`, `cancel_transfer`, `archive_repository`, `delete_repository` |
| `/{owner}/{repo}/fork`, `/{owner}/{repo}/forks` | Fork form (owner: the user or one of their organizations) and the list of forks; the repository header has the button, the link and "forked from" (M15) | `repos::fork_repository`, `list_forks`, `get_fork_info` |
| `/-/transfers` | Transfers waiting for the user: accept or decline | `repos::list_incoming_transfers`, `accept_transfer`, `decline_transfer` |
| `/?context={org}` | The dashboard switches between the user and the organizations they belong to; a banner links to the transfers | `orgs::list_organizations` (`mine`), `discovery::search_repositories` |

`/{name}` matches every one-segment path, so its route lives in its own router behind a gate
(`reads_only` in `lib.rs`): reads reach the profile, every other method gets the 404 of the fallback, so a
`POST` to a switched-off `/mcp` still fails with 404 and not with a CSRF error. The repository settings
pages share `layout/repo_settings.html` (header and section list); a settings page needs `repo`, `section`,
`saved` and `errors` in its struct.

Not covered: webhooks of organizations and of the whole instance (the services exist, `hooks::HookTarget`),
the repositories a team has by an `includes_all_repositories` flag are shown as that flag only, and team,
member and rule lists show the first page of 50 to 100 entries.

## Command palette and keyboard shortcuts (E08.6)

`assets/js/palette.js` (loaded by `cove.js`) drives two native `<dialog>`s that the app layout renders
(`#palette`, `#shortcuts`, texts in the `[palette]` catalogue section):

- **Palette** (Ctrl+K or Cmd+K): the fixed actions (search, dashboard, issues, pull requests, notifications,
  new repository, settings, theme toggle, shortcut list) filtered as you type, plus the answer of
  `GET /-/palette?q=&repo=` (`pages/palette.rs`): repositories, issues, pull requests, users and
  organizations through `search::overview`, and for the repository on the page (`#repo-header[data-repo]`)
  its files (`code::find_files`, fuzzy) and branches. The endpoint only calls services, so it shows what
  the viewer may read. The input is a combobox over a listbox (`aria-activedescendant`); Up/Down choose,
  Enter opens, Esc closes. The theme toggle sets `data-theme` and keeps the choice in `localStorage`
  (`cove-theme`), on this browser only; the account setting stays the server default.
- **Shortcuts** (not while typing, not with modifiers): `/` focuses the search field, `?` lists them,
  `g` then `d`/`i`/`p`/`n` goes to dashboard, issues, pull requests, notifications.

Tests: `crates/cove-web/tests/search.rs` (endpoint and layout), `e2e/tests/smoke2-palette.spec.js` (palette
and three shortcuts in Chromium).

## Package pages (E23.1)

`/{owner}/-/packages` lists the packages of a user or organization (cursor paged);
`/{owner}/-/packages/{type}/{name}` redirects to the newest version and
`/{owner}/-/packages/{type}/{name}/{version}` shows its files, the install instructions and the linked
repository. Read only; the service decides what is visible (unseen owners answer 404). Code: `pages/packages.rs`.
