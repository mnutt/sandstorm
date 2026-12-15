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

const { test, expect } = require("../fixtures");
const { callMeteorTestMethod } = require("../utils");

test("Test admin methods", async ({ app }) => {
  await app.goto("/");
  await callMeteorTestMethod(app, "testRegressionAdminMethods");
});

test("Test admin cannot remove own admin permission", async ({ app }) => {
  await app.loginDevAccount(null, true);
  const result = await app.frame.evaluate(
    () =>
      new Promise((done) => {
        Meteor.call(
          "adminUpdateUser",
          undefined,
          {
            userId: Meteor.userId(),
            signupKey: true,
            isAdmin: false,
          },
          function (err) {
            done({
              error: err && {
                error: err.error,
                reason: err.reason,
                message: err.message,
              },
            });
          },
        );
      }),
  );
  const error = result && result.error;
  expect(error && error.error, "self admin removal is rejected").toEqual(403);
  expect(
    /cannot remove admin permissions from itself/i.test(error && error.message),
    "self admin removal returns expected error",
  ).toBeTruthy();
});
