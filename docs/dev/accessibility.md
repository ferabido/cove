# Accessibility (E08.8)

Target: WCAG 2.2 level AA for the whole web interface.

## What is checked automatically

`e2e/tests/smoke3-accessibility.spec.js` (part of `scripts/e2e.sh`, a real browser) runs axe-core (rule sets
`wcag2a`, `wcag2aa`, `wcag21a`, `wcag21aa`, `wcag22aa`) on the core pages signed out and signed in (dashboard,
issues, notifications, activity, settings, repository, issue, labels, milestones, pulls, branches,
insights, administration) and fails on any violation. Besides axe it checks what axe cannot judge:

- one `main` landmark, a heading level one, a language and a title on every page;
- the first Tab stop is the skip link and it moves focus to the content (`main` has `tabindex="-1"`);
- every control reached by Tab on the new-issue form shows a focus indicator;
- the user menu opens and closes by keyboard;
- with `prefers-reduced-motion: reduce` nothing animates or transitions;
- text enlarged to 200 percent does not make the page scroll sideways (WCAG 1.4.4, 1.4.10).

axe checks colour contrast in both the light and the dark theme through the design tokens; the pages
use the tokens only.

## Fixed in this audit

- Links inside running text were told apart by colour alone (WCAG 1.4.1); they are underlined now.
- The toolbar buttons of the editor were 22 px wide (WCAG 2.5.8 asks for 24 px); they are 28 px.
- The skip link led to a `main` that could not take focus, so the next Tab began at the top again.

## Manual pass with a screen reader (open)

A manual pass with a screen reader has **not** been done: the audit ran in an environment without one, and
the automatic checks above do not replace it. It is part of the [release checklist](../release/checklist.md)
and must be done by a person before 1.0 with Orca and Firefox, NVDA and Firefox on Windows, and VoiceOver
and Safari on macOS, on these pages: sign-in, dashboard, a repository, an issue with comments, the
new-issue form, a pull request with a diff. For each, note: does the landmark and heading outline give a
usable overview, does every control announce name, role and state, are errors and status changes announced.
Record the result in this file.

## Rules for new pages

Use the components of the design system (they carry the roles and states); every control has a visible
label or an `aria-label`; icons beside text are `aria-hidden`; a status change is announced by the
`role="status"` region; never convey meaning by colour alone; keep targets at least 24 by 24 CSS pixels.
