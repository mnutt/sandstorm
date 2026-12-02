// The CTest launcher supplies an empty private /var with this grain directory.
#include "backend.h"
#include "util.h"
#include <kj/test.h>
#include <sys/stat.h>
#include <sys/wait.h>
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

KJ_TEST("grain creation holds span connections and release on last reference or disconnect") {
  KJ_REQUIRE(getenv("SANDSTORM_UPGRADE_TEST_PRIVATE_VAR") != nullptr);
  auto io = kj::setupAsyncIo();
  Backend::Client service = kj::heap<BackendImpl>(*io.lowLevelProvider, io.provider->getNetwork(),
      kj::heap<Factory>(), nullptr, nullptr, false, false);
  capnp::TwoPartyServer firstServer(service), secondServer(service);
  auto connect = [](capnp::TwoPartyServer& server) {
    auto pipe = kj::newTwoWayPipe();
    server.accept(kj::mv(pipe.ends[0]));
    return kj::heap<capnp::TwoPartyClient>(*pipe.ends[1]).attach(kj::mv(pipe.ends[1]));
  };
  auto claim = [&](Backend::Client& backend, kj::StringPtr grainId) {
    auto req = backend.tryHoldGrainCreationRequest();
    req.setGrainId(grainId);
    return req.send().wait(io.waitScope);
  };
  auto firstRpc = connect(firstServer);
  auto secondRpc = connect(secondServer);
  auto first = firstRpc->bootstrap().castAs<Backend>();
  auto second = secondRpc->bootstrap().castAs<Backend>();

  auto result = claim(first, "creation-one");
  KJ_REQUIRE(result.hasHold());
  KJ_EXPECT(!claim(first, "creation-one").hasHold());
  KJ_EXPECT(!claim(second, "creation-one").hasHold());
  {
    auto independent = claim(second, "creation-two");
    KJ_REQUIRE(independent.hasHold());
    KJ_EXPECT(!claim(first, "creation-two").hasHold());
  }
  second.pingRequest().send().wait(io.waitScope);  // Flush the release on this connection.
  KJ_EXPECT(claim(first, "creation-two").hasHold());

  firstRpc = nullptr;  // Disconnect while the caller still has the first result.
  firstServer.drain().wait(io.waitScope);
  KJ_EXPECT(claim(second, "creation-one").hasHold());
}

KJ_TEST("a grain creation handle can outlive the backend") {
  KJ_REQUIRE(getenv("SANDSTORM_UPGRADE_TEST_PRIVATE_VAR") != nullptr);
  auto io = kj::setupAsyncIo();
  Handle::Client hold = nullptr;
  {
    Backend::Client service = kj::heap<BackendImpl>(*io.lowLevelProvider, io.provider->getNetwork(),
        kj::heap<Factory>(), nullptr, nullptr, false, false);
    auto req = service.tryHoldGrainCreationRequest();
    req.setGrainId("creation-one");
    auto result = req.send().wait(io.waitScope);
    KJ_REQUIRE(result.hasHold());
    hold = result.getHold();
  }
  hold = nullptr;
}

KJ_TEST("a forked first start keeps its creation reservation across backend replacement") {
  KJ_REQUIRE(getenv("SANDSTORM_UPGRADE_TEST_PRIVATE_VAR") != nullptr);
  auto io = kj::setupAsyncIo();
  auto backend = [&]() -> Backend::Client {
    return kj::heap<BackendImpl>(*io.lowLevelProvider, io.provider->getNetwork(),
        kj::heap<Factory>(), nullptr, nullptr, false, false);
  };
  auto claim = [&](Backend::Client& service) {
    auto req = service.tryHoldGrainCreationRequest();
    req.setGrainId("creation-fork");
    return req.send().wait(io.waitScope);
  };
  int pipeFds[2];
  KJ_SYSCALL(pipe(pipeFds));
  kj::AutoCloseFd reader(pipeFds[0]), writer(pipeFds[1]);
  pid_t child;
  {
    auto original = backend();
    auto reservation = claim(original);
    KJ_REQUIRE(reservation.hasHold());
    KJ_SYSCALL(child = fork());
    if (child == 0) {
      close(writer);
      char byte;
      _exit(read(reader, &byte, 1) == 0 ? 0 : 1);
    }
  }
  auto replacement = backend();
  bool blocked = !claim(replacement).hasHold();
  writer = nullptr;
  int status;
  KJ_SYSCALL(waitpid(child, &status, 0));
  KJ_EXPECT(blocked);
  KJ_EXPECT(WIFEXITED(status) && WEXITSTATUS(status) == 0);
  KJ_EXPECT(claim(replacement).hasHold());
}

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
KJ_TEST("wake release discovers a surviving supervisor before any grain open") {
  KJ_REQUIRE(getenv("SANDSTORM_UPGRADE_TEST_PRIVATE_VAR") != nullptr);
  auto io = kj::setupAsyncIo();
  auto& network = io.provider->getNetwork();
  auto makeBackend = [&]() -> Backend::Client {
    return kj::heap<BackendImpl>(*io.lowLevelProvider, network,
        kj::heap<Factory>(), nullptr, nullptr, false, false);
  };

  class Survivor final: public Supervisor::Server {
  public:
    uint releases = 0;
    uint keepAlives = 0;
    kj::Promise<void> finishWakeLock(FinishWakeLockContext context) override {
      auto p = context.getParams();
      KJ_REQUIRE(p.getId() == 42 && p.getToken() == kj::StringPtr("test-token").asBytes());
      KJ_REQUIRE(p.getCancel());
      ++releases;
      return kj::READY_NOW;
    }
    kj::Promise<void> keepAlive(KeepAliveContext) override {
      ++keepAlives;
      return kj::READY_NOW;
    }
  };

  auto finish = [&](Backend::Client& backend, kj::StringPtr token) {
    auto req = backend.finishWakeLockRequest();
    req.setGrainId("wake-test");
    req.setId(42);
    req.setToken(token.asBytes());
    req.setCancel(true);
    req.send().wait(io.waitScope);
  };
  auto get = [&](Backend::Client& backend) {
    auto req = backend.getGrainRequest();
    req.setGrainId("wake-test");
    return req.send().wait(io.waitScope);
  };
  auto backend = makeBackend();
  finish(backend, "test-token");  // No supervisor and no launch.
  KJ_EXPECT_THROW(DISCONNECTED, get(backend));
  KJ_SYSCALL(mkdir("/var/sandstorm/grains/wake-test", 0700));
  auto addr = network.parseAddress("unix:/var/sandstorm/grains/wake-test/socket").wait(io.waitScope);
  auto listener = addr->listen();
  auto survivor = kj::heap<Survivor>();
  auto& calls = *survivor;
  capnp::TwoPartyServer server{Supervisor::Client(kj::mv(survivor))};
  auto serving = server.listen(*listener).eagerlyEvaluate(nullptr);

  finish(backend, "test-token");
  KJ_EXPECT(calls.releases == 1 && calls.keepAlives == 0);
  KJ_EXPECT_THROW(FAILED, finish(backend, "different-token"));
  KJ_EXPECT(calls.releases == 1);

  // A second fresh backend discovers the same listener via getGrain().
  auto restarted = makeBackend();
  KJ_EXPECT(get(restarted).hasSupervisor());
  KJ_EXPECT(calls.keepAlives == 1);
}

KJ_TEST("backend restart reclaims abandoned files and preserves live upload ownership") {
  KJ_REQUIRE(getenv("SANDSTORM_UPGRADE_TEST_PRIVATE_VAR") != nullptr);
  auto seed = [](kj::StringPtr path) {
    recursivelyCreateParent(path);
    kj::FdOutputStream(raiiOpen(path, O_CREAT | O_WRONLY | O_EXCL)).write("keep", 4);
  };
  auto exists = [](kj::StringPtr path) {
    return access(path.cStr(), F_OK) == 0;
  };
  const auto deleting = "/var/sandstorm/tmp/deleting.123.0"_kj;
  const auto unpacking = "/var/sandstorm/tmp/unpacking.123.0"_kj;
  const auto stage = "/var/sandstorm/tmp/unpacking.Abc123"_kj;
  const auto unrelated = "/var/sandstorm/tmp/other"_kj;
  const auto package = "/var/sandstorm/apps/keep-package"_kj;
  const auto orphan = "/var/sandstorm/apps/lost-package.appid"_kj;
  const auto backup = "/var/sandstorm/backups/archive-id"_kj;
  auto partial = kj::str(backup, ".uploading");
  auto sidecar = kj::str(package, ".appid");
  seed(kj::str(deleting, "/data"));
  seed(kj::str(unpacking, "/data"));
  seed(kj::str(stage, "/package/data"));
  seed(unrelated);
  seed(kj::str(package, "/data"));
  seed(sidecar);
  seed(orphan);
  seed(backup);
  seed(partial);

  auto io = kj::setupAsyncIo();
  Backend::Client service = kj::heap<BackendImpl>(*io.lowLevelProvider,
      io.provider->getNetwork(), kj::heap<Factory>(), nullptr, nullptr, false, false);
  KJ_EXPECT(!exists(deleting) && !exists(unpacking) && !exists(stage) && exists(unrelated));
  KJ_EXPECT(!exists(orphan) && exists(sidecar) && exists(package));
  KJ_EXPECT(!exists(partial) && readAll(backup) == "keep");

  auto removePackage = [&]() {
    auto req = service.deletePackageRequest();
    req.setPackageId("keep-package");
    req.send().wait(io.waitScope);
  };
  removePackage();
  KJ_EXPECT(!exists(sidecar) && !exists(package));
  seed(sidecar);
  removePackage();
  KJ_EXPECT(!exists(sidecar));

  auto upload = [&]() {
    auto req = service.uploadBackupRequest();
    req.setBackupId("archive-id");
    return req.send().wait(io.waitScope).getStream();
  };
  auto removeBackup = [&](kj::StringPtr id) {
    auto req = service.deleteBackupRequest();
    req.setBackupId(id);
    req.send().wait(io.waitScope);
  };
  auto first = upload();
  KJ_EXPECT_THROW(FAILED, upload());
  KJ_EXPECT_THROW(FAILED, removeBackup("archive-id"));
  KJ_EXPECT_THROW(FAILED, removeBackup("archive-id.uploading"));
  KJ_EXPECT(exists(partial) && readAll(backup) == "keep");
  first.doneRequest().send().wait(io.waitScope);
  auto second = upload();
  KJ_EXPECT_THROW(FAILED, first.doneRequest().send().wait(io.waitScope));
  KJ_EXPECT_THROW(FAILED, first.writeRequest().send().wait(io.waitScope));
  first = nullptr;
  KJ_EXPECT(exists(partial));
  auto write = second.writeRequest();
  write.setData("replacement"_kj.asBytes());
  write.send().wait(io.waitScope);
  second.doneRequest().send().wait(io.waitScope);
  KJ_EXPECT(!exists(partial) && readAll(backup) == "replacement");
  removeBackup("archive-id");
  KJ_EXPECT(!exists(backup));
}

}  // namespace
}  // namespace sandstorm
