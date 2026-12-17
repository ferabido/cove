# Responsive layout (E08.9)

The web interface is designed for a phone first (360 px), then a tablet (768 px) and a desktop (1280 px
and wider).

## What is checked automatically

`e2e/tests/smoke3-responsive.spec.js` opens ten core pages (sign-in, dashboard, repository, issue list,
issue, new issue, pull requests, labels, security settings, administration users) at the three widths
and fails when

- the page scrolls sideways (wide tables, diffs and code scroll inside their own box instead);
- an element is wider than the page outside such a box;
- a control is smaller than 24 by 24 CSS pixels (touch devices are emulated at 360 px).

Every page and width writes a full-page screenshot to `e2e/test-results/screenshots/<width>/<page>.png`.
With `E2E_VISUAL=1` the screenshots are also compared with baselines (`--update-snapshots` makes them);
baselines depend on the fonts of the machine, so they are not stored in the repository.

## Layout rules

- Pages hold no fixed widths; wide content (diffs, file tables, code) scrolls inside its own box.
- Controls keep a height of 28 px or more and are never narrower than 24 px.
- The style sheets use logical properties, so right-to-left languages mirror (see
  [translations.md](translations.md)).
- Screenshots at three widths are produced by every run of the suite; review them when changing layout.
