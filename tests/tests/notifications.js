// Sandstorm - Personal Cloud Sandbox
// Copyright (c) 2026 Sandstorm Development Group, Inc. and contributors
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

"use strict";

var utils = require("../utils"),
    medium_wait = utils.medium_wait;

module.exports["Test notification server behavior"] = function (browser) {
  browser
    .url(browser.launch_url + "/")
    .timeouts("script", medium_wait);

  utils.callMeteorTestMethod(browser, "testRegressionNotifications");

  browser.end();
};

module.exports["Background activity shows the grain title without a sender"] = function (browser) {
  browser.loginDevAccount().disableGuidedTour()
    .executeAsync(function (done) {
      const userId = Meteor.userId();
      const grainId = "backgroundFixture";
      window.Grains._collection.insertAsync({ _id: grainId, userId, title: "Data import" })
        .then(() => window.Notifications._collection.insertAsync({
          _id: "importComplete", userId, grainId, timestamp: new Date(),
          text: { defaultText: "Finished importing" }, count: 1, isUnread: true,
        }))
        .then(() => done(true), err => done(err.message));
    }, [], result => browser.assert.equal(result.value, true))
    .click(".topbar .notifications>.show-popup")
    .waitForElementVisible(".notification-item .notification-title", medium_wait)
    .assert.textEquals(".notification-item .notification-title", "Data import:")
    .assert.textContains(".notification-item", "Finished importing")
    .end();
};
