// @ts-check
// E08.7: instant navigation in a real browser. Runs after smoke.spec.js (the administrator and the repository
// `smoke` exist). A click on a link inside <main> must not load the document again (a marker set on `window`
// survives), the address and the history must follow, back must restore the scroll position, a hover or touch
// must prefetch, and the whole step must stay within an interaction budget.
const { test, expect } = require("@playwright/test");

const admin = { name: "admin", password: "correct horse battery staple 42" };
const repo = `/${admin.name}/smoke`;
/** The budget for click to new content on a local server; generous for a shared CI machine. */
const BUDGET_MS = 1500;

test.describe.configure({ mode: "serial" });

async function signIn(page) {
  await page.goto("/user/login");
  await page.getByLabel("User name or e-mail address").fill(admin.name);
  await page.getByLabel("Password").fill(admin.password);
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("heading", { name: "Repositories", exact: true })).toBeVisible();
}

test("links inside the page swap it in place, with history and scroll restored", async ({ page }) => {
  await signIn(page);
  await page.goto(repo);
  await page.evaluate(() => {
    window.__marker = "same document";
  });

  const started = Date.now();
  await page.locator("#main a.tab", { hasText: "Milestones" }).first().click();
  await expect(page).toHaveURL(new RegExp(`${repo}/milestones`));
  await expect(page.locator("#main")).toContainText("Milestones");
  expect(Date.now() - started, "click to new content").toBeLessThan(BUDGET_MS);
  expect(await page.evaluate(() => window.__marker)).toBe("same document");
  await expect(page).toHaveTitle(/Milestones/);

  // On to the labels, scrolled down a little first (the body is made tall enough to scroll).
  await page.evaluate(() => {
    document.body.style.minHeight = "4000px";
    window.scrollTo(0, 120);
  });
  // dispatchEvent: a real click would scroll the link into view first.
  await page.locator("#main a.tab", { hasText: "Labels" }).first().dispatchEvent("click");
  await expect(page).toHaveURL(new RegExp(`${repo}/labels`));
  await expect(page.locator("#new-label-form")).toBeVisible();
  expect(await page.evaluate(() => window.__marker)).toBe("same document");
  expect(await page.evaluate(() => Math.round(window.scrollY))).toBe(0);

  // Back to the milestones with the scroll position of before, then to the code page and forward again.
  await page.goBack();
  await expect(page).toHaveURL(new RegExp(`${repo}/milestones`));
  await expect.poll(() => page.evaluate(() => Math.round(window.scrollY))).toBe(120);
  await page.goBack();
  await expect(page).toHaveURL(new RegExp(`${repo}$`));
  await page.goForward();
  await page.goForward();
  await expect(page).toHaveURL(new RegExp(`${repo}/labels`));
  expect(await page.evaluate(() => window.__marker)).toBe("same document");
});

test("a hover prefetches the link and a modified click is left to the browser", async ({ page, context }) => {
  await signIn(page);
  await page.goto(repo);
  const tab = page.locator("#main a.tab", { hasText: "Milestones" }).first();
  await tab.hover();
  await expect(page.locator("head link[rel=prefetch][href$='/milestones']")).toHaveCount(1);

  // Ctrl+click opens a tab (no in-place swap of this page).
  const opened = context.waitForEvent("page");
  await tab.click({ modifiers: ["Control"] });
  await (await opened).close();
  await expect(page).toHaveURL(new RegExp(`${repo}$`));
});
