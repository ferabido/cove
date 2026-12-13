// @ts-check
const { test, expect } = require("@playwright/test");

const token = process.env.E2E_SETUP_TOKEN ?? "";
const admin = { name: "admin", email: "admin@example.org", password: "correct horse battery staple 42" };

test.describe.configure({ mode: "serial" });

test("setup creates the administrator and signs in", async ({ page }) => {
  expect(token, "E2E_SETUP_TOKEN is set by scripts/e2e.sh").not.toEqual("");
  await page.goto("/-/setup");
  await expect(page.getByRole("heading", { name: "Set up rgit-cove" })).toBeVisible();
  await page.getByLabel("Setup token").fill(token);
  await page.getByLabel("User name").fill(admin.name);
  await page.getByLabel("E-mail address").fill(admin.email);
  await page.locator("#password").fill(admin.password);
  await page.locator("#password_confirm").fill(admin.password);
  await page.getByRole("button", { name: /Create administrator/ }).click();
  // Signed in: the user menu is there and the dashboard lists repositories.
  await expect(page.getByRole("heading", { name: "Repositories", exact: true })).toBeVisible();
  await expect(page.locator("#sign-out")).toHaveCount(1);
});

test("the setup page is gone once an administrator exists", async ({ page }) => {
  await page.goto("/-/setup");
  await expect(page.locator("#setup-done")).toBeVisible();
});

test("sign in, create a repository, sign out", async ({ page }) => {
  await page.goto("/user/login");
  await page.getByLabel("User name or e-mail address").fill(admin.name);
  await page.getByLabel("Password").fill(admin.password);
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("heading", { name: "Repositories", exact: true })).toBeVisible();

  await page.getByRole("link", { name: "New repository" }).first().click();
  await expect(page.getByRole("heading", { name: "New repository" })).toBeVisible();
  await page.getByLabel("Repository name").fill("smoke");
  await page.getByLabel("Description").fill("created by the e2e suite");
  await page.getByRole("button", { name: "Create repository" }).click();

  // Back on the dashboard with the notice and the repository in the list.
  await expect(page.locator("#created")).toContainText("smoke");
  await expect(page.getByRole("link", { name: `${admin.name}/smoke` })).toBeVisible();

  // Sign out through the user menu.
  await page.locator("summary[aria-label='User menu']").click();
  await page.getByRole("button", { name: "Sign out" }).click();
  await expect(page.locator("#sign-in")).toBeVisible();
});

test("a wrong password is refused", async ({ page }) => {
  await page.goto("/user/login");
  await page.getByLabel("User name or e-mail address").fill(admin.name);
  await page.getByLabel("Password").fill("not the password at all");
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.locator("#sign-in-error")).toBeVisible();
});

test.describe("German locale", () => {
  test.use({ locale: "de-DE", extraHTTPHeaders: { "Accept-Language": "de" } });

  test("the sign-in page and the dashboard are German", async ({ page }) => {
    await page.goto("/user/login");
    await expect(page.getByRole("heading", { name: "Anmelden" })).toBeVisible();
    await page.getByLabel("Benutzername oder E-Mail-Adresse").fill(admin.name);
    await page.getByLabel("Passwort").fill(admin.password);
    await page.getByRole("button", { name: "Anmelden" }).click();
    await expect(page.getByRole("heading", { name: "Repositories", exact: true })).toBeVisible();
    await expect(page.getByRole("link", { name: "Neues Repository" }).first()).toBeVisible();
  });
});
