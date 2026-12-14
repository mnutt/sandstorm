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

#include "local-rpc.h"
#include <sandstorm/supervisor.capnp.h>
#include <capnp/rpc-twoparty.h>
#include <kj/debug.h>
#include <sodium/randombytes.h>

namespace sandstorm {

class LocalRpc::Peer final: public Connection, public kj::Refcounted {
public:
  Peer(LocalRpc& owner, kj::Own<kj::AsyncIoStream> stream,
       capnp::Capability::Client bootstrap, bool outgoing,
       uint64_t instance = 0)
      : owner(owner), bootstrap(kj::mv(bootstrap)), outgoing(outgoing),
        instance(instance), stream(kj::mv(stream)),
        wire(*this->stream, capnp::rpc::twoparty::Side::CLIENT) {
    // Reuse KJ's buffered, batched two-party transport. Only our outer RpcSystem
    // processes messages, so it can recognize imports across different sockets.
    capnp::MallocMessageBuilder message;
    auto other = message.initRoot<capnp::rpc::twoparty::VatId>();
    other.setSide(capnp::rpc::twoparty::Side::SERVER);
    transport = KJ_ASSERT_NONNULL(wire.connect(other));
    auto id = ++owner.nextId;
    identity.initRoot<local::VatId>().setId(id);
    owner.peers.emplace(id, this);
    if (instance != 0) owner.direct.emplace(instance, this);
  }

  ~Peer() noexcept(false) {
    owner.peers.erase(getPeerVatId().getId());
    evict();
  }

  void evict() {
    // A new peer may already have taken this instance's place while the old
    // transport was draining its final writes.
    if (instance == 0) return;
    auto it = owner.direct.find(instance);
    if (it != owner.direct.end() && it->second == this) owner.direct.erase(it);
  }

  capnp::Capability::Client negotiate(Supervisor::Client supervisor, kj::StringPtr id) {
    auto ready = supervisor.keepAliveRequest().send();
    return ready.then([weak = addWeakToThis(), id = kj::heapString(id),
                       supervisor = kj::mv(supervisor)](auto result) mutable
                       -> capnp::Capability::Client {
      if (result.getSupportsMultipartyRpc()) {
        KJ_IF_SOME(peer, weak.upgrade()) {
          peer->grainId = kj::mv(id);
        }
      }
      return kj::mv(supervisor);
    });
  }

  LocalRpc& owner;
  capnp::Capability::Client bootstrap;
  bool outgoing;
  kj::String grainId;
  uint64_t instance;
  capnp::MallocMessageBuilder identity;
  kj::Own<kj::AsyncIoStream> stream;
  capnp::TwoPartyVatNetwork wire;
  kj::Own<capnp::TwoPartyVatNetworkBase::Connection> transport;

  kj::Canceler reads;
  kj::Promise<void> idleClose = nullptr;

  local::VatId::Reader getPeerVatId() override { return identity.getRoot<local::VatId>(); }
  kj::Own<capnp::RpcFlowController> newStream() override { return transport->newStream(); }
  kj::Own<capnp::OutgoingRpcMessage> newOutgoingMessage(uint size) override {
    return transport->newOutgoingMessage(size);
  }
  kj::Promise<kj::Maybe<kj::Own<capnp::IncomingRpcMessage>>> receiveIncomingMessage() override {
    auto read = transport->receiveIncomingMessage();
    if (instance == 0) return read;
    return reads.wrap(kj::mv(read));
  }

  kj::Promise<void> shutdown() override {
    evict();
    idleClose = nullptr;
    return transport->shutdown();
  }

  void setIdle(bool idle) override {
    transport->setIdle(idle);
    // Only the gateway initiates traffic on a direct link. Wait for queued
    // deliveries before retiring it, and cancel retirement on renewed activity.
    if (instance == 0) return;
    idleClose = nullptr;
    if (idle) {
      idleClose = KJ_ASSERT_NONNULL(owner.timer).afterDelay(IDLE_TIMEOUT).then([this]() {
        return kj::evalLast([this]() {
          evict();
          reads.cancel(KJ_EXCEPTION(DISCONNECTED, "Idle gateway connection"));
        });
      }).eagerlyEvaluate(nullptr);
    }
  }

  bool canIntroduceTo(Connection& other) override {
    return owner.role == Role::BACKEND && !outgoing &&
        kj::downcast<Peer>(other).grainId.size() != 0;
  }

  void introduceTo(Connection& other, local::Contact::Builder contact,
                   local::Provision::Builder provision) override {
    KJ_REQUIRE(canIntroduceTo(other));
    auto& supervisor = kj::downcast<Peer>(other);
    contact.setGrainId(supervisor.grainId);
    contact.setInstance(supervisor.getPeerVatId().getId());
    Token token;
    randombytes_buf(token.data(), token.size());
    contact.setToken(kj::arrayPtr(token.data(), token.size()));
    provision.setToken(contact.getToken());
  }

  kj::Maybe<kj::Own<Connection>> connectToIntroduced(
      local::Contact::Reader contact, local::Provision::Builder completion) override {
    KJ_REQUIRE(owner.role == Role::GATEWAY && instance == 0);
    auto key = contact.getInstance();
    KJ_REQUIRE(key != 0);
    completion.setToken(contact.getToken());
    auto it = owner.direct.find(key);
    if (it != owner.direct.end()) return kj::Own<Connection>(kj::addRef(*it->second));

    // The supervisor's Accept timeout cannot cover a socket that never opens.
    auto timeout = KJ_ASSERT_NONNULL(owner.timer).afterDelay(CONNECT_TIMEOUT)
        .then([]() -> kj::Own<kj::AsyncIoStream> {
      kj::throwFatalException(KJ_EXCEPTION(DISCONNECTED, "Gateway connection timed out"));
    });
    auto connect = KJ_REQUIRE_NONNULL(owner.connector)(contact.getGrainId());
    auto stream = kj::newPromisedStream(connect.exclusiveJoin(kj::mv(timeout)));
    return kj::Own<Connection>(kj::refcounted<Peer>(
        owner, kj::mv(stream), nullptr, true, key));
  }

  static Token readToken(local::Provision::Reader provision) {
    Token token;
    auto bytes = provision.getToken();
    KJ_REQUIRE(bytes.size() == token.size());
    kj::arrayPtr(token.data(), token.size()).copyFrom(bytes);
    return token;
  }

  kj::Own<void> awaitThirdParty(local::Provision::Reader provision,
                               kj::Rc<kj::Refcounted> value) override {
    KJ_REQUIRE(owner.role == Role::SUPERVISOR && outgoing);
    auto key = readToken(provision);
    auto& exchange = owner.exchanges[key];
    KJ_REQUIRE(!exchange.provided);
    exchange.provided = true;
    exchange.pair.fulfiller->fulfill(kj::mv(value));
    return kj::heap(kj::defer([&owner = owner, key]() { owner.exchanges.erase(key); }));
  }

  kj::Promise<kj::Rc<kj::Refcounted>> completeThirdParty(
      local::Provision::Reader completion) override {
    KJ_REQUIRE(owner.role == Role::SUPERVISOR && !outgoing);
    auto key = readToken(completion);
    // Accept can arrive before Provide. Drop an unfulfilled rendezvous when
    // its last waiter is canceled, even if the backend never sends Provide.
    auto& exchange = owner.exchanges[key];
    ++exchange.waiting;
    // A supervisor may have restarted between introduction and connect().
    // Its replacement will never receive the matching Provide.
    auto timeout = KJ_ASSERT_NONNULL(owner.timer).afterDelay(10 * kj::SECONDS)
        .then([]() -> kj::Rc<kj::Refcounted> {
      kj::throwFatalException(KJ_EXCEPTION(DISCONNECTED, "Supervisor handoff expired"));
    });
    auto result = exchange.promise.addBranch().exclusiveJoin(kj::mv(timeout));
    return result.attach(kj::defer([&owner = owner, key]() {
      auto it = owner.exchanges.find(key);
      if (it != owner.exchanges.end() && --it->second.waiting == 0 && !it->second.provided) {
        owner.exchanges.erase(it);
      }
    }));
  }

  kj::Array<kj::byte> generateEmbargoId() override {
    // Forwarding an introduction to another vat is disabled, so each provision
    // has at most one embargo.
    return nullptr;
  }
};

LocalRpc::LocalRpc(): role(Role::BACKEND), rpc(*this, *this) {}

LocalRpc::LocalRpc(kj::Timer& timer)
    : role(Role::SUPERVISOR), timer(timer), rpc(*this, *this) {}

LocalRpc::LocalRpc(kj::Timer& timer, Connector connector)
    : role(Role::GATEWAY), connector(kj::mv(connector)), timer(timer), rpc(*this, *this) {}

LocalRpc::Client LocalRpc::dial(kj::Own<kj::AsyncIoStream> stream,
                               capnp::Capability::Client bootstrap, kj::StringPtr grainId) {
  auto peer = kj::refcounted<Peer>(*this, kj::mv(stream), kj::mv(bootstrap), true);
  auto cap = rpc.bootstrap(peer->getPeerVatId());
  if (grainId.size() != 0) {
    KJ_REQUIRE(role == Role::BACKEND);
    cap = peer->negotiate(cap.castAs<Supervisor>(), grainId);
  }
  return {kj::mv(cap), peer->wire.onDisconnect()};
}

void LocalRpc::acceptStream(kj::Own<kj::AsyncIoStream> stream,
                            capnp::Capability::Client bootstrap) {
  incoming.push(kj::refcounted<Peer>(*this, kj::mv(stream), kj::mv(bootstrap), false));
}

kj::Promise<void> LocalRpc::listen(kj::ConnectionReceiver& port,
                                   capnp::Capability::Client bootstrap) {
  for (;;) acceptStream(co_await port.accept(), bootstrap);
}

kj::Maybe<kj::Own<LocalRpc::Connection>> LocalRpc::connect(local::VatId::Reader id) {
  return kj::Own<Connection>(kj::addRef(*peers.at(id.getId())));
}

kj::Promise<kj::Own<LocalRpc::Connection>> LocalRpc::accept() {
  return incoming.pop();
}

capnp::Capability::Client LocalRpc::createFor(local::VatId::Reader id) {
  return peers.at(id.getId())->bootstrap;
}

}  // namespace sandstorm
