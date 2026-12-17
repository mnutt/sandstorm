// Sandstorm - Personal Cloud Sandbox
// Licensed under the Apache License, Version 2.0 (see LICENSE).
"use strict";

const { medium_wait, long_wait, default_width, default_height } = require("../utils");

module.exports["Roll back a running grain and open the safety snapshot as a copy"] = function (browser) {
  const value = "snapshot-" + Date.now();
  const changed = "changed-" + Date.now();
  const input = ".snapshot-title-input";
  const title = "Draft for review";
  const revised = "Ready to publish";
  let originalUrl;
  browser.loginDevAccount()
    .installApp("https://dl.sandstorm.org/testapps/test-0.spk",
        "9111a8c70938276d28a00468a18a25c7", "rwyva77wj1pnj01cjdj2kvap7c059n9ephyyg5k4s5enh5yw9rxh")
    .grainFrame()
    .waitForElementVisible("#state", medium_wait)
    .setValue("#state", [value, browser.Keys.ENTER])
    .assert.textContains("#randomId", value)
    .frame(null)
    .url(result => { originalUrl = result.value; })
    .executeAsync(function (done) {
      Meteor.call("newApiToken", { accountId: Meteor.userId() }, globalGrains.getActive().grainId(),
          "Snapshot test", { allAccess: null }, { webkey: { forSharing: true } }, (err, share) => {
            window.snapshotTestShare = share;
            done(err ? err.message : true);
          });
    }, [], result => browser.assert.equal(result.value, true, "Shared the grain before capture"))
    .execute(function () {
      return getComputedStyle(document.querySelector("#grainSnapshots")).backgroundSize;
    }, [], result => browser.assert.equal(result.value, "40px 40px", "Clock uses the larger SVG size"))
    .clickTopbarButton("#grainSnapshots")
    .waitForElementVisible("button[name=create]", medium_wait)
    .execute(function () {
      const frame = document.querySelector(".active-grain iframe.grain-frame");
      frame.addEventListener("load", () => { frame.dataset.reloaded = "true"; }, { once: true });
    })
    .click("button[name=create]")
    .waitForElementVisible(".snapshot button[name=copy]", long_wait)
    .assert.elementPresent('.snapshot button[name=copy][title="Open as copy"][aria-label="Open as copy"]')
    .assert.elementPresent('.snapshot button[name=delete][title="Delete"][aria-label="Delete"]')
    .assert.textContains(".snapshot-history thead", "Data added")
    .assert.textContains(".snapshot .added-size", "B")
    .assert.textContains(".snapshot-history thead", "Title")
    .assert.textContains(".snapshot-history thead", "Version")
    .assert.textContains(".snapshot-version", "1")
    .waitForElementVisible(input, medium_wait)
    .execute(function () {
      const editor = document.querySelector(".snapshot-title-input");
      return editor === document.activeElement && editor.value === "Manual" &&
          editor.selectionStart === 0 && editor.selectionEnd === editor.value.length;
    }, [], result => browser.assert.ok(result.value, "New snapshot title is selected for editing"))
    .sendKeys(input, title)
    .waitForElementPresent("iframe.grain-frame[data-reloaded]", medium_wait)
    .execute(function () {
      document.querySelector(".snapshot-title-input").setSelectionRange(3, 5);
    })
    .grainFrame()
    .execute(function () {
      // Simulate an app focusing an input after it finishes loading.
      const field = document.querySelector("#state");
      field.focus();
      return document.activeElement === field;
    }, [], result => browser.assert.ok(result.value, "Grain requested focus"))
    .frame(null)
    .waitForElementPresent(".snapshot-title-input:focus", medium_wait)
    .execute(function () {
      const editor = document.activeElement;
      return [editor.value, editor.selectionStart, editor.selectionEnd];
    }, [], result => {
      browser.assert.deepEqual(result.value, [title, 3, 5], "Title and selection survive app focus");
    })
    .click(".snapshot-history thead")
    .assert.textContains(".snapshot-title", title)
    .execute(function () {
      document.querySelector("button[name=create]").focus();
    })
    .grainFrame()
    .execute(function () {
      document.querySelector("#state").focus();
    })
    .frame(null)
    .waitForElementPresent("button[name=create]:focus", medium_wait)
    .moveToElement(".snapshot", 3, 3)
    .click(".edit-snapshot-title")
    .waitForElementVisible(input, medium_wait)
    .sendKeys(input, browser.Keys.TAB)
    .waitForElementNotPresent(input, medium_wait)
    .assert.textContains(".snapshot-title", title)
    .click(".snapshots button.close-popup")
    .grainFrame()
    .waitForElementVisible("#state", medium_wait)
    .click("#state")
    .waitForElementPresent("#state:focus", medium_wait)
    .clearValue("#state")
    .setValue("#state", [changed, browser.Keys.ENTER])
    .assert.textContains("#randomId", changed)
    .frame(null)
    .executeAsync(function (done) {
      Meteor.call("updateApiToken", window.snapshotTestShare.id, { revoked: true },
          err => done(err ? err.message : true));
    }, [], result => browser.assert.equal(result.value, true, "Revoked the link before restore"))
    .clickTopbarButton("#grainSnapshots")
    .waitForElementVisible("button[name=restore]", medium_wait)
    .assert.textContains(".snapshot-title", title)
    .moveToElement(".snapshot", 3, 3)
    .waitForElementVisible(".edit-snapshot-title", medium_wait)
    .click(".edit-snapshot-title")
    .waitForElementVisible(input, medium_wait)
    .sendKeys(input, revised)
    .click("button[name=restore]")
    .assert.textContains(".popup.snapshots", "Restore this grain to version 1?")
    .assert.textContains(".popup.snapshots", revised)
    .click("button[name=cancelRollback]")
    .click("button[name=restore]")
    .click("button[name=confirmRollback]")
    .waitForElementVisible(".snapshot:nth-child(2) .snapshot-title", long_wait)
    .assert.textContains(".popup.snapshots [role=status]", "To undo, restore version 2.")
    .assert.textContains(".snapshot:first-child .snapshot-version", "2")
    .assert.textContains(".snapshot:first-child .snapshot-title", "Before restoring version 1")
    .assert.textContains(".snapshot:nth-child(2) .snapshot-version", "1")
    .assert.textContains(".snapshot:nth-child(2) .snapshot-title", revised)
    .execute(function () {
      const history = document.querySelector(".snapshot-history");
      return history.clientWidth >= 760 && history.scrollWidth === history.clientWidth;
    }, [], result => browser.assert.ok(result.value, "Desktop snapshot table fits the wide popup"))
    .resizeWindow(390, 844)
    .waitForElementVisible(".snapshot button[name=delete]", medium_wait)
    .assert.textContains(".snapshot:first-child .snapshot-version", "Version 2")
    .execute(function () {
      const history = document.querySelector(".snapshot-history");
      const bounds = history.getBoundingClientRect();
      return bounds.left >= 0 && bounds.right <= window.innerWidth &&
          history.scrollWidth === history.clientWidth;
    }, [], result => browser.assert.ok(result.value, "Narrow snapshot rows fit without side-scrolling"))
    .resizeWindow(default_width, default_height)
    .url(result => { browser.assert.equal(result.value, originalUrl); })
    .grainFrame()
    .waitForElementVisible("#randomId", medium_wait)
    .assert.textContains("#randomId", value)
    .frame(null)
    .executeAsync(function (done) {
      const grainId = globalGrains.getActive().grainId();
      Meteor.disconnect();
      Meteor.reconnect();
      Meteor.call("grainSnapshots", grainId, "list", (err, rows) => {
        done(err ? err.message : rows.map(row => row.version));
      });
    }, [], result => browser.assert.deepEqual(result.value, [2, 1], "History survives reconnect"))
    .click(".snapshot:nth-child(2) button[name=delete]")
    .getAlertText(result => {
      browser.assert.equal(result.value, "Permanently delete version 1, “Ready to publish”?");
    })
    .acceptAlert()
    .waitForElementNotPresent(".snapshot:nth-child(2)", medium_wait)
    .waitForElementVisible(".snapshot button[name=copy]", medium_wait)
    .assert.textContains(".snapshot-version", "2")
    .click(".snapshot button[name=copy]")
    .assert.textContains("#grainTitle", "Copy of ")
    .grainFrame()
    .waitForElementVisible("#randomId", medium_wait)
    .assert.textContains("#randomId", changed)
    .frame(null)
    .executeAsync(function (done) {
      Meteor.logout(() => done(window.snapshotTestShare.token));
    }, [], result => {
      browser.url(browser.launch_url + "/shared/" + result.value)
        .waitForElementVisible(".grain-interstitial", medium_wait)
        .assert.textContains(".grain-interstitial", "Sorry, this link has been revoked");
    })
    .end();
};
