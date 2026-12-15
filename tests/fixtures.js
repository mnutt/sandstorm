"use strict";

const { test: base, expect } = require("@playwright/test");
const { cachedPackage, uploadOnce } = require("./packages");
const { randomBytes } = require("node:crypto");
const { actionSelector, medium_wait, long_wait } = require("./utils");

class Sandstorm {
  constructor(page, baseURL) {
    this.page = page;
    this.baseURL = baseURL;
    this.frame = page.mainFrame();
    page.on("pageerror", (error) => console.error(error.stack || error));
  }

  shell() {
    this.frame = this.page.mainFrame();
  }

  parentFrame() {
    this.frame = this.frame.parentFrame() || this.page.mainFrame();
  }

  locator(selector) {
    return this.frame.locator(selector);
  }

  async goto(url) {
    this.frame = this.page.mainFrame();
    await this.page.goto(url, { waitUntil: "domcontentloaded" });
  }

  async enterFrame(selector) {
    const element = await this.locator(selector).elementHandle({ timeout: medium_wait });
    this.frame = await element.contentFrame();
    if (!this.frame) throw new Error("Missing iframe: " + selector);
  }

  async grainFrame(id) {
    this.frame = this.page.mainFrame();
    await this.locator("iframe.grain-frame").first().waitFor({ state: "attached", timeout: medium_wait });
    const active = id || (await this.page.evaluate(() => window.globalGrains?.getActive()?.grainId()));
    await this.enterFrame(
      active ? "#grain-frame-" + active : ".grain-container.active-grain iframe.grain-frame",
    );
  }

  async loginDevAccount(name, admin = false) {
    const displayName = admin ? "Alice Dev Admin" : name || randomBytes(10).toString("hex");
    // Reuse the shell after an explicit logout. An account switch from a
    // signed-in page still starts with a fresh document and no open grains.
    if (
      this.page.url().startsWith(this.baseURL + "/") &&
      (await this.page.evaluate(() => window.Meteor?.userId() === null && !Meteor.loggingIn()))
    ) {
      await this.route("/");
    } else {
      await this.goto("/");
    }
    // Let Meteor finish resuming any stored session before replacing it.
    await this.page.waitForFunction(
      () =>
        window.Package?.["accounts-base"]?.Accounts.callLoginMethod &&
        window.Package.meteor?.Meteor &&
        !Package.meteor.Meteor.loggingIn(),
      null,
      { timeout: 10000 },
    );
    await this.page.evaluate(
      ([name, admin]) =>
        new Promise((resolve, reject) => {
          const profile = {
            name,
            pronoun: "robot",
            handle: "_" + name.toLowerCase().replace(/[^a-z0-9_]+/g, "_"),
          };
          Package["accounts-base"].Accounts.callLoginMethod({
            methodName: "createDevAccount",
            methodArguments: [name, !!admin, profile, name + "@example.com"],
            userCallback: (err) => (err ? reject(new Error(err.reason || err.message)) : resolve()),
          });
        }),
      [displayName, admin],
    );
    await this.apps();
    return displayName;
  }

  async logoutAndWait() {
    await this.page.evaluate(
      () =>
        new Promise((resolve, reject) =>
          Package.meteor.Meteor.logout((err) => (err ? reject(err) : resolve())),
        ),
    );
    await this.page.waitForFunction(() => !Package.meteor.Meteor.userId(), null, { timeout: 5000 });
  }

  async loginDemo() {
    // Visiting /demo starts login immediately. Finish logout before that request.
    await this.goto("/");
    await this.logoutAndWait();
    await this.goto("/demo");
    await this.locator(".demo-startup-modal .start").click({ timeout: medium_wait });
    await this.page.waitForFunction(() => Meteor.userId() && !Meteor.loggingIn());
    await this.apps();
  }

  async disableGuidedTour() {
    await this.page.evaluate(() => {
      Session.set("dismissedGrainTableGuidedTour", true);
      Session.set("dismissedInstallHint", true);
      Meteor._localStorage.removeItem("userNeedsShareAccessHint");
    });
  }

  // Setup stays in the signed-in shell. Explicit goto() calls in tests still
  // exercise full page loads, including session restoration and deep links.
  async route(path) {
    this.shell();
    await this.page.evaluate((path) => {
      const router = Package["vlasky:galvanized-iron-router"] || Package["iron:router"];
      router.Router.go(path);
    }, path);
  }

  async apps() {
    await this.route("/apps");
    await expect(this.locator(".app-list")).toBeVisible({ timeout: medium_wait });
  }

  async installApp(url, packageId, appId, dontStartGrain) {
    const install = () => this.route("/install/" + packageId + "?url=" + url);
    // Leave Hacker CMS on the remote path for the upgrade and remote install tests.
    if (
      process.env.SANDSTORM_TEST_SPK_CACHE &&
      url.startsWith("https://dl.sandstorm.org/testapps/") &&
      !url.endsWith("/ssjekyll8.spk")
    ) {
      await uploadOnce(packageId, async () => {
        const file = await cachedPackage(url, packageId);
        await this.route("/upload-test");
        await this.locator("#upload-app").setInputFiles(file);
        await expect(this.page).toHaveURL(new RegExp("/install/" + packageId + "$"), { timeout: long_wait });
        await expect(this.locator("#step-confirm")).toBeVisible({ timeout: long_wait });
        return packageId;
      }, install);
    } else {
      await install();
    }
    const confirm = this.locator("#step-confirm");
    await this.locator("#step-confirm:visible, .app-details:visible, " + actionSelector + ":visible")
      .first()
      .waitFor({ timeout: long_wait });
    if (await confirm.isVisible()) await this.locator("#confirmInstall").click();
    await this.finishInstall(appId, dontStartGrain);
  }

  async uploadTestApp(dontStartGrain) {
    await this.route("/upload-test");
    await expect(this.locator("#upload-app")).toBeVisible();
    await this.locator("#upload-app").setInputFiles(process.env.SANDSTORM_TESTAPP_PATH);
    await expect(this.locator("#step-confirm")).toBeVisible({ timeout: long_wait });
    await this.locator("#confirmInstall").click();
    await this.finishInstall("6r8gt8ct5e774489grqvzz7dc4fzntpxjrusdwcy329ppnkt3kuh", dontStartGrain);
  }

  async finishInstall(appId, dontStartGrain) {
    await expect(this.locator("#confirmInstall")).not.toBeAttached({ timeout: long_wait });
    await this.apps();
    if (!dontStartGrain) {
      await this.disableGuidedTour();
      await this.route("/apps/" + appId);
      await expect(this.locator(".app-details")).toBeVisible({ timeout: medium_wait });
      await this.locator(actionSelector).click({ timeout: long_wait });
      await expect(this.locator("#grainTitle")).toBeVisible({ timeout: medium_wait });
    }
  }

  async uploadMeteorTestApp() {
    await this.apps();
    await expect(this.locator(".upload-button")).toBeVisible();
    await uploadOnce("meteor-testapp", async () => {
      const input = this.locator("input[type=file]");
      await input.setInputFiles(require.resolve("./assets/meteor-testapp.spk"));
      await input.evaluate((el) => uploadApp(el.files[0]));
      await expect(this.locator("#step-confirm")).toBeVisible({ timeout: long_wait });
      const id = new URL(this.page.url()).pathname.split("/").pop();
      expect(id).toMatch(/^[a-f0-9]{32}$/);
      return id;
    }, (id) => this.route("/install/" + id));
    await this.locator("#confirmInstall").click({ timeout: long_wait });
  }

  async newGrain(appId) {
    await this.route("/apps/" + appId);
    await this.locator(actionSelector).click({ timeout: 5000 });
    await this.page.waitForURL(/\/grain\/[\w-]+/, { timeout: medium_wait });
    const id = new URL(this.page.url()).pathname.split("/")[2];
    await this.grainFrame(id);
    this.shell();
    return id;
  }

  async clickTopbarButton(selector) {
    const button = this.page.locator(selector);
    await expect(button).toBeVisible({ timeout: medium_wait });
    // The guided tour overlay can still be fading out.
    await button.evaluate((el) => el.click());
  }

  async openDebugLog() {
    const [log] = await Promise.all([
      this.page.waitForEvent("popup"),
      this.page.locator("#openDebugLog").click(),
    ]);
    return log;
  }
}

const test = base.extend({
  app: async ({ page, baseURL }, use) => use(new Sandstorm(page, baseURL)),
});

// Only cases that continue an earlier case's session share a page.
function sequence(register) {
  test.describe(() => {
    test.describe.configure({ mode: "serial" });
    let app;
    test.beforeAll(async ({ browser, baseURL }) => {
      app = new Sandstorm(await browser.newPage(), baseURL);
    });
    test.afterAll(async () => {
      await app?.page.close();
    });
    const steps = [];
    register((title, run) => steps.push({ title, run }));
    for (const { title, run } of steps) {
      test(title, async () => {
        // A named case still needs the same starting state as in a full run.
        if (process.env.SANDSTORM_TEST_NAME) {
          for (const previous of steps) {
            if (previous.title === title) break;
            await test.step(previous.title, () => previous.run(app));
          }
        }
        await run(app);
      });
    }
  });
}

async function acceptDialog(page, action, answer) {
  const [message] = await Promise.all([
    page.waitForEvent("dialog").then(async (dialog) => {
      await dialog.accept(answer);
      return dialog.message();
    }),
    action(),
  ]);
  return message;
}

module.exports = { test, expect, sequence, acceptDialog };
