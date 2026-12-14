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
#include "supervisor.h"
#include <sandstorm/backend.capnp.h>
#include <sandstorm/web-session.capnp.h>
#include <capnp/rpc-twoparty.h>
#include <kj/test.h>
#include <sys/socket.h>

namespace sandstorm {
namespace {

class ResponseStream final: public ByteStream::Server {
public:
  explicit ResponseStream(bool& received): received(received) {}

  kj::Promise<void> write(WriteContext context) override {
    KJ_EXPECT(context.getParams().getData() == kj::asBytes("hello", 5));
    received = true;
    return kj::READY_NOW;
  }

  kj::Promise<void> done(DoneContext) override {
    KJ_EXPECT(received);
    return kj::READY_NOW;
  }

private:
  bool& received;
};

class Session final: public WebSession::Server {
public:
  explicit Session(uint& calls): calls(calls) {}
  uint& calls;
  kj::Promise<void> get(GetContext context) override {
    ++calls;
    if (context.getParams().getContext().hasResponseStream()) {
      auto stream = context.getParams().getContext().getResponseStream();
      auto write = stream.writeRequest();
      write.setData(kj::asBytes("hello", 5));
      return write.send().then([stream = kj::mv(stream)]() mutable {
        return stream.doneRequest().send().ignoreResult();
      });
    }
    return kj::READY_NOW;
  }
};

class Router final: public GatewayRouter::Server {
public:
  explicit Router(WebSession::Client session): session(kj::mv(session)) {}
  kj::Promise<void> openUiSession(OpenUiSessionContext context) override {
    context.getResults().setSession(session);
    return kj::READY_NOW;
  }
private:
  WebSession::Client session;
};

class Observer final: public SystemPersistent::RevocationObserver::Server {
public:
  Handle::Client handle = nullptr;
  kj::Promise<void> dropWhenRevoked(DropWhenRevokedContext context) override {
    handle = context.getParams().getHandle();
    return kj::READY_NOW;
  }
};

class TestSupervisor final: public Supervisor::Server {
public:
  TestSupervisor(capnp::Capability::Client session, bool direct)
      : session(kj::mv(session)), direct(direct) {}

  kj::Promise<void> keepAlive(KeepAliveContext context) override {
    // Leave the result empty to simulate an older supervisor.
    if (direct) context.getResults().setSupportsMultipartyRpc(true);
    return kj::READY_NOW;
  }

  kj::Promise<void> getMainView(GetMainViewContext context) override {
    context.getResults().setView(session.castAs<UiView>());
    return kj::READY_NOW;
  }

private:
  capnp::Capability::Client session;
  bool direct;
};

WebSession::Client getSession(LocalRpc::Client& grain, kj::WaitScope& wait) {
  return grain.cap.castAs<Supervisor>().getMainViewRequest().send().wait(wait).getView()
      .castAs<WebSession>();
}

void testHandoff(bool enabled, bool revokeDuringHandoff = false) {
  auto io = kj::setupAsyncIo();
  auto& wait = io.waitScope;
  LocalRpc backend;
  LocalRpc supervisor(io.provider->getTimer());
  auto gate = kj::newPromiseAndFulfiller<void>();
  uint connections = 0;
  LocalRpc gateway(io.provider->getTimer(), [&](kj::StringPtr grain) {
    KJ_EXPECT(grain == "testgrain");
    ++connections;
    auto pipe = io.provider->newTwoWayPipe();
    supervisor.acceptStream(kj::mv(pipe.ends[0]), nullptr);
    if (revokeDuringHandoff) {
      return gate.promise.then([stream = kj::mv(pipe.ends[1])]() mutable {
        return kj::mv(stream);
      });
    }
    return kj::Promise<kj::Own<kj::AsyncIoStream>>(kj::mv(pipe.ends[1]));
  });

  uint calls = 0;
  WebSession::Client raw = nullptr;
  {
    WebSession::Client app = kj::heap<Session>(calls);
    SupervisorMembrane membrane(nullptr);
    auto wrapped = capnp::membrane(app, membrane.rootPolicy());
    auto control = io.provider->newTwoWayPipe();
    supervisor.dial(kj::mv(control.ends[0]), kj::heap<TestSupervisor>(kj::mv(wrapped), enabled));
    auto grain = backend.dial(kj::mv(control.ends[1]), nullptr, "testgrain");
    raw = getSession(grain, wait);
  }

  // Model the shell's existing two-party connection. The session comes back
  // over the same connection after the shell installs its revocation observer.
  auto shellPipe = io.provider->newTwoWayPipe();
  auto shellRouter = kj::refcounted<CapRedirector>();
  capnp::TwoPartyClient shell(*shellPipe.ends[0], kj::addRef(*shellRouter),
                              capnp::rpc::twoparty::Side::CLIENT);
  capnp::TwoPartyClient shellLink(*shellPipe.ends[1], raw,
                                  capnp::rpc::twoparty::Side::SERVER);
  auto observer = kj::heap<Observer>();
  auto& handle = observer->handle;
  auto req = shell.bootstrap().castAs<SystemPersistent>().addRequirementsRequest();
  req.setObserver(kj::mv(observer));
  auto session = req.send().wait(wait).getCap().castAs<WebSession>();
  auto pipe = io.provider->newTwoWayPipe();
  int proxyFd = KJ_ASSERT_NONNULL(pipe.ends[0]->getFd());
  shellRouter->setTarget(GatewayRouter::Client(kj::heap<Router>(kj::mv(session))));
  backend.acceptStream(kj::mv(pipe.ends[0]),
      kj::refcounted<CapRedirector>([&]() { return shellLink.bootstrap(); }));
  auto link = gateway.dial(kj::mv(pipe.ends[1]), nullptr);
  auto router = link.cap.castAs<GatewayRouter>();

  if (revokeDuringHandoff) {
    auto cap = router.openUiSessionRequest().send().wait(wait).getSession();
    auto get = cap.getRequest().send();
    KJ_ASSERT(!get.poll(wait) && connections == 1);
    handle = nullptr;
    wait.poll();
    gate.fulfiller->fulfill();
    KJ_EXPECT_THROW_MESSAGE("revoked", get.wait(wait));
    KJ_EXPECT(calls == 0);
    return;
  }

  auto open = router.openUiSessionRequest().send();
  auto pipelined = open.getSession().getRequest().send();
  auto first = open.wait(wait).getSession();
  pipelined.wait(wait);
  auto second = router.openUiSessionRequest().send().wait(wait).getSession();
  second.getRequest().send().wait(wait);
  KJ_EXPECT(calls == 2);
  KJ_EXPECT(connections == (enabled ? 1 : 0));

  // Cut the proxy connection. Only a completed three-party handoff can still serve GETs.
  first.whenResolved().wait(wait);
  second.whenResolved().wait(wait);
  wait.poll();
  KJ_SYSCALL(shutdown(proxyFd, SHUT_RDWR));
  link.disconnected.wait(wait);
  if (enabled) {
    // A response stream travels in the opposite direction over the same link.
    bool received = false;
    auto get = first.getRequest();
    get.initContext().setResponseStream(kj::heap<ResponseStream>(received));
    get.send().wait(wait);
    KJ_EXPECT(received);
    second.getRequest().send().wait(wait);
    KJ_EXPECT(calls == 4);
    handle = nullptr;
    wait.poll();
    KJ_EXPECT_THROW_MESSAGE("revoked", first.getRequest().send().wait(wait));
    KJ_EXPECT(calls == 4);
  } else {
    KJ_EXPECT_THROW(DISCONNECTED, first.getRequest().send().wait(wait));
    KJ_EXPECT(calls == 2);
  }
}

KJ_TEST("gateway handoff reuses the direct socket and preserves supervisor revocation") {
  testHandoff(true);
}

KJ_TEST("revocation while a direct connection is pending prevents delivery") {
  testHandoff(true, true);
}

KJ_TEST("a supervisor without a direct endpoint stays proxied") {
  testHandoff(false);
}

KJ_TEST("an introduction to a replaced supervisor fails instead of waiting indefinitely") {
  auto io = kj::setupAsyncIo();
  kj::TimerImpl clock(io.provider->getTimer().now());
  LocalRpc backend;
  LocalRpc original(clock);
  LocalRpc replacement(clock);
  LocalRpc gateway(io.provider->getTimer(), [&](kj::StringPtr) {
    auto pipe = kj::newTwoWayPipe();
    replacement.acceptStream(kj::mv(pipe.ends[0]), nullptr);
    return kj::Promise<kj::Own<kj::AsyncIoStream>>(kj::mv(pipe.ends[1]));
  });

  uint calls = 0;
  auto control = kj::newTwoWayPipe();
  WebSession::Client app = kj::heap<Session>(calls);
  auto core = original.dial(kj::mv(control.ends[0]),
      kj::heap<TestSupervisor>(kj::mv(app), true));
  auto grain = backend.dial(kj::mv(control.ends[1]), nullptr, "testgrain");
  auto pipe = kj::newTwoWayPipe();
  backend.acceptStream(kj::mv(pipe.ends[0]), kj::heap<Router>(getSession(grain, io.waitScope)));
  auto link = gateway.dial(kj::mv(pipe.ends[1]), nullptr);
  auto router = link.cap.castAs<GatewayRouter>();
  auto session = router.openUiSessionRequest().send().wait(io.waitScope).getSession();
  auto get = session.getRequest().send();
  KJ_EXPECT(!get.poll(io.waitScope));
  clock.advanceTo(KJ_ASSERT_NONNULL(clock.nextEvent()));
  KJ_EXPECT_THROW(DISCONNECTED, get.wait(io.waitScope));
  KJ_EXPECT(calls == 0);
}


// Keep the control and gateway links open while exercising multiple introductions.
class DirectFixture {
public:
  kj::EventLoop loop;
  kj::WaitScope wait{loop};
  kj::TimerImpl clock{kj::systemPreciseMonotonicClock().now()};
  LocalRpc backend;
  LocalRpc supervisor{clock};
  uint calls = 0;
  uint connections = 0;
  kj::Own<kj::AsyncIoStream> blocked;
  enum class First { NORMAL, BLOCK_WRITES, STALL, REFUSE };
  LocalRpc gateway;
  GatewayRouter::Client router = nullptr;

  explicit DirectFixture(First first = First::NORMAL)
      : gateway(clock, [this, first](kj::StringPtr) -> kj::Promise<kj::Own<kj::AsyncIoStream>> {
    auto pipe = kj::newTwoWayPipe();
    if (++connections == 1) {
      if (first == First::STALL) return kj::NEVER_DONE;
      if (first == First::REFUSE) return KJ_EXCEPTION(DISCONNECTED, "refused");
      if (first == First::BLOCK_WRITES) {
        blocked = kj::mv(pipe.ends[0]);
        return kj::mv(pipe.ends[1]);
      }
    }
    supervisor.acceptStream(kj::mv(pipe.ends[0]), nullptr);
    return kj::mv(pipe.ends[1]);
  }) {
    auto control = kj::newTwoWayPipe();
    WebSession::Client app = kj::heap<Session>(calls);
    supervisor.dial(kj::mv(control.ends[0]), kj::heap<TestSupervisor>(kj::mv(app), true));
    auto grain = backend.dial(kj::mv(control.ends[1]), nullptr, "testgrain");
    auto pipe = kj::newTwoWayPipe();
    backend.acceptStream(kj::mv(pipe.ends[0]), kj::heap<Router>(getSession(grain, wait)));
    router = gateway.dial(kj::mv(pipe.ends[1]), nullptr).cap.castAs<GatewayRouter>();
  }

  WebSession::Client open() {
    return router.openUiSessionRequest().send().wait(wait).getSession();
  }

  void advance(kj::Duration duration) {
    wait.poll();
    clock.advanceTo(clock.now() + duration);
    wait.poll();
  }
};

KJ_TEST("a draining socket cannot be reused or evict its replacement") {
  DirectFixture f(DirectFixture::First::BLOCK_WRITES);
  auto pending = f.open().getRequest().send();
  f.wait.poll();
  f.blocked->shutdownWrite();
  KJ_EXPECT_THROW(DISCONNECTED, pending.wait(f.wait));
  f.open().getRequest().send().wait(f.wait);
  f.blocked = nullptr;
  f.wait.poll();
  f.open().getRequest().send().wait(f.wait);
  KJ_EXPECT(f.connections == 2);
  KJ_EXPECT(f.calls == 2);
}

KJ_TEST("concurrent introductions share a bounded connection attempt and can retry") {
  DirectFixture f(DirectFixture::First::STALL);
  auto a = f.open().getRequest().send();
  auto b = f.open().getRequest().send();
  f.advance(LocalRpc::CONNECT_TIMEOUT);
  KJ_EXPECT(f.connections == 1);
  KJ_ASSERT(a.poll(f.wait) && b.poll(f.wait));
  KJ_EXPECT_THROW(DISCONNECTED, a.wait(f.wait));
  KJ_EXPECT_THROW(DISCONNECTED, b.wait(f.wait));
  f.open().getRequest().send().wait(f.wait);
  KJ_EXPECT(f.connections == 2);
  KJ_EXPECT(f.calls == 1);
}

KJ_TEST("refusing the first connection allows a fresh introduction") {
  DirectFixture f(DirectFixture::First::REFUSE);
  KJ_EXPECT_THROW(DISCONNECTED, f.open().getRequest().send().wait(f.wait));
  f.open().getRequest().send().wait(f.wait);
  KJ_EXPECT(f.connections == 2);
}

KJ_TEST("idle direct connections expire while active sessions and control links survive") {
  DirectFixture f;
  f.open().getRequest().send().wait(f.wait);
  f.advance(LocalRpc::IDLE_TIMEOUT / 2);
  {
    auto session = f.open();
    session.getRequest().send().wait(f.wait);
    f.advance(LocalRpc::IDLE_TIMEOUT);
    session.getRequest().send().wait(f.wait);
    KJ_EXPECT(f.connections == 1);
  }
  f.advance(LocalRpc::IDLE_TIMEOUT);
  f.open().getRequest().send().wait(f.wait);
  KJ_EXPECT(f.connections == 2);
}

}  // namespace
}  // namespace sandstorm
