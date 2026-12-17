// @ts-check
// E08.9: responsive and mobile polish. Runs after smoke.spec.js. Every core page is opened at three widths
// (a phone at 360 px, a tablet at 768 px, a desktop at 1280 px): the page must not scroll sideways (wide
// tables, diffs and code scroll inside their own box), controls must be big enough to hit with a finger,
// and a screenshot of every page and width is written to test-results/screenshots/<width>/. With
// E2E_VISUAL=1 the screenshots are also compared with the baselines in tests/__screenshots__ (made by the
// same command with --update-snapshots; baselines depend on the fonts of the machine, so they are not part of
// the repository).
const { test, expect } = require("@playwright/test");
const fs = require("fs");
const path = require("path");

const admin = { name: "admin", password: "correct horse battery staple 42" };
const repo = `/${admin.name}/smoke`;
const WIDTHS = [
  { name: "phone", width: 360, height: 740 },
  { name: "tablet", width: 768, height: 1024 },
  { name: "desktop", width: 1280, height: 800 },
];
const PAGES = [
  ["sign-in", "/user/login", false],
  ["dashboard", "/", true],
  ["repository", repo, true],
  ["issues", `${repo}/issues`, true],
  ["issue", `${repo}/issues/1`, true],
  ["new-issue", `${repo}/issues/new`, true],
  ["pulls", `${repo}/pulls`, true],
  ["labels", `${repo}/labels`, true],
  ["settings-security", "/user/settings/security", true],
  ["admin-users", "/-/admin/users", true],
];
/** The smallest side of a target (WCAG 2.2 criterion 2.5.8, level AA, asks for 24 CSS px). */
const MIN_TARGET = 24;

async function signIn(page) {
  await page.goto("/user/login");
  await page.getByLabel("User name or e-mail address").fill(admin.name);
  await page.getByLabel("Password").fill(admin.password);
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("heading", { name: "Repositories", exact: true })).toBeVisible();
}

for (const size of WIDTHS) {
  test.describe(`${size.name} (${size.width}px)`, () => {
    test.use({ viewport: { width: size.width, height: size.height }, hasTouch: size.width < 768 });
    test.describe.configure({ mode: "serial" });

    for (const [name, url, auth] of PAGES) {
      test(`${name}`, async ({ page }) => {
        if (auth) await signIn(page);
        await page.goto(url);
        await expect(page.locator("main, [role=main]").first()).toBeVisible();

        // No sideways scroll of the page.
        const overflow = await page.evaluate(() => {
          const doc = document.documentElement;
          const wide = [];
          for (const el of document.querySelectorAll("body *")) {
            const r = el.getBoundingClientRect();
            if (el.closest("details:not([open]):not(.menu-open)") && !el.matches("summary") && el.closest("details:not([open])").querySelector("summary") !== el) {
              if (el.closest("details:not([open])") !== null && !el.closest("summary")) continue;
            }
            if (r.width > 0 && r.right > window.innerWidth + 1) {
              // Inside a scroll container the box may be wider than the page.
              let p = el.parentElement;
              let clipped = false;
              while (p && p !== document.body) {
                const o = getComputedStyle(p).overflowX;
                if (o === "auto" || o === "scroll" || o === "hidden" || o === "clip") {
                  clipped = true;
                  break;
                }
                p = p.parentElement;
              }
              if (!clipped) wide.push(el.tagName + "." + String(el.className).slice(0, 30) + "#" + el.id);
            }
          }
          return { extra: doc.scrollWidth - window.innerWidth, wide: wide.slice(0, 5) };
        });
        expect(overflow.extra, `page scrolls sideways by ${overflow.extra}px; wide: ${overflow.wide}`).toBeLessThanOrEqual(1);
        expect(overflow.wide, "elements wider than the page outside a scroll box").toEqual([]);

        // Targets: every visible control that is not a link inside running text.
        const small = await page.evaluate((min) => {
          const out = [];
          const sel = "button, input:not([type=hidden]):not([type=checkbox]):not([type=radio]), select, textarea, summary, [role=button], [role=tab], nav a, header a, .tab, .btn, .button";
          for (const el of document.querySelectorAll(sel)) {
            const r = el.getBoundingClientRect();
            const s = getComputedStyle(el);
            if (r.width === 0 || r.height === 0 || s.visibility === "hidden" || s.display === "none") continue;
            if (el.closest("[hidden], [aria-hidden=true]")) continue;
            if (r.width < min || r.height < min) {
              out.push(`${el.tagName}.${String(el.className).slice(0, 25)} "${(el.textContent || el.getAttribute("aria-label") || "").trim().slice(0, 20)}" ${Math.round(r.width)}x${Math.round(r.height)}`);
            }
          }
          return out.slice(0, 8);
        }, MIN_TARGET);
        expect(small, `controls smaller than ${MIN_TARGET}px`).toEqual([]);

        const dir = path.join("test-results", "screenshots", String(size.width));
        fs.mkdirSync(dir, { recursive: true });
        await page.screenshot({ path: path.join(dir, `${name}.png`), fullPage: true });
        if (process.env.E2E_VISUAL === "1") {
          await expect(page).toHaveScreenshot(`${name}-${size.width}.png`, { fullPage: true, maxDiffPixelRatio: 0.02 });
        }
      });
    }
  });
}
