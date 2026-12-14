// Sandstorm - Personal Cloud Sandbox
// Copyright (c) 2026 Sandstorm contributors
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

#pragma once

#include <sandstorm/local-rpc.capnp.h>
#include <capnp/rpc.h>
#include <kj/async-io.h>
#include <kj/async-queue.h>
#include <array>
#include <map>

namespace sandstorm {

// Each process shares one RpcSystem across its participating Unix sockets. Only the
// backend may introduce a gateway to a supervisor. Direct links have no bootstrap.
class LocalRpc final: private capnp::VatNetwork<local::VatId, local::Provision,
    local::Provision, local::Contact, local::Provision>,
    private capnp::BootstrapFactory<local::VatId> {
public:
  using Connector = kj::Function<kj::Promise<kj::Own<kj::AsyncIoStream>>(kj::StringPtr)>;
  static constexpr auto CONNECT_TIMEOUT = 10 * kj::SECONDS;
  static constexpr auto IDLE_TIMEOUT = 60 * kj::SECONDS;

  LocalRpc();                              // Backend, brokers introductions.
  LocalRpc(kj::Timer& timer, Connector connector);  // Gateway, dials introduced supervisors.
  explicit LocalRpc(kj::Timer& timer);     // Supervisor, matches Provide and Accept.

  struct Client {
    capnp::Capability::Client cap;
    kj::Promise<void> disconnected;
  };

  // Pass a grain ID only when dialing a supervisor. The returned capability
  // resolves once keepAlive() has negotiated support for direct connections.
  Client dial(kj::Own<kj::AsyncIoStream> stream, capnp::Capability::Client bootstrap,
              kj::StringPtr grainId = nullptr);
  void acceptStream(kj::Own<kj::AsyncIoStream> stream, capnp::Capability::Client bootstrap);
  kj::Promise<void> listen(kj::ConnectionReceiver& port, capnp::Capability::Client bootstrap);

private:
  enum class Role { BACKEND, GATEWAY, SUPERVISOR };
  class Peer;
  struct Exchange {
    kj::PromiseFulfillerPair<kj::Rc<kj::Refcounted>> pair =
        kj::newPromiseAndFulfiller<kj::Rc<kj::Refcounted>>();
    kj::ForkedPromise<kj::Rc<kj::Refcounted>> promise = pair.promise.fork();
    bool provided = false;
    uint waiting = 0;
  };
  using Token = std::array<kj::byte, 16>;
  Role role;
  kj::Maybe<Connector> connector;
  kj::Maybe<kj::Timer&> timer;
  uint64_t nextId = 0;
  // Non-owning indexes. RpcSystem releases the peer on disconnect and its
  // destructor unregisters it. Destroy rpc before these tables.
  std::map<uint64_t, Peer*> peers;
  std::map<uint64_t, Peer*> direct;
  std::map<Token, Exchange> exchanges;
  kj::ProducerConsumerQueue<kj::Own<Connection>> incoming;
  capnp::RpcSystem<local::VatId> rpc;

  kj::Maybe<kj::Own<Connection>> connect(local::VatId::Reader id) override;
  kj::Promise<kj::Own<Connection>> accept() override;
  capnp::Capability::Client createFor(local::VatId::Reader id) override;
};

}  // namespace sandstorm
