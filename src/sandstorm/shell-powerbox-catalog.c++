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
#include "api-session.capnp.h"
#include "email.capnp.h"
#include "grain.capnp.h"
#include "identity.capnp.h"
#include "ip.capnp.h"
#include "payments.capnp.h"
#include <capnp/compat/json.h>
#include <capnp/message.h>
#include <cstdio>

namespace sandstorm {
namespace {

struct ShellTag {
  capnp::InterfaceSchema type;
  kj::Maybe<capnp::StructSchema> payload;
};

int writeCatalog() {
  const ShellTag types[] = {
    {capnp::Schema::from<UiView>(), capnp::Schema::from<UiView::PowerboxTag>()},
    {capnp::Schema::from<ApiSession>(), capnp::Schema::from<ApiSession::PowerboxTag>()},
    {capnp::Schema::from<Identity>(), capnp::Schema::from<Identity::PowerboxTag>()},
    {capnp::Schema::from<IpNetwork>(), capnp::Schema::from<IpNetwork::PowerboxTag>()},
    {capnp::Schema::from<IpInterface>(), nullptr},
    {capnp::Schema::from<VerifiedEmail>(), capnp::Schema::from<VerifiedEmail::PowerboxTag>()},
    {capnp::Schema::from<EmailVerifier>(), nullptr},
    {capnp::Schema::from<blackrock::PaymentSource>(), nullptr},
    {capnp::Schema::from<blackrock::PaymentAcceptor>(), nullptr},
  };
  capnp::MallocMessageBuilder message;
  auto catalog = message.initRoot<spk::PowerboxCatalog>();
  auto declarations = KJ_MAP(entry, types) -> PowerboxTagSchema {
    return {entry.type.getUnqualifiedName(), entry.type, entry.payload};
  };
  describePowerboxCatalog(catalog, declarations);
  auto json = capnp::JsonCodec().encode(catalog.asReader());
  return std::puts(json.cStr()) < 0 ? 1 : 0;
}

}  // namespace
}  // namespace sandstorm

int main() {
  return sandstorm::writeCatalog();
}
