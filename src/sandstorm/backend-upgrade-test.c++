// The CTest launcher supplies an empty private /var with this grain directory.
#include "backend.h"
#include <kj/test.h>
#include <sys/stat.h>
#include <unistd.h>

namespace sandstorm {
namespace {

class Core final: public SandstormCore::Server {
public:
  kj::Promise<void> reportGrainSize(ReportGrainSizeContext) override { return kj::READY_NOW; }
};
class Factory final: public SandstormCoreFactory::Server {
public:
  kj::Promise<void> getSandstormCore(GetSandstormCoreContext context) override {
    context.getResults().setCore(kj::heap<Core>());
    return kj::READY_NOW;
  }
};

class TestSupervisor final: public Supervisor::Server {
public:
  explicit TestSupervisor(uint& stops): stops(stops) {}
  kj::Promise<void> keepAlive(KeepAliveContext) override { return kj::READY_NOW; }
  kj::Promise<void> shutdown(ShutdownContext) override {
    ++stops;
    return KJ_EXCEPTION(DISCONNECTED, "test supervisor stopped");
  }
private:
  uint& stops;
};

KJ_TEST("upgrade pins a surviving supervisor and fences delayed starts across backend restarts") {
  KJ_REQUIRE(getenv("SANDSTORM_UPGRADE_TEST_PRIVATE_VAR") != nullptr);
  auto io = kj::setupAsyncIo();
  auto& network = io.provider->getNetwork();
  auto makeBackend = [&]() {
    Backend::Client service = kj::heap<BackendImpl>(*io.lowLevelProvider, network,
        kj::heap<Factory>(), nullptr, nullptr, false, false);
    auto server = kj::heap<capnp::TwoPartyServer>(service);
    auto pipe = kj::newTwoWayPipe();
    server->accept(kj::mv(pipe.ends[0]));
    auto rpc = kj::heap<capnp::TwoPartyClient>(*pipe.ends[1])
        .attach(kj::mv(pipe.ends[1]), kj::mv(server));
    return rpc;
  };
  auto pin = [&](Backend::Client backend, uint32_t generation) {
    auto req = backend.pinGrainShutdownRequest();
    req.setGrainId("upgrade-test");
    req.setGeneration(generation);
    return req.send().wait(io.waitScope);
  };
  auto start = [&](Backend::Client backend, uint32_t generation, bool dev, bool isNew = false) {
    auto req = backend.startGrainRequest();
    req.setGrainId("upgrade-test");
    req.setPackageId(dev ? "dev-package" : "test-package");
    req.setDevMode(dev);
    req.setIsNew(isNew);
    req.setGeneration(generation);
    return req.send().wait(io.waitScope);
  };
  {
    auto rpc = makeBackend();
    auto backend = rpc->bootstrap().castAs<Backend>();
    // Meteor has published its row but its first start has yet to create the
    // directory. Recovery must retain the obligation across this interval.
    KJ_EXPECT_THROW(FAILED, pin(backend, 2));
    KJ_SYSCALL(mkdir("/var/sandstorm/grains/upgrade-test", 0700));
    KJ_EXPECT(!pin(backend, 2).hasTarget());
    KJ_EXPECT_THROW_MESSAGE("stale grain launch", start(backend, 0, false, true));
    // The isolated namespace has no /sandstorm executable. A failed startup
    // must unregister itself so the next recovery can acknowledge inactivity.
    KJ_EXPECT_THROW(DISCONNECTED, start(backend, 2, false));
    KJ_EXPECT(!pin(backend, 2).hasTarget());
    KJ_EXPECT(!pin(backend, 1).hasTarget());  // superseded work cannot lower the floor
  }

  auto rpc = makeBackend();
  auto backend = rpc->bootstrap().castAs<Backend>();
  KJ_EXPECT_THROW_MESSAGE("stale grain launch", start(backend, 0, false));
  KJ_EXPECT_THROW_MESSAGE("stale grain launch", start(backend, 1, true));

  auto addr = network.parseAddress("unix:/var/sandstorm/grains/upgrade-test/socket")
      .wait(io.waitScope);
  auto listener = addr->listen();
  uint stops = 0;
  auto old = pin(backend, 2).getTarget();
  auto stream = listener->accept().wait(io.waitScope);
  auto orphan = kj::heap<capnp::TwoPartyClient>(*stream,
      Supervisor::Client(kj::heap<TestSupervisor>(stops)), capnp::rpc::twoparty::Side::SERVER)
      .attach(kj::mv(stream));
  // Accepting a connection also redirects the orphan's SandstormCore.
  // Check the client bootstrap before any keepAlive() supplies another core.
  orphan->bootstrap().castAs<SandstormCore>().reportGrainSizeRequest().send().wait(io.waitScope);
  KJ_EXPECT(start(backend, 2, true).hasSupervisor());
  KJ_EXPECT(start(backend, 2, false).hasSupervisor());
  old.stopRequest().send().wait(io.waitScope);
  KJ_EXPECT(stops == 1);

  // Tear down the old connection, then put another supervisor on the same socket.
  orphan = nullptr;
  capnp::TwoPartyServer replacement{Supervisor::Client(kj::heap<TestSupervisor>(stops))};
  auto serveReplacement = replacement.listen(*listener).eagerlyEvaluate(nullptr);
  old.stopRequest().send().wait(io.waitScope);
  auto fresh = pin(backend, 3).getTarget();
  fresh.stopRequest().send().wait(io.waitScope);
  KJ_EXPECT(stops == 2);
}
}  // namespace
}  // namespace sandstorm
