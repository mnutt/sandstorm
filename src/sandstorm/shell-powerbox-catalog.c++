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

// Build the shell's display metadata from the same schemas used by its Powerbox handlers.
#include "powerbox-catalog.h"
#include <capnp/compat/json.h>
#include <capnp/message.h>
#include <cstdio>

namespace sandstorm {
namespace {

int writeCatalog() {
  const PowerboxTagSchema types[] = {
    {"grain.capnp", "UiView", kj::StringPtr("UiView.PowerboxTag")},
    {"api-session.capnp", "ApiSession", kj::StringPtr("ApiSession.PowerboxTag")},
    {"identity.capnp", "Identity", kj::StringPtr("Identity.PowerboxTag")},
    {"ip.capnp", "IpNetwork", kj::StringPtr("IpNetwork.PowerboxTag")},
    {"ip.capnp", "IpInterface", nullptr},
    {"email.capnp", "VerifiedEmail", kj::StringPtr("VerifiedEmail.PowerboxTag")},
    {"email.capnp", "EmailVerifier", nullptr},
    {"payments.capnp", "PaymentSource", nullptr},
    {"payments.capnp", "PaymentAcceptor", nullptr},
  };
  capnp::MallocMessageBuilder message;
  auto catalog = message.initRoot<spk::PowerboxCatalog>();
  const kj::StringPtr imports[] = {"src"};
  describePowerboxCatalog(catalog, types, "src/sandstorm", imports);
  auto json = capnp::JsonCodec().encode(catalog.asReader());
  return std::puts(json.cStr()) < 0 ? 1 : 0;
}

}  // namespace
}  // namespace sandstorm

int main() {
  return sandstorm::writeCatalog();
}
