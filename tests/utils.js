"use strict";

const { expect } = require("@playwright/test");

async function callMeteorTestMethod(app, method) {
  await app.page.waitForFunction(() => typeof window.Meteor?.call === "function", null, { timeout: 10000 });
  const result = await app.page.evaluate(
    (method) =>
      new Promise((resolve, reject) => {
        Meteor.call(method, (err, value) =>
          err ? reject(new Error(err.reason || err.message)) : resolve(value),
        );
      }),
    method,
  );
  expect(result, method + " returned true").toBe(true);
}

module.exports = {
  short_wait: 5000,
  medium_wait: 30000,
  long_wait: 60000,
  very_long_wait: 180000,
  run_xfail: process.env.RUN_XFAIL !== "false",
  appSelector: (id) => '.app-list>.app-button[data-app-id="' + id + '"]',
  appDetailsTitleSelector: ".app-details .app-details-widget .app-title",
  actionSelector: ".grain-list-table tr.action button.action",
  callMeteorTestMethod,
};
