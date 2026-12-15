"use strict";

const { defineConfig } = require("@playwright/test");

// Regression methods change global settings and temporarily replace server methods.
// Keep them separate from UI flows and from each other.
const serverFiles = [
  // runDueJobsAt processes jobs across all grains, including AppHooks fixtures.
  "**/apps/schedule.js",
  // Updating Hacker CMS can clean up versions being uploaded by the grain tests.
  "**/tests/autoupdate.js",
  /\/tests\/(account|account-suspension|admin|basic|notifications|organization|payments|scheduled-jobs|transfers)\.js$/,
];
const includeCli = !process.env.SKIP_UNITTESTS || !!process.env.TESTCASE;

module.exports = defineConfig({
  projects: [
    ...(includeCli ? [{ name: "cli", testMatch: "**/unittests/*.js", workers: 1 }] : []),
    { name: "server", testMatch: serverFiles, workers: 1, dependencies: includeCli ? ["cli"] : [] },
    {
      name: "browser",
      testMatch: ["**/apps/*.js", "**/tests/tests/*.js"],
      testIgnore: serverFiles,
      dependencies: ["server"],
    },
  ],
  workers: Number(process.env.PLAYWRIGHT_WORKERS || 4),
  grep: process.env.SANDSTORM_TEST_NAME
    ? new RegExp("\\.js " + process.env.SANDSTORM_TEST_NAME.replace(/[.*+?^${}()|[\]\\]/g, "\\$&") + "$")
    : undefined,
  timeout: 240000,
  forbidOnly: !!process.env.CI,
  reporter: [["list"], ["junit", { outputFile: "reports/results.xml" }]],
  outputDir: "reports/artifacts",
  use: {
    baseURL: process.env.LAUNCH_URL || "http://local.sandstorm.org:6080",
    viewport: { width: 1280, height: 1024 },
    headless: process.env.SHOW_BROWSER !== "true",
    screenshot: "only-on-failure",
    trace: { mode: "retain-on-failure", screenshots: false },
    actionTimeout: 10000,
    navigationTimeout: 30000,
    launchOptions: {
      executablePath: process.env.PLAYWRIGHT_CHROME_BINARY,
      args: [
        "--disable-dev-shm-usage",
        "--disable-gpu",
        "--host-resolver-rules=MAP local.sandstorm.org 127.0.0.1,MAP *.local.sandstorm.org 127.0.0.1",
      ],
    },
  },
});
