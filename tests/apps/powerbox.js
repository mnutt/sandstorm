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

function uploadSystemApp(browser, filename = "system-test-app.spk") {
  const path = require("path");
  return browser.url(browser.launch_url + "/upload-test")
    .waitForElementVisible("#upload-app", medium_wait)
    .setValue("#upload-app", path.join(path.dirname(process.env.SANDSTORM_TESTAPP_PATH), filename))
    .waitForElementVisible("#step-confirm", long_wait);
}

function installSystemApp(browser, filename) {
  return uploadSystemApp(browser, filename)
    .waitForElementVisible("#confirmInstall", long_wait)
    .assert.textContains("#confirmInstall", "Install system app")
    .click("#confirmInstall")
    .waitForElementVisible(".system-apps", medium_wait)
    .assert.textContains(".system-apps", "System Test App")
    .execute(function () {
      const installed = window.UserActions.findOne({ userId: "system" });
      return !!window.UserActions.findOne({ packageId: installed.packageId,
        userId: window.Package.meteor.Meteor.userId() });
    }, [], result => browser.assert.equal(result.value, false));
}

function createSystemGrain(browser, title) {
  return browser.waitForElementVisible(".create-system-grain", medium_wait)
    .click(".create-system-grain")
    .waitForElementVisible(".create-system-grain-dialog", medium_wait)
    .click('select[name=appId] option[value="6r8gt8ct5e774489grqvzz7dc4fzntpxjrusdwcy329ppnkt3kuh"]')
    .assert.not.elementPresent("select[name=actionId]")
    .setValue("input[name=title]", title)
    .click(".create-system-grain-dialog button[type=submit]")
    .waitForElementNotPresent(".create-system-grain-dialog", medium_wait)
    .waitForElementVisible(".system-grain-heading .admin-breadcrumbs li:last-child", medium_wait)
    .assert.textContains(".system-grain-heading .admin-breadcrumbs li:last-child", title)
    .assert.elementNotPresent(".create-system-grain");
}

module.exports["System grain fulfills a request for an unrelated account"] = function (browser) {
  browser
    .init()
    .loginDevAccount(null, true)
    .uploadTestApp(true)
    .executeAsync(function (done) {
      const app = window.UserActions.findOne({ appId: "6r8gt8ct5e774489grqvzz7dc4fzntpxjrusdwcy329ppnkt3kuh" });
      window.Package.meteor.Meteor.call("installSystemApp", app.packageId, err => done(err && err.error));
    }, [], result => browser.assert.equal(result.value, 400))
    .perform(() => installSystemApp(browser))
    .perform(() => createSystemGrain(browser, "System Powerbox provider"))
    .grainFrame()
    .waitForElementPresent("#do-powerbox-request", medium_wait)
    .frameParent()
    .resizeWindow(820, 540)
    .execute(function () {
      const pane = document.querySelector(".main-content");
      const frame = document.querySelector(".system-grain-frame iframe").getBoundingClientRect();
      const admin = document.querySelector(".admin-settings");
      const heading = admin.querySelector("h1").getBoundingClientRect();
      const menu = admin.querySelector(".manage-system-grain").getBoundingClientRect();
      const bounds = pane.getBoundingClientRect();
      return pane.scrollHeight <= pane.clientHeight + 1 && pane.scrollWidth <= pane.clientWidth + 1 &&
          Math.abs(frame.left - bounds.left) < 2 && Math.abs(frame.right - bounds.right) < 2 &&
          Math.abs(bounds.bottom - frame.bottom) < 2 &&
          menu.left >= heading.right && menu.top < heading.bottom;
    }, [], result => browser.assert.equal(result.value, true, "Heading controls and iframe fit the admin pane"))
    .resizeWindow(utils.default_width, utils.default_height)
    .url(function (grainUrl) {
      var grainId = new URL(grainUrl.value).pathname.split("/").pop();
      var cardSelector = ".powerbox-card button[data-card-id=\"grain-" + grainId + "\"]";
      browser
        .click(".system-grain-heading .manage-system-grain")
        .click(".system-grain-menu:popover-open .publish-system-grain")
        .getAlertText(result => browser.assert.ok(result.value.includes("All invited users")))
        .dismissAlert()
        .click(".system-grain-heading .manage-system-grain")
        .click(".system-grain-menu:popover-open .publish-system-grain")
        .acceptAlert()
        .click(".system-grain-heading .manage-system-grain")
        .assert.textContains(".system-grain-menu:popover-open .publish-system-grain", "Disable")
        .execute(function () {
          window.confirm = message => {
            document.body.dataset.trashPrompt = message;
            return !message.includes("Powerbox");
          };
        })
        .click(".system-grain-menu:popover-open .trash")
        .waitForElementPresent('body[data-trash-prompt*="Powerbox"]', medium_wait)
        .assert.elementPresent(".system-grain-frame iframe")
        .logoutAndWait()
        .loginDevAccount("Requester " + grainId)
        .url(browser.launch_url + "/grain")
        .waitForElementVisible(".grain-list", medium_wait)
        .assert.elementNotPresent('a[href="/grain/' + grainId + '"]')
        .executeAsync(function (id, done) {
          window.Package.meteor.Meteor.call("setSystemGrainPowerboxAccess", id, false, err => done(err && err.error));
        }, [grainId], result => browser.assert.equal(result.value, 403))
        .url(browser.launch_url + "/grain/" + grainId)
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
        .url(grainUrl.value)
        .waitForElementVisible(".system-grain-heading .manage-system-grain", medium_wait)
        .click(".system-grain-heading .manage-system-grain")
        .execute(function () {
          window.confirm = message => {
            document.body.dataset.revokeWarning = message;
            return false;
          };
        })
        .click(".system-grain-menu:popover-open .publish-system-grain")
        .assert.attributeContains("body", "data-revoke-warning", "System Powerbox provider")
        .assert.attributeContains("body", "data-revoke-warning", "another provider can remain live")
        .assert.attributeContains("body", "data-revoke-warning", "will be revoked")
        .click(".system-grain-heading .manage-system-grain")
        .execute(function () { window.confirm = () => true; })
        .click(".system-grain-menu:popover-open .publish-system-grain")
        .click(".system-grain-heading .manage-system-grain")
        .assert.textContains(".system-grain-menu:popover-open .publish-system-grain", "Enable")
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

module.exports["System grain ownership follows the admin role"] = function (browser) {
  browser.loginDevAccount(null, false, name => {
    browser.execute(() => window.Package.meteor.Meteor.userId(), [], result => {
      const secondAdmin = result.value;
      uploadSystemApp(browser)
        .assert.textContains("#step-confirm", "Only a server administrator")
        .assert.elementNotPresent("#confirmInstall")
        .executeAsync(function (done) {
          const packageId = location.pathname.split("/").pop();
          const meteor = window.Package.meteor.Meteor;
          const calls = [
            ["installSystemApp", packageId],
            ["addUserActions", packageId],
            ["newGrain", packageId, {}, "Forbidden"],
            ["upgradeSystemGrains", packageId],
            ["uninstallSystemApp", packageId],
          ];
          Promise.all(calls.map(args => new Promise(resolve => {
            meteor.call(...args, err => resolve(err && err.error));
          }))).then(errors => done(errors.join(",")));
        }, [], result => browser.assert.equal(result.value, "403,403,403,403,403"))
        .logoutAndWait()
        .loginDevAccount(null, true)
        .perform(() => installSystemApp(browser))
        .perform(() => createSystemGrain(browser, "First system grain"))
        .click('.admin-breadcrumbs a[href="/admin/system-grains"]')
        .waitForElementVisible(".system-grain-list", medium_wait)
        .assert.elementNotPresent(".system-grain-frame")
        .perform(() => createSystemGrain(browser, "Server-owned test grain"))
        .grainFrame()
        .waitForElementPresent("#do-powerbox-request", medium_wait)
        .frameParent()
        .url(grainUrl => {
          const id = new URL(grainUrl.value).pathname.split("/").pop();
          browser.execute(function (id) {
            return window.Grains.findOne(id).userId;
          }, [id], result => browser.assert.equal(result.value, "system"))
            .executeAsync(function (userId, done) {
              window.Package.meteor.Meteor.call("adminUpdateUser", undefined,
                  { userId, signupKey: true, isAdmin: true }, err => done(err ? err.message : "ok"));
            }, [secondAdmin], result => browser.assert.equal(result.value, "ok"))
            .logoutAndWait()
            .loginDevAccount(name)
            .url(browser.launch_url + "/admin/system-grains")
            .waitForElementVisible('a[href="/admin/system-grains/' + id + '"]', medium_wait)
            .waitForElementVisible(".system-apps", medium_wait)
            .assert.textContains(".system-apps", "System Test App")
            .perform(() => installSystemApp(browser, "updated-system-test-app.spk"))
            .assert.textContains(".system-apps", "0.0.2")
            .waitForElementVisible(".upgrade-system-grains", medium_wait)
            .click(".upgrade-system-grains")
            .acceptAlert()
            .waitForElementNotPresent(".upgrade-system-grains", medium_wait)
            .execute(function (id) {
              return window.Grains.findOne(id).appVersion;
            }, [id], result => browser.assert.equal(result.value, 2))
            .click(".uninstall-system-app")
            .acceptAlert()
            .waitForElementNotPresent(".system-apps", medium_wait)
            .assert.elementNotPresent(".system-grain-frame")
            .assert.textContains('.system-grain-list tr:has(a[href$="/' + id + '"])', "Disabled")
            .click('.system-grain-list tr:has(a[href$="/' + id + '"]) .manage-system-grain')
            .waitForElementVisible(".system-grain-menu:popover-open .rename", medium_wait)
            .click('.system-grain-list tr:has(a[href$="/' + id + '"]) .manage-system-grain')
            .click('a[href="/admin/system-grains/' + id + '"]')
            .waitForElementVisible(".system-grain-frame iframe[data-grainid='" + id + "']", medium_wait)
            .grainFrame()
            .waitForElementPresent("#do-powerbox-request", medium_wait)
            .frameParent()
            .click(".system-grain-heading .manage-system-grain")
            .execute(function () { window.prompt = () => "Managed by second admin"; })
            .click(".system-grain-menu:popover-open .rename")
            .assert.textContains(".system-grain-heading .admin-breadcrumbs li:last-child", "Managed by second admin")
            .execute(function (id) {
              return window.globalGrains.getAll().some(view => view.grainId() === id);
            }, [id], result => browser.assert.equal(result.value, false))
            .grainFrame(id)
            .click("#do-powerbox-request")
            .frameParent()
            .waitForElementVisible(".powerbox-card button[data-card-id^=grain-]", medium_wait);
        });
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
