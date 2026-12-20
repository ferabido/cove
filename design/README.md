# ferabido-cove design handoff

Source of the ferabido-cove redesign canvas. Use it as a reference when porting the UI into the askama templates.

- `cove.css` is the binding source: design tokens (dark default, light under `.light`) and all component classes. Take it over 1:1. In the app, put the dark tokens on `:root` and the light ones in `@media (prefers-color-scheme: light)`; the `.light` class only exists so both themes can be shown side by side. The phone breakpoint is written as a container query on `.cove`; a plain `@media (max-width: 720px)` works the same in the app.
- `*.dc.html` are the views. They are templates for the design canvas, not standalone pages: `<dc-import name="X">` includes `X.dc.html`, `{{name}}` are placeholders filled by the small script at the end of each file, `<sc-for>` / `<sc-if>` are loop and condition. Read the markup between `<x-dc>` and `</x-dc>`; ignore `support.js` and the script block. Do not copy the files, transfer each view into its askama template.

Views: Foundations (tokens, logo), Components, Topbar, RepoHead, Main (repo home), Code, Dashboard, IssueList, Issue, Pull, Actions, Settings, SignIn, NotFound, Palette. RepoLight, RepoMobile and IssueMobile only wrap another view.

Suggested order: Topbar + RepoHead, then IssueList, then the rest.
