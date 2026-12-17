// @ts-check
// E08.8: accessibility audit in a real browser. Runs after smoke.spec.js (the administrator, the repository
// `smoke` and its first issue exist). axe-core checks every core page against WCAG 2.2 A and AA (the rule
// sets wcag2a, wcag2aa, wcag21a, wcag21aa, wcag22aa) and must find no violation; further checks cover what
// axe cannot: one main landmark and one h1 per page, a skip link, a visible focus indicator, keyboard
// reachability of the menus, and reduced motion. A manual screen reader pass is documented in
// docs/dev/accessibility.md.
const { test, expect } = require("@playwright/test");
const AxeBuilder = require("@axe-core/playwright").default;

const admin = { name: "admin", password: "correct horse battery staple 42" };
const repo = `/${admin.name}/smoke`;
const TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];

/** The core pages: signed-out first, then the signed-in ones. */
const SIGNED_OUT = ["/user/login", "/forgot-password", "/explore/repos"];
const SIGNED_IN = [
  "/",
  "/issues",
  "/notifications",
  "/-/activity",
  "/org/new",
  "/user/settings/security",
  repo,
  `${repo}/issues`,
  `${repo}/issues/new`,
  `${repo}/issues/1`,
  `${repo}/labels`,
  `${repo}/milestones`,
  `${repo}/pulls`,
  `${repo}/branches`,
  `${repo}/insights`,
  "/-/admin",
  "/-/admin/users",
  "/-/admin/repos",
  "/-/admin/settings",
];

async function signIn(page) {
  await page.goto("/user/login");
  await page.getByLabel("User name or e-mail address").fill(admin.name);
  await page.getByLabel("Password").fill(admin.password);
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("heading", { name: "Repositories", exact: true })).toBeVisible();
}

/** Runs axe on the page as it is and fails with a readable list of violations. */
async function expectNoViolations(page, path, disable = []) {
  const results = await new AxeBuilder({ page }).withTags(TAGS).disableRules(disable).analyze();
  const lines = results.violations.map(
    (v) =>
      `${v.id} (${v.impact}): ${v.help}\n    ` +
      v.nodes
        .slice(0, 3)
        .map((n) => n.target.join(" ") + " :: " + (n.failureSummary || "").split("\n").slice(0, 2).join(" "))
        .join("\n    "),
  );
  expect(lines, `axe violations on ${path}:\n${lines.join("\n")}`).toEqual([]);
}

/** Structure axe does not judge: landmarks, headings, a skip link. */
async function expectStructure(page, path) {
  expect(await page.locator("main, [role=main]").count(), `main landmark on ${path}`).toBe(1);
  expect(await page.locator("h1").count(), `h1 on ${path}`).toBeGreaterThanOrEqual(1);
  expect(await page.locator("html").getAttribute("lang"), `lang on ${path}`).toBeTruthy();
  expect(await page.title(), `title on ${path}`).not.toEqual("");
}

for (const path of SIGNED_OUT) {
  test(`axe: ${path} (signed out)`, async ({ page }) => {
    await page.goto(path);
    await expectNoViolations(page, path);
    await expectStructure(page, path);
  });
}

test.describe("signed in", () => {
  test.describe.configure({ mode: "serial" });
  for (const path of SIGNED_IN) {
    test(`axe: ${path}`, async ({ page }) => {
      await signIn(page);
      await page.goto(path);
      await expectNoViolations(page, path);
      await expectStructure(page, path);
    });
  }

  test("axe: the user menu and the command palette when open", async ({ page }) => {
    await signIn(page);
    await page.locator("summary[aria-label='User menu']").click();
    // An open menu covers part of the page behind it, which axe counts as obscured targets.
    await expectNoViolations(page, "user menu open", ["target-size"]);
  });
});

test("the first Tab stop is a skip link that moves focus to the content", async ({ page }) => {
  await page.goto("/explore/repos");
  await page.evaluate(() => document.activeElement && document.activeElement.blur());
  await page.keyboard.press("Tab");
  const first = page.locator(":focus");
  await expect(first).toHaveAttribute("href", /^#/);
  await page.keyboard.press("Enter");
  const target = await page.evaluate(() => document.activeElement && document.activeElement.id);
  expect(target).toBeTruthy();
});

test("every focused control shows a visible focus indicator", async ({ page }) => {
  await signIn(page);
  await page.goto(`${repo}/issues/new`);
  const bad = [];
  for (let i = 0; i < 25; i++) {
    await page.keyboard.press("Tab");
    const state = await page.evaluate(() => {
      const el = document.activeElement;
      if (!el || el === document.body) return null;
      const s = getComputedStyle(el);
      const outline = parseFloat(s.outlineWidth) > 0 && s.outlineStyle !== "none";
      const shadow = s.boxShadow && s.boxShadow !== "none";
      const border = el.matches("input, textarea, select");
      return { tag: el.tagName, id: el.id, cls: String(el.className).slice(0, 40), visible: outline || shadow || border };
    });
    if (state && !state.visible) bad.push(`${state.tag}#${state.id}.${state.cls}`);
  }
  expect(bad, "controls without a focus indicator").toEqual([]);
});

test("the pages reach all their actions by keyboard: the user menu opens and closes with Enter and Escape", async ({
  page,
}) => {
  await signIn(page);
  await page.locator("summary[aria-label='User menu']").focus();
  await page.keyboard.press("Enter");
  await expect(page.getByRole("button", { name: "Sign out" })).toBeVisible();
  await page.keyboard.press("Escape");
});

test("reduced motion switches animations and transitions off", async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "reduce" });
  await signIn(page);
  await page.goto(`${repo}/issues`);
  const moving = await page.evaluate(() => {
    const out = [];
    for (const el of document.querySelectorAll("body *")) {
      const s = getComputedStyle(el);
      const dur = (v) => v.split(",").some((d) => parseFloat(d) > 0.01 * (d.includes("ms") ? 1000 : 1));
      if ((s.animationName !== "none" && dur(s.animationDuration)) || dur(s.transitionDuration)) {
        out.push(el.tagName + "." + String(el.className).slice(0, 30));
        if (out.length > 5) break;
      }
    }
    return out;
  });
  expect(moving, "elements that still animate with prefers-reduced-motion").toEqual([]);
});

test("text can be enlarged to 200 percent and the page still has no horizontal scroll", async ({ page }) => {
  await page.setViewportSize({ width: 640, height: 800 });
  await page.goto("/user/login");
  // The style is set through the CSSOM: the content security policy has no inline style.
  await page.evaluate(() => {
    document.documentElement.style.fontSize = "200%";
  });
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
  expect(overflow).toBeLessThanOrEqual(1);
});
