// @ts-check
// E21.3: project boards in a real browser: drag with the pointer, move with the keyboard alone, and a stale
// move that reconciles with the server. Runs after smoke.spec.js (alphabetical order, one shared instance:
// the administrator and the repository `smoke` with its issue #1 exist) and before two-factor.spec.js, which
// changes how the administrator signs in.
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

const column = (page, index) => page.locator(".board-col[data-column]").nth(index);
const cardsIn = (page, index) => column(page, index).locator(".board-card");
const moved = (page) => page.waitForResponse((r) => /\/cards\/\d+\/move$/.test(r.url()) && r.request().method() === "POST");

/** Drags the card with `title` into the column `index` with real pointer events. */
async function drag(page, title, index) {
  const card = page.locator(".board-card", { hasText: title });
  const from = await card.boundingBox();
  const to = await column(page, index).locator(".board-cards").boundingBox();
  await page.mouse.move(from.x + from.width / 2, from.y + from.height - 4);
  await page.mouse.down();
  await page.mouse.move(from.x + from.width / 2 + 10, from.y + from.height / 2, { steps: 3 });
  await page.mouse.move(to.x + to.width / 2, to.y + 10, { steps: 10 });
}

let board = "";

test("create issues, a project and put the issues on it with the quick add", async ({ page }) => {
  await signIn(page);
  for (const title of ["Card B", "Card C"]) {
    await page.goto(`${repo}/issues/new`);
    await page.getByLabel("Title").fill(title);
    await page.getByRole("button", { name: "Create issue" }).click();
    await page.waitForURL(/\/issues\/\d+$/);
  }
  await page.goto(`${repo}/projects/new`);
  await page.getByLabel("Title").fill("Release");
  await page.getByRole("button", { name: "Create project" }).click();
  await expect(page.locator("#board-notice")).toContainText("created");
  board = new URL(page.url()).pathname;
  await expect(page.locator(".board-col-head h3")).toHaveText(["To Do", "In Progress", "Done"]);
  for (const number of [1, 2, 3]) {
    await column(page, 0).locator(".board-quick input[name=issue]").fill(`#${number}`);
    await column(page, 0).getByRole("button", { name: "Add" }).click();
    await expect(cardsIn(page, 0)).toHaveCount(number);
  }
  // The issue page links the board.
  await page.goto(`${repo}/issues/1`);
  await page.locator("#issue-projects a").click();
  await expect(page.locator("#board-columns")).toBeVisible();
});

test("drag a card with the pointer into another column", async ({ page }) => {
  await signIn(page);
  await page.goto(board);
  await expect(cardsIn(page, 0)).toHaveCount(3);
  await drag(page, "Something is broken", 1);
  const answer = moved(page);
  await page.mouse.up();
  expect((await answer).status()).toBe(200);
  await expect(cardsIn(page, 1)).toHaveText([/Something is broken/]);
  await expect(cardsIn(page, 0)).toHaveCount(2);
  // The server has it.
  await page.reload();
  await expect(cardsIn(page, 1)).toHaveText([/Something is broken/]);
});

test("move a card with the keyboard alone", async ({ page }) => {
  await signIn(page);
  await page.goto(board);
  const card = page.locator(".board-card", { hasText: "Card B" });
  await card.focus();
  // Escape puts it back.
  await page.keyboard.press("Space");
  await expect(page.locator("#board-live")).toContainText("Picked up");
  await page.keyboard.press("ArrowRight");
  await expect(cardsIn(page, 1)).toHaveCount(2);
  await page.keyboard.press("Escape");
  await expect(cardsIn(page, 1)).toHaveCount(1);
  await expect(page.locator("#board-live")).toContainText("cancelled");
  // Pick up, right, down, drop.
  await expect(card).toBeFocused();
  await page.keyboard.press("Enter");
  await page.keyboard.press("ArrowRight");
  await page.keyboard.press("ArrowDown");
  const answer = moved(page);
  await page.keyboard.press("Space");
  expect((await answer).status()).toBe(200);
  await expect(page.locator("#board-live")).toContainText("Dropped #2 Card B");
  await expect(cardsIn(page, 1)).toHaveText([/Something is broken/, /Card B/]);
  await page.reload();
  await expect(cardsIn(page, 1)).toHaveText([/Something is broken/, /Card B/]);
  // Arrow keys alone move the focus between cards.
  await page.locator(".board-card", { hasText: "Card C" }).focus();
  await page.keyboard.press("ArrowRight");
  await expect(page.locator(".board-card", { hasText: "Something is broken" })).toBeFocused();
});

test("a stale move reconciles with the server", async ({ page }) => {
  await signIn(page);
  await page.goto(board);
  await expect(cardsIn(page, 0)).toHaveCount(1);
  // Somebody else changes the board: a new column.
  const token = await page.locator("meta[name=csrf-token]").getAttribute("content");
  const added = await page.request.post(`${board}/columns`, {
    headers: { "x-csrf-token": token ?? "" },
    form: { title: "Review" },
    maxRedirects: 0,
  });
  expect(added.status()).toBe(303);
  await drag(page, "Card C", 2);
  const answer = moved(page);
  await page.mouse.up();
  expect((await answer).status()).toBe(409);
  await expect(page.locator("#board-notice")).toContainText("changed in the meantime");
  await expect(page.locator("#board-notice")).toBeVisible();
  // The board was loaded again: the new column is there and the card is back where the server has it.
  await expect(page.locator(".board-col-head h3")).toHaveText(["To Do", "In Progress", "Done", "Review"]);
  await expect(cardsIn(page, 0)).toHaveText([/Card C/]);
});
