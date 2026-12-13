// @ts-check
const { defineConfig } = require("@playwright/test");

// scripts/e2e.sh starts the server and exports E2E_BASE_URL and E2E_SETUP_TOKEN.
module.exports = defineConfig({
  testDir: "./tests",
  // The flows share one instance and depend on each other (setup first), so they run in order.
  workers: 1,
  fullyParallel: false,
  retries: 0,
  timeout: 30_000,
  reporter: [["list"]],
  outputDir: "test-results",
  use: {
    baseURL: process.env.E2E_BASE_URL,
    trace: "retain-on-failure",
    screenshot: "only-on-failure",
  },
});
