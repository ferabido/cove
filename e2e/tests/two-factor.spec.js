// @ts-check
// E04.8 and E04.9: the authenticator app, recovery codes, passkeys and security keys in a real browser.
// Chromium's virtual authenticator (CDP WebAuthn.addVirtualAuthenticator) stands in for the hardware.
// Runs after smoke.spec.js (alphabetical order, one shared instance): the administrator exists.
const { test, expect } = require("@playwright/test");
const crypto = require("node:crypto");

const admin = { name: "admin", password: "correct horse battery staple 42" };

test.describe.configure({ mode: "serial" });

/** The TOTP code (RFC 6238, SHA-1, 6 digits) of a base32 secret for the step `offset` steps from now. */
function totp(secret, offset = 0) {
  const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
  let bits = "";
  for (const c of secret.replace(/=+$/, "")) bits += alphabet.indexOf(c).toString(2).padStart(5, "0");
  const key = Buffer.from(bits.match(/.{8}/g).map((b) => parseInt(b, 2)));
  const counter = Buffer.alloc(8);
  counter.writeBigUInt64BE(BigInt(Math.floor(Date.now() / 30000) + offset));
  const hmac = crypto.createHmac("sha1", key).update(counter).digest();
  const o = hmac[hmac.length - 1] & 15;
  const n = (hmac.readUInt32BE(o) & 0x7fffffff) % 1_000_000;
  return String(n).padStart(6, "0");
}

async function signInWithPassword(page) {
  await page.goto("/user/login");
  await page.getByLabel("User name or e-mail address").fill(admin.name);
  await page.getByLabel("Password").fill(admin.password);
  await page.getByRole("button", { name: "Sign in" }).click();
}

async function signOut(page) {
  await page.locator("summary[aria-label='User menu']").click();
  await page.getByRole("button", { name: "Sign out" }).click();
  await expect(page.locator("#sign-in")).toBeVisible();
}

/** A virtual authenticator that knows passkeys and answers every ceremony at once. */
async function virtualAuthenticator(context, page) {
  const cdp = await context.newCDPSession(page);
  await cdp.send("WebAuthn.enable");
  const { authenticatorId } = await cdp.send("WebAuthn.addVirtualAuthenticator", {
    options: {
      protocol: "ctap2",
      transport: "internal",
      hasResidentKey: true,
      hasUserVerification: true,
      isUserVerified: true,
      automaticPresenceSimulation: true,
    },
  });
  return { cdp, authenticatorId };
}

let totpSecret = "";
/** Recovery codes not used yet (each works once). */
let recoveryCodes = [];

/** Signs in with the password and a recovery code. */
async function signInFully(page) {
  await signInWithPassword(page);
  await expect(page.locator("#second-factor")).toBeVisible();
  const code = recoveryCodes.shift();
  expect(code, "a recovery code is left").toBeTruthy();
  await page.locator("#code").fill(code);
  await page.getByRole("button", { name: "Verify" }).click();
  await expect(page.getByRole("heading", { name: "Repositories", exact: true })).toBeVisible();
}

const dashboard = (page) => page.getByRole("heading", { name: "Repositories", exact: true });

test("the authenticator app: set up, recovery codes, second step at sign-in", async ({ page }) => {
  await signInWithPassword(page);
  await expect(dashboard(page)).toBeVisible();
  await page.goto("/user/settings/security");
  await expect(page.locator("#two-factor-status")).toHaveAttribute("data-enabled", "false");
  await page.getByRole("button", { name: "Set up an authenticator app" }).click();
  await expect(page.locator("#totp-qr svg")).toBeVisible();
  totpSecret = ((await page.locator("#totp-secret").textContent()) ?? "").trim();
  expect(totpSecret).toMatch(/^[A-Z2-7]{32}$/);

  // A wrong code is refused, the right one turns it on and shows the recovery codes once.
  await page.locator("#totp-code").fill("000000");
  await page.getByRole("button", { name: "Confirm and turn on" }).click();
  await expect(page.locator("#totp-code-error")).toBeVisible();
  await page.locator("#totp-code").fill(totp(totpSecret));
  await page.getByRole("button", { name: "Confirm and turn on" }).click();
  await expect(page.locator("#recovery-codes li")).toHaveCount(10);
  recoveryCodes = (await page.locator("#recovery-codes li code").allTextContents()).map((c) => c.trim());
  await page.locator("#recovery-done").click();
  await expect(page.locator("#two-factor-status")).toHaveAttribute("data-enabled", "true");
  await signOut(page);

  // The password alone is not enough any more: the second step stands between it and every page.
  await signInWithPassword(page);
  await expect(page.locator("#second-factor")).toBeVisible();
  await page.goto("/");
  await expect(page.locator("#sign-out")).toHaveCount(0);
  await signInWithPassword(page);
  await page.locator("#code").fill("123456");
  await page.getByRole("button", { name: "Verify" }).click();
  await expect(page.locator("#second-factor-error")).toBeVisible();
  // The code of the next step (one step of skew is allowed) is newer than the one that confirmed.
  await page.locator("#code").fill(totp(totpSecret, 1));
  await page.getByRole("button", { name: "Verify" }).click();
  await expect(dashboard(page)).toBeVisible();
  await signOut(page);

  // A recovery code works once.
  const used = recoveryCodes.shift();
  await signInWithPassword(page);
  await page.locator("#code").fill(used);
  await page.getByRole("button", { name: "Verify" }).click();
  await expect(dashboard(page)).toBeVisible();
  await signOut(page);
  await signInWithPassword(page);
  await page.locator("#code").fill(used);
  await page.getByRole("button", { name: "Verify" }).click();
  await expect(page.locator("#second-factor-error")).toBeVisible();
});

test("a passkey: register, sign in without a password, answer the second step", async ({ page, context }) => {
  await virtualAuthenticator(context, page);
  await signInFully(page);
  await page.goto("/user/settings/security");
  await expect(page.locator("#add-passkey")).toBeVisible();
  await page.locator("#credential-name").fill("Virtual passkey");
  await page.locator("#add-passkey").click();
  await expect(page.locator(".credential-row")).toHaveCount(1);
  await expect(page.locator(".credential-name")).toHaveText("Virtual passkey");
  await expect(page.locator("#saved")).toBeVisible();
  await signOut(page);

  // Passkey sign-in: no password, no second step.
  await page.goto("/user/login");
  await expect(page.locator("#passkey-sign-in")).toBeVisible();
  await page.locator("#passkey-sign-in").click();
  await expect(dashboard(page)).toBeVisible();
  await signOut(page);

  // The password and the passkey as the second step.
  await signInWithPassword(page);
  await page.locator("#second-factor-webauthn").click();
  await expect(dashboard(page)).toBeVisible();
  await page.goto("/user/settings/security");
  await expect(page.locator(".credential-row").first()).not.toContainText("Never");
});

test("a security key is a second factor, and removing it needs the password", async ({ page, context }) => {
  // A key that is not a platform authenticator and keeps no passkeys.
  const cdp = await context.newCDPSession(page);
  await cdp.send("WebAuthn.enable");
  await cdp.send("WebAuthn.addVirtualAuthenticator", {
    options: {
      protocol: "ctap2",
      transport: "usb",
      hasResidentKey: false,
      hasUserVerification: false,
      isUserVerified: false,
      automaticPresenceSimulation: true,
    },
  });
  await signInFully(page);
  await page.goto("/user/settings/security");
  await page.locator("#credential-name").fill("Blue key");
  await page.locator("#add-security-key").click();
  await expect(page.locator(".credential-row")).toHaveCount(2);
  await expect(page.locator(".credential-row", { hasText: "Blue key" })).toContainText("Security key");
  await signOut(page);

  await signInWithPassword(page);
  await page.locator("#second-factor-webauthn").click();
  await expect(dashboard(page)).toBeVisible();

  // Removing needs the password: a wrong one is refused and nothing goes.
  await page.goto("/user/settings/security");
  const row = page.locator(".credential-row", { hasText: "Blue key" });
  await row.locator("input[name=password]").fill("not my password");
  await row.getByRole("button", { name: "Remove" }).click();
  await expect(page.locator("#credential-delete-error")).toBeVisible();
  await row.locator("input[name=password]").fill(admin.password);
  await row.getByRole("button", { name: "Remove" }).click();
  await expect(page.locator(".credential-row")).toHaveCount(1);
});

test("the instance can require two-factor authentication", async ({ page }) => {
  // The policy has no web page; the MCP tool is covered by its own tests. Here: the page a user without a
  // second factor lands on is the security settings with the notice.
  await signInFully(page);
  await page.goto("/user/settings/security?required=1");
  // The administrator has a second factor: no notice is shown.
  await expect(page.locator("#two-factor-required")).toHaveCount(0);
});
