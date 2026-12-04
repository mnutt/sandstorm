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
#include "bridge-powerbox.h"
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

ApiSession::PowerboxTag::Builder apiConstraint(PowerboxDescriptor::Tag::Builder tag) {
  tag.setId(capnp::typeId<ApiSession>());
  return tag.getValue().initAs<ApiSession::PowerboxTag>();
}

KJ_TEST("bridge chooser uses descriptor and permission constraints for its selection list") {
  capnp::MallocMessageBuilder manifest, request, user;
  auto apis = manifest.initRoot<capnp::List<spk::BridgeConfig::PowerboxApi>>(2);
  apis[0].setName("calendar");
  apis[0].initTag().setCanonicalUrl("https://calendar.example");
  apis[0].initPermissions(2).set(1, true);
  apis[1].setName("notes");
  apis[1].initTag().setCanonicalUrl("https://notes.example");
  auto scopes = apis[1].getTag().initOauthScopes(2);
  scopes[0].setName("read");
  scopes[1].setName("write");
  auto permissions = user.initRoot<capnp::List<bool>>(2);
  auto query = request.initRoot<capnp::List<PowerboxDescriptor>>(1);
  auto choose = [&]() { return selectPowerboxApis(apis, query, permissions); };

  auto list = choose();  // One empty descriptor matches every permitted API.
  KJ_ASSERT(list.size() == 1);
  KJ_EXPECT(list[0].getName() == "notes");
  permissions.set(1, true);
  KJ_EXPECT(choose().size() == 2);

  auto tags = query[0].initTags(2);
  apiConstraint(tags[0]).setCanonicalUrl("https://notes.example");
  auto auth = apiConstraint(tags[1]);
  auth.initOauthScopes(1)[0].setName("write");
  list = choose();
  KJ_ASSERT(list.size() == 1);
  KJ_EXPECT(list[0].getName() == "notes");
  auth.getOauthScopes()[0].setName("other");
  KJ_EXPECT(choose().size() == 0);

  query = request.initRoot<capnp::List<PowerboxDescriptor>>(0);
  KJ_EXPECT(choose().size() == 0);
}

KJ_TEST("specific API clauses override broad exclusions and ties use the best quality") {
  capnp::MallocMessageBuilder manifest, request;
  auto apis = manifest.initRoot<capnp::List<spk::BridgeConfig::PowerboxApi>>(2);
  apis[0].setName("first");
  apis[0].initTag().setCanonicalUrl("https://first.example");
  apis[1].setName("second");
  apis[1].initTag().setCanonicalUrl("https://second.example");

  auto query = request.initRoot<capnp::List<PowerboxDescriptor>>(2);
  auto broad = query[0].initTags(1)[0];
  broad.setId(capnp::typeId<ApiSession>());
  auto exact = apiConstraint(query[1].initTags(1)[0]);
  exact.setCanonicalUrl("https://second.example");
  auto choose = [&]() { return selectPowerboxApis(apis, query, {}); };

  query[0].setQuality(PowerboxDescriptor::MatchQuality::UNACCEPTABLE);
  auto list = choose();
  KJ_ASSERT(list.size() == 1);
  KJ_EXPECT(list[0].getName() == "second");

  query[0].setQuality(PowerboxDescriptor::MatchQuality::ACCEPTABLE);
  query[1].setQuality(PowerboxDescriptor::MatchQuality::UNACCEPTABLE);
  list = choose();
  KJ_ASSERT(list.size() == 1);
  KJ_EXPECT(list[0].getName() == "first");

  apiConstraint(broad).setCanonicalUrl("https://second.example");
  list = choose();
  KJ_ASSERT(list.size() == 1);
  KJ_EXPECT(list[0].getName() == "second");
}

}  // namespace
}  // namespace sandstorm
