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

"use strict";

const { test, expect } = require("@playwright/test");
const { promisify } = require("node:util");
const { readFileSync } = require("node:fs");
const execFile = promisify(require("node:child_process").execFile);

const sandstormDir = process.env.SANDSTORM_DIR || "/opt/sandstorm";
function execSandstorm(...args) {
  return execFile(sandstormDir + "/sandstorm", args, { timeout: 60000 });
}

test("sandstorm help", async () => {
  const { stdout } = await execSandstorm("help");
  expect(stdout).toContain("Controls the Sandstorm server.");
});

test("sandstorm admin-token", async () => {
  const { stdout } = await execSandstorm("admin-token");
  expect(stdout).toContain("Generated new admin token.");
});

test("sandstorm admin-token -q", async () => {
  const { stdout } = await execSandstorm("admin-token", "-q");
  const expected = readFileSync(sandstormDir + "/var/sandstorm/adminToken", "utf8");
  expect(stdout).toBe(expected + "\n");
});
