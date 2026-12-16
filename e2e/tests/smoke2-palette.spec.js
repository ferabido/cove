// @ts-check
// E08.6: the command palette and the keyboard shortcuts in a real browser. Runs after smoke.spec.js (the
// administrator and the repository `smoke` exist) and before two-factor.spec.js.
const { test, expect } = require("@playwright/test");

const admin = { name: "admin", password: "correct horse battery staple 42" };
const repo = `/${admin.name}/smoke`;

test.describe.configure({ mode: "serial" });

async function signIn(page) {
  await page.goto("/user/login");
  await page.getByLabel("User name or e-mail address").fill(admin.name);
  await page.getByLabel("Password").fill(admin.password);
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("heading", { name: "Repositories", exact: true })).toBeVisible();
}

test("Ctrl+K opens the palette, finds a repository and opens it with Enter", async ({ page }) => {
  await signIn(page);
  await page.keyboard.press("Control+k");
  const dialog = page.locator("#palette");
  await expect(dialog).toBeVisible();
  await expect(page.locator("#palette-input")).toBeFocused();
  // The fixed actions are there at once, and the list is a listbox the input controls.
  await expect(dialog.getByRole("option", { name: /Dashboard/ })).toBeVisible();
  await expect(page.locator("#palette-input")).toHaveAttribute("role", "combobox");

  await page.locator("#palette-input").fill("smoke");
  await expect(dialog.locator(".palette-item", { hasText: `${admin.name}/smoke` }).first()).toBeVisible();
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(new RegExp(`${repo}$`));
});

test("inside a repository the palette asks for its files and Esc closes it", async ({ page }) => {
  await signIn(page);
  await page.goto(repo);
  await page.keyboard.press("Control+k");
  // The repository of the suite is empty: the request names the repository and the answer has the repository.
  const asked = page.waitForRequest((r) => r.url().includes("/-/palette?") && r.url().includes(`repo=${encodeURIComponent("admin/smoke")}`));
  await page.locator("#palette-input").fill("smoke");
  await asked;
  await expect(page.locator("#palette .palette-item", { hasText: `${admin.name}/smoke` }).first()).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.locator("#palette")).toBeHidden();
});

test("the shortcuts: / focuses the search, ? lists them, g then d goes to the dashboard", async ({ page }) => {
  await signIn(page);
  await page.goto(repo);
  await page.keyboard.press("/");
  await expect(page.locator("#header-search")).toBeFocused();
  await page.keyboard.press("Escape");
  await page.locator("body").click({ position: { x: 5, y: 300 } });

  await page.keyboard.press("?");
  await expect(page.locator("#shortcuts")).toBeVisible();
  await expect(page.locator("#shortcuts")).toContainText("Open the command palette");
  await page.keyboard.press("Escape");
  await expect(page.locator("#shortcuts")).toBeHidden();

  await page.keyboard.press("g");
  await page.keyboard.press("d");
  await expect(page).toHaveURL(/\/$/);
  await expect(page.getByRole("heading", { name: "Repositories", exact: true })).toBeVisible();
});
