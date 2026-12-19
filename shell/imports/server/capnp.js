// Sandstorm - Personal Cloud Sandbox
// Copyright (c) 2017 Sandstorm Development Group, Inc. and contributors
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

// Tests use the native addon staged by CMake. In a packaged server, search for
// node_modules in the working directory and its parents.
//
// We used to use Npm.require() for this, but Meteor disabled the "search up the tree" behavior
// in: https://github.com/meteor/meteor/pull/9095

import fs from "fs";

function findModules() {
  if (process.env.SANDSTORM_NODE_MODULES_DIR) {
    return process.env.SANDSTORM_NODE_MODULES_DIR;
  }

  const pathParts = process.cwd().split("/");
  while (pathParts.length > 0) {
    const modules = `${pathParts.join("/")}/node_modules`;
    if (fs.existsSync(`${modules}/capnp.node`)) return modules;
    pathParts.pop();
  }

  throw new Error(`Can't find capnp.node, starting from: ${process.cwd()}`);
}

export default Npm.require(`${findModules()}/capnp.js`);
