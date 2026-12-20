// @ts-check
const { test, expect } = require("@playwright/test");

const token = process.env.E2E_SETUP_TOKEN ?? "";
const admin = { name: "admin", email: "admin@example.org", password: "correct horse battery staple 42" };

test.describe.configure({ mode: "serial" });

test("setup creates the administrator and signs in", async ({ page }) => {
  expect(token, "E2E_SETUP_TOKEN is set by scripts/e2e.sh").not.toEqual("");
  await page.goto("/-/setup");
  await expect(page.getByRole("heading", { name: "Set up ferabido-cove" })).toBeVisible();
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

test("create a label, open an issue with it, see it in the list filtered by that label", async ({ page }) => {
  await page.goto("/user/login");
  await page.getByLabel("User name or e-mail address").fill(admin.name);
  await page.getByLabel("Password").fill(admin.password);
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("heading", { name: "Repositories", exact: true })).toBeVisible();

  // The label, from the labels page.
  await page.goto(`/${admin.name}/smoke/labels`);
  await page.locator("#new-label-form input[name=name]").fill("bug");
  await page.getByRole("button", { name: "Create label" }).click();
  await expect(page.locator("#done")).toBeVisible();
  await expect(page.locator("#label-list a.label-chip", { hasText: "bug" })).toBeVisible();

  // An issue with the label, from the new issue form.
  await page.goto(`/${admin.name}/smoke/issues/new`);
  await page.getByLabel("Title").fill("Something is broken");
  await page.locator("#new-issue-labels").getByText("bug").click();
  await page.getByRole("button", { name: "Create issue" }).click();
  await page.waitForURL(/\/issues\/1$/);
  await expect(page).toHaveTitle(/Something is broken \(#1\)/);
  await expect(page.locator("#issue-heading")).toHaveText("Something is broken");

  // A comment with a preview, then closing the issue (the editor needs its module: toolbar and preview tab).
  const editor = page.locator("#comment-form .editor");
  await expect(editor.locator(".editor-controls")).toBeVisible();
  await editor.locator("textarea").fill("It **really** is, see #1");
  await editor.getByRole("tab", { name: "Preview" }).click();
  await expect(editor.locator(".editor-preview strong")).toHaveText("really");
  await expect(editor.locator(".editor-preview a.issue-ref")).toBeVisible();
  await editor.getByRole("tab", { name: "Write" }).click();
  await page.locator("#comment-submit").click();
  await expect(page.locator("#timeline article.comment .markdown strong")).toHaveText("really");
  await page.locator("#close-issue").click();
  await expect(page.locator("#issue-state")).toContainText("Closed");
  await expect(page.locator("#timeline")).toContainText("closed this as completed");
  await page.locator("#reopen-issue").click();
  await expect(page.locator("#issue-state")).toContainText("Open");

  // Unfiltered and filtered by the label, as in the URL.
  await page.goto(`/${admin.name}/smoke/issues`);
  await expect(page.getByRole("link", { name: "Something is broken" })).toBeVisible();
  await page.goto(`/${admin.name}/smoke/issues?label=bug`);
  await expect(page.locator("#issue-list .label-chip", { hasText: "bug" })).toBeVisible();
  await expect(page.locator("#tab-open .count")).toHaveText("1");
  await page.goto(`/${admin.name}/smoke/issues?label=other`);
  await expect(page.locator("#empty")).toBeVisible();

  // Your issues: the issue is neither assigned to nor mentions the administrator, but they created it.
  await page.goto("/issues?tab=created");
  await expect(page.getByRole("link", { name: /Something is broken/ })).toBeVisible();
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
