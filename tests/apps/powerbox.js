// Sandstorm - Personal Cloud Sandbox
// Copyright (c) 2014 Sandstorm Development Group, Inc. and contributors
// All rights reserved.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//   http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

// Here we are testing a toy app (see https://github.com/jparyani/sandstorm-test-app/tree/powerbox
// for the code). It has an "offer" and "request" button that lets us test the basics of the
// copy/paste powerbox flow.

"use strict";

var utils = require("../utils"),
    actionSelector = utils.actionSelector,
    appSelector = utils.appSelector,
    short_wait = utils.short_wait,
    medium_wait = utils.medium_wait,
    long_wait = utils.long_wait,
    very_long_wait = utils.very_long_wait;

module.exports = {};

// Source at https://github.com/jparyani/sandstorm-test-app/tree/powerbox
module.exports["Test Powerbox"] = function (browser) {
  browser
    .init()
    .loginDevAccount()
    .installApp("https://dl.sandstorm.org/testapps/sandstorm-powerbox-test-app4.spk",
                "f855d3c96e18e785a3a734a49919ef18",
                "ygpudg61w49gg0x1t2gw4p7q2q7us24gxsyr1as1hf0ezn2uycth")
    .assert.textContains("#grainTitle", "Untitled PowerboxTest")
    .waitForElementVisible('.grain-frame', short_wait)
    .grainFrame()
    .waitForElementVisible("#offer", short_wait)
    .click("#offer")
    .waitForElementVisible("#offer-result", short_wait)
    .assert.textContains("#offer-result", "offer: success")
    .frameParent()
    .waitForElementVisible("#powerbox-offer-url", short_wait)
    .getText("#powerbox-offer-url", function (result) {
        browser
          .click(".popup.offer .frame button.dismiss")
          .grainFrame()
          .click("#request")
          .frameParent()
          .waitForElementVisible("#powerbox-request-input", short_wait)
          .setValue("#powerbox-request-input", result.value)
          .click("#powerbox-request-form button")
          .grainFrame()
          .waitForElementVisible("#request-result", short_wait)
          .assert.textContains("#request-result", "request: footest");
    });
};


module.exports["Test PowerboxSave"] = function (browser) {
  browser
    browser
    .init()
    .loginDevAccount()
    .installApp("https://dl.sandstorm.org/testapps/sandstorm-powerbox-test-app4.spk",
                "f855d3c96e18e785a3a734a49919ef18",
                "ygpudg61w49gg0x1t2gw4p7q2q7us24gxsyr1as1hf0ezn2uycth")
    .assert.textContains("#grainTitle", "Untitled PowerboxTest")
    .waitForElementVisible('.grain-frame', short_wait)
    .grainFrame()
    .waitForElementVisible("#offer", short_wait)
    .click("#offer")
    .waitForElementVisible("#offer-result", short_wait)
    .assert.textContains("#offer-result", "offer: success")
    .frameParent()
    .waitForElementVisible("#powerbox-offer-url", short_wait)
    .getText("#powerbox-offer-url", function (result) {
        browser
          .click(".popup.offer .frame button.dismiss")
          .grainFrame()
          .click("#request-save-restore")
          .frameParent()
          .waitForElementVisible("#powerbox-request-input", short_wait)
          .setValue("#powerbox-request-input", result.value)
          .click("#powerbox-request-form button")
          .grainFrame()
          .waitForElementVisible("#request-result", short_wait)
          .assert.textContains("#request-result", "request: footest");
    });
};

// This test adds `requiredPermissions` to the `restore` call that aren't satisfied.
// We test to make sure an error is thrown.
module.exports["Test Powerbox with failing requirements"] = function (browser) {
  browser
    .init()
    .loginDevAccount()
    .installApp("https://dl.sandstorm.org/testapps/sandstorm-powerbox-test-app4.spk",
                "f855d3c96e18e785a3a734a49919ef18",
                "ygpudg61w49gg0x1t2gw4p7q2q7us24gxsyr1as1hf0ezn2uycth")
    .assert.textContains("#grainTitle", "Untitled PowerboxTest")

    // We'll use the debugLog at the bottom of the test, but it's nice to open it early and give it time to load.
    .openDebugLog()
    .waitForElementVisible('.grain-frame', short_wait)
    .grainFrame()
    .waitForElementVisible("#offer", short_wait)
    .click("#offer")
    .waitForElementVisible("#offer-result", short_wait)
    .assert.textContains("#offer-result", "offer: success")
    .frameParent()
    .waitForElementVisible("#powerbox-offer-url", short_wait)
    .getText("#powerbox-offer-url", function (result) {
       browser
        .click(".popup.offer .frame button.dismiss")
        .grainFrame()
        .click("#request-failing-requirements")
        .frame(null)
        .waitForElementVisible("#powerbox-request-input", short_wait)
        .setValue("#powerbox-request-input", result.value)
        .click("#powerbox-request-form button")
        .grainFrame()
        .waitForElementVisible("#request-result", short_wait)
        .assert.textContains("#request-result", "request:")
        .windowHandles(function (windows) {
          browser
            .switchWindow(windows.value[1])
            .waitForElementVisible(".grainlog-contents > pre", short_wait)
            .assert.textContains(".grainlog-contents > pre", "Error: Capability revoked because a user involved in introducing it no longer has the necessary permissions")
        });
    })
    .end();
};

module.exports["Test Powerbox embedded request flow"] = function (browser) {
  browser
    .init()
    .loginDevAccount()
    .uploadTestApp()
    .assert.textContains("#grainTitle", "Untitled Sandstorm Test App instance")
    .url(function (grainUrl) {
      var grainId = grainUrl.value.split("/").pop();
      var cardSelector = ".powerbox-card button[data-card-id=\"grain-" + grainId + "\"]";
      browser
        .url(browser.launch_url + "/apps")
        .waitForElementVisible(appSelector("6r8gt8ct5e774489grqvzz7dc4fzntpxjrusdwcy329ppnkt3kuh"), short_wait)
        .click(appSelector("6r8gt8ct5e774489grqvzz7dc4fzntpxjrusdwcy329ppnkt3kuh"))
        .waitForElementVisible(actionSelector, short_wait)
        .click(actionSelector)
        .waitForElementVisible("#grainTitle", medium_wait)
        .assert.textContains("#grainTitle", "Untitled Sandstorm Test App instance")
        .grainFrame()
        .waitForElementPresent("#do-powerbox-request", medium_wait)
        .click("#do-powerbox-request")
        .frameParent()
        .waitForElementVisible(cardSelector, medium_wait)
        .click(cardSelector)
        .waitForElementVisible(".powerbox-iframe-mount iframe", short_wait)
        .frameSelector(".powerbox-iframe-mount iframe")
        .waitForElementVisible("#cap-text", medium_wait)
        .setValue("#cap-text", "foo bar baz")
        .click("#do-fulfill")
        .frameParent()
        .grainFrame()
        .waitForElementVisible("#result-text", short_wait)
        .assert.textContains("#result-text", "foo bar baz");
    });
};

module.exports["System grain fulfills a request for an unrelated account"] = function (browser) {
  browser
    .init()
    .loginDevAccount(null, true)
    .uploadTestApp()
    .assert.textContains("#grainTitle", "Untitled Sandstorm Test App instance")
    .grainFrame()
    .waitForElementPresent("#do-powerbox-request", medium_wait)
    .frameParent()
    .url(function (grainUrl) {
      var grainId = grainUrl.value.split("/").pop();
      var cardSelector = ".powerbox-card button[data-card-id=\"grain-" + grainId + "\"]";
      browser
        .clickTopbarButton("#grainSettings")
        .waitForElementVisible("button.mark-system-grain", medium_wait)
        .click("button.mark-system-grain")
        .getAlertText(result => browser.assert.ok(result.value.includes("discover every capability")))
        .dismissAlert()
        .waitForElementVisible("button.mark-system-grain", medium_wait)
        .click("button.mark-system-grain")
        .acceptAlert()
        .waitForElementVisible("button.unmark-system-grain", medium_wait)
        .execute(function () {
          window.confirm = message => {
            document.body.dataset.revokeWarning = message;
            return false;
          };
        })
        .click("button.unmark-system-grain")
        .assert.attributeContains("body", "data-revoke-warning", "restart this grain")
        .assert.elementPresent("button.unmark-system-grain")
        .url(browser.launch_url + "/admin/system-grains")
        .waitForElementVisible('a[href="/grain/' + grainId + '"]', medium_wait)
        .url(browser.launch_url + "/grain")
        .waitForElementVisible('input[data-grainid="' + grainId + '"]', medium_wait)
        .click('input[data-grainid="' + grainId + '"]')
        .execute(function () {
          window.confirm = message => {
            document.body.dataset.trashWarning = message;
            return false;
          };
        })
        .click(".bulk-action-buttons button.move-to-trash")
        .waitForElementPresent("body[data-trash-warning]", medium_wait)
        .assert.attributeContains("body", "data-trash-warning", "Powerbox")
        .assert.elementPresent('input[data-grainid="' + grainId + '"]')
        .url(grainUrl.value)
        .waitForElementVisible("#deleteGrain", medium_wait)
        .execute(function () {
          const prompts = [];
          window.confirm = message => {
            prompts.push(message);
            document.body.dataset.trashPrompts = JSON.stringify(prompts);
            return prompts.length === 1;
          };
        })
        .clickTopbarButton("#deleteGrain")
        .waitForElementPresent('body[data-trash-prompts*="Powerbox"]', medium_wait)
        .assert.elementPresent("#grainSettings")
        .url(browser.launch_url + "/grain")
        .waitForElementVisible('input[data-grainid="' + grainId + '"]', medium_wait)
        .execute(function () { window.confirm = () => true; })
        .click('input[data-grainid="' + grainId + '"]')
        .click(".bulk-action-buttons button.move-to-trash")
        .waitForElementNotPresent('input[data-grainid="' + grainId + '"]', medium_wait)
        .click("button.show-trash")
        .waitForElementVisible('input[data-grainid="' + grainId + '"]', medium_wait)
        .click('input[data-grainid="' + grainId + '"]')
        .click("button.restore-to-main-list")
        .waitForElementNotPresent('input[data-grainid="' + grainId + '"]', medium_wait)
        .logoutAndWait()
        .loginDevAccount("Requester " + grainId)
        .url(browser.launch_url + "/grain")
        .waitForElementVisible(".grain-list", medium_wait)
        .assert.elementNotPresent('a[href="/grain/' + grainId + '"]')
        .executeAsync(function (id, done) {
          window.Package.meteor.Meteor.call("setSystemGrain", id, false, err => done(err && err.error));
        }, [grainId], result => browser.assert.equal(result.value, 403))
        .url(grainUrl.value)
        .waitForElementVisible(".grain-interstitial.request-access", medium_wait)
        .uploadTestApp()
        .grainFrame()
        .waitForElementPresent("#do-powerbox-request", medium_wait)
        .click("#do-powerbox-request")
        .frameParent()
        .waitForElementVisible(cardSelector, medium_wait)
        .click(cardSelector)
        .waitForElementVisible(".powerbox-iframe-mount iframe", short_wait)
        .frameSelector(".powerbox-iframe-mount iframe")
        .waitForElementVisible("#cap-text", medium_wait)
        .setValue("#cap-text", "foo bar baz")
        .click("#do-fulfill")
        .frameParent()
        .grainFrame()
        .waitForElementVisible("#result-text", short_wait)
        .assert.textContains("#result-text", "foo bar baz")
        .frameParent()
        .logoutAndWait()
        .loginDevAccount(null, true)
        .url(browser.launch_url + "/admin/system-grains")
        .waitForElementVisible("button.remove", medium_wait)
        .execute(function () {
          window.confirm = message => {
            document.body.dataset.revokeWarning = message;
            return false;
          };
        })
        .click("button.remove")
        .assert.attributeContains("body", "data-revoke-warning", "Untitled Sandstorm Test App instance")
        .assert.attributeContains("body", "data-revoke-warning", "another provider can remain live")
        .assert.elementPresent("button.remove")
        .execute(function () { window.confirm = () => true; })
        .click("button.remove")
        .waitForElementNotPresent("button.remove", medium_wait)
        .logoutAndWait()
        .loginDevAccount("Requester " + grainId)
        .url(browser.launch_url + "/grain")
        .waitForElementVisible(".grain-list-table tr.grain a", medium_wait)
        .click(".grain-list-table tr.grain a")
        .grainFrame()
        .waitForElementPresent("#do-powerbox-request", medium_wait)
        .click("#do-powerbox-request")
        .frameParent()
        .waitForElementVisible(".powerbox-card button[data-card-id^=grain-]", medium_wait)
        .assert.elementNotPresent(cardSelector);
    });
};

module.exports["System grains require an administrator owner at designation"] = function (browser) {
  browser.loginDevAccount(null, false, owner => {
    browser.uploadTestApp().execute(function () {
      const id = window.location.pathname.split("/").pop();
      return { id, ownerId: window.Grains.findOne(id).userId };
    }, [], result => {
      const { id, ownerId } = result.value;
      function setOwnerAdmin(userId, isAdmin, done) {
        window.Package.meteor.Meteor.call("adminUpdateUser", undefined, { userId, signupKey: true, isAdmin },
            err => done(err ? err.message : "ok"));
      }

      browser.logoutAndWait()
        .loginDevAccount(null, true)
        .url(browser.launch_url + "/admin/system-grains")
        .waitForElementVisible("input[name=grainId]", medium_wait)
        .setValue("input[name=grainId]", id)
        .click("button[type=submit]")
        .acceptAlert()
        .waitForElementVisible(".error-message", medium_wait)
        .assert.textContains(".error-message", "owned by an administrator")
        .assert.elementNotPresent('a[href="/grain/' + id + '"]')
        .executeAsync(setOwnerAdmin, [ownerId, true], result => browser.assert.equal(result.value, "ok"))
        .click("button[type=submit]")
        .acceptAlert()
        .waitForElementVisible('a[href="/grain/' + id + '"]', medium_wait)
        .executeAsync(setOwnerAdmin, [ownerId, false], result => browser.assert.equal(result.value, "ok"))
        .logoutAndWait()
        .loginDevAccount(owner)
        .url(browser.launch_url + "/grain")
        .waitForElementVisible('input[data-grainid="' + id + '"]', medium_wait)
        .executeAsync(function (grainId, done) {
          const grantId = window.Grains.findOne(grainId).systemPowerboxGrant;
          if (!grantId) return done("missing grant");
          window.Package.meteor.Meteor.call("updateApiToken", grantId, { revoked: true },
              err => done(err && err.error));
        }, [id], result => browser.assert.equal(result.value, 404));
    });
  });
};

module.exports["Test Powerbox query"] = function (browser) {
  browser
    .init()
    .loginDevAccount()

    // Install another app that we can match against. This can be any app other than
    // test-app.spk -- I'm only using the old test app here because it's probably already
    // downloaded.
    .installApp("https://dl.sandstorm.org/testapps/sandstorm-powerbox-test-app4.spk",
                "f855d3c96e18e785a3a734a49919ef18",
                "ygpudg61w49gg0x1t2gw4p7q2q7us24gxsyr1as1hf0ezn2uycth")
    .url(function (otherGrainUrl) {
      var otherGrainId = otherGrainUrl.value.split("/").pop();

      browser
        .uploadTestApp()
        .url(function (grainUrl) {
          var grainId = grainUrl.value.split("/").pop();

          function tryQuery(buttonId, expectedMatches) {
            browser
                .grainFrame(grainId)
                .waitForElementPresent(buttonId, medium_wait)
                .click(buttonId)
                .frame(null)
                .waitForElementVisible(".popup ul.candidate-cards", short_wait);

            for (var id in expectedMatches) {
              var cardSelector = ".powerbox-card button[data-card-id=\"grain-" + id + "\"]";
              if (expectedMatches[id]) {
                browser.assert.elementPresent(cardSelector);
              } else {
                browser.assert.not.elementPresent(cardSelector);
              }
            }

            browser.click("button.close-popup");
          }

          tryQuery("#do-powerbox-request", {[grainId]: true, [otherGrainId]: false});
          tryQuery("#do-powerbox-request-no-match", {[grainId]: false, [otherGrainId]: false});
          tryQuery("#do-powerbox-request-wildcard", {[grainId]: true, [otherGrainId]: false});

          // multi-descriptor adds a UiView descriptor into the mix, so our grain of another app
          // will be returned.
          tryQuery("#do-powerbox-request-multi-descriptor", {[grainId]: true, [otherGrainId]: true});
        });
    });
};
