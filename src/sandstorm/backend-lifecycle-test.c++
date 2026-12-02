// The CTest launcher supplies a private /var. The same executable acts as
// the backend's archiver so the test can control exactly when it completes.
#include "backend.h"
#include <capnp/serialize.h>
#include "util.h"
#include <kj/debug.h>

namespace sandstorm {
namespace {

void writeFile(kj::StringPtr path, kj::StringPtr value) {
  kj::FdOutputStream(raiiOpen(path, O_CREAT | O_WRONLY | O_TRUNC)).write(value.begin(), value.size());
}

class Survivor final: public Supervisor::Server {
public:
  explicit Survivor(kj::StringPtr dir): dir(dir) {}
  kj::Promise<void> shutdown(ShutdownContext) override {
    KJ_REQUIRE(access(dir.cStr(), F_OK) == 0, "deleted before shutdown");
    ++stops;
    return KJ_EXCEPTION(DISCONNECTED, "supervisor shut down");
  }
  kj::Promise<void> keepAlive(KeepAliveContext) override {
    ++starts;
    return kj::READY_NOW;
  }
  uint stops = 0;
  uint starts = 0;
private:
  kj::StringPtr dir;
};

void testLifecycle(kj::AsyncIoContext& io, kj::StringPtr operation) {
  auto id = kj::str("fixture-", operation);
  auto dir = kj::str("/var/sandstorm/grains/", id);
  KJ_SYSCALL(mkdir(dir.cStr(), 0700));
  auto& network = io.provider->getNetwork();
  auto addr = network.parseAddress(kj::str("unix:", dir, "/socket")).wait(io.waitScope);
  auto listener = addr->listen();
  auto survivor = kj::heap<Survivor>(dir);
  auto& calls = *survivor;
  capnp::TwoPartyServer server{Supervisor::Client(kj::mv(survivor))};
  auto serving = server.listen(*listener).eagerlyEvaluate(nullptr);

  auto group = kj::str("/var/test-cgroups/", id);
  auto freeze = kj::str(group, "/cgroup.freeze");
  auto events = kj::str(group, "/cgroup.events");
  kj::Maybe<Cgroup> cgroup;
  if (operation == "backup") {
    recursivelyCreateParent(freeze);
    writeFile(freeze, "0");
    writeFile(events, "frozen 0\n");
    cgroup = Cgroup("/var/test-cgroups");
  }
  Backend::Client backend = kj::heap<BackendImpl>(*io.lowLevelProvider, network,
      SandstormCoreFactory::Client(nullptr), kj::mv(cgroup), nullptr, false, false);
  auto remove = [&]() {
    auto req = backend.deleteGrainRequest();
    req.setGrainId(id);
    return req.send().ignoreResult();
  };
  if (operation == "shutdown") {
    auto req = backend.shutdownGrainRequest();
    req.setGrainId(id);
    req.send().wait(io.waitScope);
    KJ_REQUIRE(calls.stops == 1 && access(dir.cStr(), F_OK) == 0);
  } else if (operation == "delete") {
    remove().wait(io.waitScope);
    KJ_REQUIRE(calls.stops == 1 && access(dir.cStr(), F_OK) < 0 && errno == ENOENT);
  } else {
    auto req = backend.backupGrainRequest();
    req.setGrainId(id);
    req.setBackupId("test-backup");
    auto backup = req.send().ignoreResult();
    auto& timer = io.provider->getTimer();
    while (readAll(freeze) != "1") timer.afterDelay(5 * kj::MILLISECONDS).wait(io.waitScope);
    auto archive = "/var/sandstorm/backups/test-backup"_kj;
    KJ_REQUIRE(access(archive.cStr(), F_OK) < 0 && errno == ENOENT);
    writeFile(events, "frozen 1\n");
    while (access(archive.cStr(), F_OK) < 0) timer.afterDelay(5 * kj::MILLISECONDS).wait(io.waitScope);

    auto second = backend.backupGrainRequest();
    second.setGrainId(id);
    second.setBackupId("test-failure");
    auto failedBackup = second.send().ignoreResult();
    auto start = backend.startGrainRequest();
    start.setGrainId(id);
    start.setPackageId("fixture-package");
    auto started = start.send().ignoreResult();
    auto deleted = remove();
    backend.pingRequest().send().wait(io.waitScope);
    KJ_REQUIRE(!backup.poll(io.waitScope) && !started.poll(io.waitScope) && !deleted.poll(io.waitScope));
    KJ_REQUIRE(readAll(freeze) == "1" && calls.starts == 0 && calls.stops == 0);
    KJ_REQUIRE(access("/var/sandstorm/backups/test-failure", F_OK) < 0 && errno == ENOENT);
    writeFile("/var/archive-release", "");
    backup.wait(io.waitScope);
    auto error = kj::runCatchingExceptions([&]() { failedBackup.wait(io.waitScope); });
    KJ_REQUIRE(strstr(KJ_REQUIRE_NONNULL(error).getDescription().cStr(), "child process failed") != nullptr);
    started.wait(io.waitScope);
    deleted.wait(io.waitScope);
    KJ_REQUIRE(readAll(freeze) == "0" && calls.starts == 1 && calls.stops == 1);
    KJ_SYSCALL(unlink(freeze.cStr()));
    KJ_SYSCALL(unlink(events.cStr()));
  }
}

class Admission final: public Backend::BackupAdmission::Server {
public:
  Admission(kj::Own<kj::PromiseFulfiller<void>> entered, kj::Promise<void> decision)
      : entered(kj::mv(entered)), decision(kj::mv(decision)) {}
  kj::Promise<void> admit(AdmitContext) override {
    entered->fulfill();
    return kj::mv(decision);
  }
private:
  kj::Own<kj::PromiseFulfiller<void>> entered;
  kj::Promise<void> decision;
};

void testAdmission(kj::AsyncIoContext& io) {
  Backend::Client backend = kj::heap<BackendImpl>(*io.lowLevelProvider, io.provider->getNetwork(),
      SandstormCoreFactory::Client(nullptr), nullptr, nullptr, false, false);
  auto checked = [&]() {
    auto req = backend.backupGrainCheckedRequest();
    req.setGrainId("checked-grain");
    req.setBackupId("checked-backup");
    return req;
  };
  auto archive = "/var/sandstorm/backups/checked-backup"_kj;
  KJ_REQUIRE(kj::runCatchingExceptions([&]() { checked().send().wait(io.waitScope); }) != nullptr);
  KJ_SYSCALL(unlink("/var/archive-release"));
  for (bool allow: {false, true}) {
    auto entered = kj::newPromiseAndFulfiller<void>();
    auto decision = kj::newPromiseAndFulfiller<void>();
    auto req = checked();
    req.setAdmission(kj::heap<Admission>(kj::mv(entered.fulfiller), kj::mv(decision.promise)));
    auto create = req.send().ignoreResult();
    entered.promise.wait(io.waitScope);
    auto remove = backend.deleteBackupRequest();
    remove.setBackupId("checked-backup");
    auto deleted = remove.send().ignoreResult();
    backend.pingRequest().send().wait(io.waitScope);
    KJ_REQUIRE(!deleted.poll(io.waitScope) && access(archive.cStr(), F_OK) < 0 && errno == ENOENT);
    if (allow) {
      decision.fulfiller->fulfill();
      while (access(archive.cStr(), F_OK) < 0) {
        io.provider->getTimer().afterDelay(5 * kj::MILLISECONDS).wait(io.waitScope);
      }
      KJ_REQUIRE(!deleted.poll(io.waitScope));
      writeFile("/var/archive-release", "");
      create.wait(io.waitScope);
    } else {
      decision.fulfiller->reject(KJ_EXCEPTION(FAILED, "revoked backup"));
      auto error = kj::runCatchingExceptions([&]() { create.wait(io.waitScope); });
      KJ_REQUIRE(strstr(KJ_REQUIRE_NONNULL(error).getDescription().cStr(), "revoked backup") != nullptr);
    }
    deleted.wait(io.waitScope);
    KJ_REQUIRE(access(archive.cStr(), F_OK) < 0 && errno == ENOENT);
  }
}

// Keep the fake unpacker blocked on stdin until the test releases the stream with done().
int unpackForTest(int argc, char** argv) {
  KJ_REQUIRE(argc == 4 && kj::StringPtr(argv[1]) == "unpack");
  sandstorm::readAll(STDIN_FILENO);
  KJ_SYSCALL(mkdir(argv[3], 0700));
  capnp::MallocMessageBuilder message;
  message.initRoot<spk::Manifest>();
  capnp::writeMessageToFd(raiiOpen(kj::str(argv[3], "/sandstorm-manifest"),
                                   O_CREAT | O_WRONLY | O_EXCL), message);
  kj::FdOutputStream(STDOUT_FILENO).write("fixture", 7);
  return 0;
}

void testPackageDeletion(kj::AsyncIoContext& io) {
  Backend::Client backend = kj::heap<BackendImpl>(*io.lowLevelProvider, io.provider->getNetwork(),
      SandstormCoreFactory::Client(nullptr), nullptr, nullptr, false, false);
  auto create = [&]() {
    return backend.installPackageRequest().send().wait(io.waitScope).getStream();
  };
  auto bind = [&](Backend::PackageUploadStream::Client& stream, kj::StringPtr id) {
    auto req = stream.bindPackageRequest();
    req.setPackageId(id);
    req.send().wait(io.waitScope);
  };
  auto save = [](Backend::PackageUploadStream::Client& stream, kj::StringPtr id) {
    auto req = stream.saveAsRequest();
    req.setPackageId(id);
    return req.send().ignoreResult();
  };
  auto expectDeleted = [&](kj::Promise<void> save) {
    auto error = kj::runCatchingExceptions([&]() { save.wait(io.waitScope); });
    KJ_REQUIRE(strstr(KJ_REQUIRE_NONNULL(error).getDescription().cStr(),
                      "package deleted before publication") != nullptr);
  };
  KJ_SYSCALL(mkdir("/var/sandstorm/apps", 0700));
  auto id = "removed-package"_kj;
  auto inFlight = create();
  auto delayed = create();
  auto unrelated = create();
  bind(delayed, id);
  bind(unrelated, "other-package");
  auto pending = save(inFlight, id);
  KJ_REQUIRE(!pending.poll(io.waitScope));
  auto remove = backend.deletePackageRequest();
  remove.setPackageId(id);
  remove.send().wait(io.waitScope);

  inFlight.doneRequest().send().wait(io.waitScope);
  expectDeleted(kj::mv(pending));
  delayed.doneRequest().send().wait(io.waitScope);
  expectDeleted(save(delayed, id));
  KJ_REQUIRE(listDirectory("/var/sandstorm/apps").size() == 0);
  unrelated.doneRequest().send().wait(io.waitScope);
  save(unrelated, "other-package").wait(io.waitScope);
  auto fresh = create();
  fresh.doneRequest().send().wait(io.waitScope);
  save(fresh, id).wait(io.waitScope);
  KJ_REQUIRE(readAll("/var/sandstorm/apps/removed-package.appid") == "fixture");
}

}  // namespace
}  // namespace sandstorm

int main(int argc, char** argv) {
  KJ_REQUIRE(getenv("SANDSTORM_BACKEND_TEST_PRIVATE_VAR") != nullptr);
  alarm(15);
  if (kj::StringPtr(argv[0]) == "spk") return sandstorm::unpackForTest(argc, argv);
  if (kj::StringPtr(argv[0]) == "backup") {
    KJ_REQUIRE(argc == 3);
    auto metadata = sandstorm::readAll(STDIN_FILENO);
    KJ_REQUIRE(metadata.size() != 0);
    sandstorm::writeFile(argv[1], "started");
    while (access("/var/archive-release", F_OK) < 0) usleep(5000);
    if (kj::StringPtr(argv[1]).endsWith("/test-failure")) return 1;
  } else {
    auto io = kj::setupAsyncIo();
    for (auto operation: {"shutdown", "delete", "backup"}) sandstorm::testLifecycle(io, operation);
    sandstorm::testAdmission(io);
    sandstorm::testPackageDeletion(io);
  }
  return 0;
}
