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

#include "bridge-proxy.h"
#include <capnp/message.h>
#include <kj/test.h>

namespace sandstorm {
namespace {

KJ_TEST("claim requires every named permission in the current manifest") {
  capnp::MallocMessageBuilder manifest, request, result;
  auto defs = manifest.initRoot<capnp::List<PermissionDef>>(3);
  defs[0].setName("read");
  defs[1].setName("comment");
  defs[2].setName("rename");
  auto names = request.initRoot<capnp::List<capnp::Text>>(2);
  auto bits = result.initRoot<capnp::List<bool>>(3);

  names.set(0, "rename");
  names.set(1, "read");
  resolveClaimPermissions(defs, names, bits);
  KJ_EXPECT(bits[0] && !bits[1] && bits[2]);

  names.set(1, "old-read");
  KJ_EXPECT_THROW_MESSAGE("unknown required permission", resolveClaimPermissions(defs, names, bits));
  names.set(0, "old-rename");
  KJ_EXPECT_THROW_MESSAGE("unknown required permission", resolveClaimPermissions(defs, names, bits));
}

}  // namespace
}  // namespace sandstorm
