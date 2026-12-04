// Sandstorm - Personal Cloud Sandbox
// Copyright (c) 2015 Sandstorm Development Group, Inc. and contributors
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

#include "backend.h"
#include "backup.h"
#include <kj/debug.h>
#include "util.h"
#include "spk.h"
#include <capnp/serialize.h>
#include <capnp/serialize-async.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <stdio.h>  // rename()

namespace sandstorm {

static constexpr kj::StringPtr SERVER_RUNTIME = "classic"_kj;

static kj::StringPtr validateId(kj::StringPtr id) {
  KJ_REQUIRE(id.size() >= 8 && !id.startsWith(".") && id.findFirst('/') == nullptr &&
             id.findFirst('\0') == nullptr, id);
  return id;
}

static kj::StringPtr validateBackupId(kj::StringPtr id) {
  KJ_REQUIRE(!id.endsWith(".uploading"), "reserved backup staging name", id);
  return validateId(id);
}

static kj::StringPtr validatePackageId(kj::StringPtr id) {
  KJ_REQUIRE(!id.endsWith(".appid"), "reserved package sidecar name", id);
  return validateId(id);
}

static bool pathExists(kj::StringPtr path) {
  struct stat st;
  KJ_SYSCALL_HANDLE_ERRORS(lstat(path.cStr(), &st)) {
    case ENOENT: return false;
    default: KJ_FAIL_SYSCALL("lstat", error, path);
  }
  return true;
}

static void tryRecursivelyDelete(kj::StringPtr path) {
  KJ_REQUIRE(!path.endsWith("/"),
      "refusing to recursively delete directory name with trailing / to reduce risk of "
      "catastrophic empty-string bugs");
  static uint counter = 0;
  kj::String tmpPath;

  while (true) {
    tmpPath = kj::str("/var/sandstorm/tmp/deleting.", time(nullptr), ".", counter++);
    if (pathExists(tmpPath)) continue;  // A previous backend may have left this name.
    if (rename(path.cStr(), tmpPath.cStr()) == 0) break;
    int error = errno;
    if (error == ENOENT && !pathExists(path)) {
      return;
    } else if (error != EINTR) {
      KJ_FAIL_SYSCALL("rename(path, tmpPath)", error, path, tmpPath);
    }
  }

  recursivelyDelete(tmpPath);
}

static void unlinkIfPresent(kj::StringPtr path) {
  KJ_SYSCALL_HANDLE_ERRORS(unlink(path.cStr())) {
    case ENOENT: break;
    default: KJ_FAIL_SYSCALL("unlink", error, path);
  }
}

static void deletePackageFiles(kj::StringPtr path) {
  tryRecursivelyDelete(path);
  unlinkIfPresent(kj::str(path, ".appid"));
}

template <typename Func>
static void recoverDirectory(kj::StringPtr directory, Func recover) {
  KJ_IF_MAYBE(fd, raiiOpenIfExists(directory, O_DIRECTORY | O_RDONLY | O_CLOEXEC)) {
    for (auto& name: listDirectoryFd(*fd)) {
      KJ_IF_MAYBE(e, kj::runCatchingExceptions([&]() { recover(name); })) {
        KJ_LOG(ERROR, directory, name, *e);
      }
    }
  }
}

// The server monitor starts one backend for this store. Run before exporting its first
// capability, while no stream can own an upload or publish a package sidecar.
static void recoverBackendFiles() {
  recoverDirectory("/var/sandstorm/tmp", [](kj::StringPtr name) {
    auto path = kj::str("/var/sandstorm/tmp/", name);
    if (name.startsWith("deleting.")) {
      recursivelyDelete(path);
    } else if (name.startsWith("unpacking.")) {
      // Detach the name before walking the tree in case an orphan unpacker is exiting.
      tryRecursivelyDelete(path);
    }
  });
  recoverDirectory("/var/sandstorm/apps", [](kj::StringPtr name) {
    if (name.endsWith(".appid")) {
      auto path = kj::str("/var/sandstorm/apps/", name.slice(0, name.size() - 6));
      if (!pathExists(path)) unlinkIfPresent(kj::str(path, ".appid"));
    }
  });
  recoverDirectory("/var/sandstorm/backups", [](kj::StringPtr name) {
    if (name.endsWith(".uploading")) unlinkIfPresent(kj::str("/var/sandstorm/backups/", name));
  });
}

BackendImpl::BackendImpl(
  kj::LowLevelAsyncIoProvider& ioProvider,
  kj::Network& network,
  SandstormCoreFactory::Client&& sandstormCoreFactory,
  kj::Maybe<Cgroup>&& cgroup,
  kj::Maybe<uid_t> sandboxUid,
  bool useExperimentalSeccompFilter,
  bool logSeccompViolations, bool nativeNetwork)
    : ioProvider(ioProvider), network(network), coreFactory(kj::mv(sandstormCoreFactory)),
      nativeNetwork(nativeNetwork), sandboxUid(sandboxUid),
      cgroup(kj::mv(cgroup)),
      useExperimentalSeccompFilter(useExperimentalSeccompFilter),
      logSeccompViolations(logSeccompViolations),
      tasks(*this) {
  recoverBackendFiles();
  KJ_IF_MAYBE(groups, this->cgroup) {
    tasks.add(kj::evalNow([this, groups]() {
      return groups->recoverBackupFreezes(this->ioProvider.getTimer());
    }));
  }
}

kj::Promise<void> BackendImpl::admitNotificationHandle(AdmitNotificationHandleContext context) {
  auto req = driverSource().admitNotificationHandleRequest();
  req.setClaim(context.getParams().getClaim());
  return req.send().then([context](auto result) mutable {
    context.getResults().setHandle(result.getHandle());
  });
}

kj::Promise<void> BackendImpl::claimedNotificationHandle(ClaimedNotificationHandleContext context) {
  auto req = driverSource().claimedNotificationHandleRequest();
  req.setSaveTemplate(context.getParams().getSaveTemplate());
  return req.send().then([context](auto result) mutable {
    context.getResults().setHandle(result.getHandle());
  });
}

// The supervisor binds the grain ID here. Applications supply only the opaque
// token. Ordinary core calls retain their original target and pipelining.
class BackendImpl::GrainCore final: public capnp::Capability::Server {
public:
  GrainCore(BackendImpl& backend, kj::StringPtr grainId)
      : backend(backend), grainId(kj::str(grainId)) {}
  DispatchCallResult dispatchCall(uint64_t interfaceId, uint16_t methodId,
      capnp::CallContext<capnp::AnyPointer, capnp::AnyPointer> context) override {
    auto params = context.getParams();
    if (interfaceId == capnp::typeId<SandstormCore>() && methodId == 3) {
      auto req = backend.driverSource().dropDriverRequest();
      req.setGrainId(grainId);
      req.setToken(params.getAs<SandstormCore::DropParams>().getToken());
      return {req.send().ignoreResult(), false};
    }
    if (interfaceId == capnp::typeId<SandstormCore>() && methodId == 0) {
      auto req = backend.driverSource().restoreDriverRequest();
      req.setGrainId(grainId);
      req.setToken(params.getAs<SandstormCore::RestoreParams>().getToken());
      return {req.send().then([this, context](auto response) mutable -> kj::Promise<void> {
        if (response.getRequiresLegacyDriver()) {
          auto params = context.getParams();
          auto restore = legacyCore().typelessRequest(capnp::typeId<SandstormCore>(), 0,
                                                      params.targetSize());
          restore.set(params);
          return context.tailCall(kj::mv(restore));
        }
        context.getResults().initAs<SandstormCore::RestoreResults>().setCap(response.getCap());
        return kj::READY_NOW;
      }), false};
    }
    if (interfaceId == capnp::typeId<SandstormCore>() && methodId == 1) {
      auto save = params.getAs<SandstormCore::MakeTokenParams>();
      auto req = backend.driverSource().makeObjectTokenRequest();
      req.setGrainId(grainId);
      req.setRef(save.getRef());
      req.setOwner(save.getOwner());
      req.setRequirements(save.getRequirements());
      return {req.send().then([context](auto response) mutable {
        context.getResults().initAs<SandstormCore::MakeTokenResults>().setToken(response.getToken());
      }), false};
    }
    if (interfaceId == capnp::typeId<SandstormCore>() && methodId == 2) {
      auto req = backend.driverSource().wakeLocksRequest();
      req.setGrainId(grainId);
      context.getResults().initAs<SandstormCore::GetOwnerNotificationTargetResults>()
          .setWakeLocks(req.send().getRegistrar());
      return {kj::READY_NOW, false};
    }
    if (interfaceId == capnp::typeId<SandstormCore>() && methodId == 7) {
      auto req = backend.driverSource().backgroundActivityRequest();
      req.setGrainId(grainId);
      auto activity = params.getAs<SandstormCore::BackgroundActivityParams>();
      req.setGeneration(activity.getGeneration());
      if (activity.hasView()) req.setView(activity.getView());
      req.setEvent(activity.getEvent());
      return {req.send().ignoreResult(), false};
    }
    if (interfaceId == capnp::typeId<SandstormCore>() && methodId == 8) {
      auto req = backend.driverSource().reportGrainSizeRequest();
      req.setGrainId(grainId);
      req.setBytes(params.getAs<SandstormCore::ReportGrainSizeParams>().getBytes());
      return {req.send().ignoreResult(), false};
    }
    if (interfaceId == capnp::typeId<SandstormCore>() && methodId == 9) {
      auto req = backend.driverSource().getIdentityIdRequest();
      req.setGrainId(grainId);
      req.setIdentity(params.getAs<SandstormCore::GetIdentityIdParams>().getIdentity());
      return {req.send().then([context](auto response) mutable {
        context.getResults().initAs<SandstormCore::GetIdentityIdResults>().setId(response.getId());
      }), false};
    }
    if (interfaceId == capnp::typeId<SandstormCore>() && methodId == 10) {
      auto req = backend.driverSource().scheduleRequest();
      req.setGrainId(grainId);
      req.setJob(params.getAs<ScheduledJob>());
      return {req.send().ignoreResult(), false};
    }
    auto req = legacyCore().typelessRequest(interfaceId, methodId, params.targetSize());
    req.set(params);
    return {context.tailCall(kj::mv(req)), false};
  }
private:
  SandstormCore::Client& legacyCore() {
    if (legacy == nullptr) legacy = backend.legacyCoreForGrain(grainId);
    return KJ_ASSERT_NONNULL(legacy);
  }

  BackendImpl& backend;
  kj::String grainId;
  kj::Maybe<SandstormCore::Client> legacy;
};

SandstormCore::Client BackendImpl::coreForGrain(kj::StringPtr grainId) {
  if (!nativeNetwork) return legacyCoreForGrain(grainId);
  return capnp::Capability::Client(kj::heap<GrainCore>(*this, grainId)).castAs<SandstormCore>();
}

SandstormCore::Client BackendImpl::legacyCoreForGrain(kj::StringPtr grainId) {
  auto req = coreFactory.getSandstormCoreRequest();
  req.setGrainId(grainId);
  return req.send().getCore();
}

TlsKeySource::Client BackendImpl::driverSource() {
  KJ_IF_MAYBE(existing, source) { return *existing; }
  TlsKeySource::Client connecting(network.parseAddress("unix:/var/sandstorm/socket/rust-shell-tls")
      .then([](kj::Own<kj::NetworkAddress> addr) {
        return addr->connect().attach(kj::mv(addr));
      }).then([this](kj::Own<kj::AsyncIoStream> stream) {
        auto rpc = kj::heap<capnp::TwoPartyClient>(*stream).attach(kj::mv(stream));
        auto cap = rpc->bootstrap().castAs<TlsKeySource>();
        auto disconnected = rpc->onDisconnect().then([this]() { source = nullptr; });
        tasks.add(disconnected.attach(kj::mv(rpc)));
        return cap;
      }).catch_([this](kj::Exception&& e) -> kj::Promise<TlsKeySource::Client> {
        source = nullptr;
        return kj::mv(e);
      }));
  source = kj::cp(connecting);
  return connecting;
}

void BackendImpl::taskFailed(kj::Exception&& exception) {
  KJ_LOG(ERROR, exception);
}

// =======================================================================================

// The grain directory is private to the supervisor. The app and the backup
// format only see its sandbox subdirectory. Store the generation here so a
// delayed start cannot resurrect the old package after a backend restart.
static void requireLaunchGeneration(kj::StringPtr grainId, uint32_t generation) {
  auto path = kj::str("/var/sandstorm/grains/", grainId, "/upgrade-generation");
  KJ_IF_MAYBE(file, raiiOpenIfExists(path, O_RDONLY | O_NOFOLLOW)) {
    KJ_REQUIRE(generation >= sandstorm::readAll(*file).parseAs<uint32_t>(), "stale grain launch");
  }
}

static void advanceLaunchGeneration(kj::StringPtr grainId, uint32_t generation) {
  auto path = kj::str("/var/sandstorm/grains/", grainId);
  // Meteor publishes the row before its asynchronous first start creates the
  // directory. Leave the Mongo obligation pending until that start can be fenced.
  auto dir = kj::newDiskDirectory(raiiOpen(path, O_RDONLY | O_DIRECTORY));
  auto field = kj::Path::parse("upgrade-generation");
  KJ_IF_MAYBE(file, dir->tryOpenFile(field)) {
    if ((*file)->readAllText().parseAs<uint32_t>() >= generation) {
      // A previous attempt may have renamed the file but failed to sync the directory.
      dir->sync();
      return;
    }
  }
  auto replacement = dir->replaceFile(field, kj::WriteMode::CREATE | kj::WriteMode::MODIFY);
  replacement->get().writeAll(kj::str(generation));
  replacement->get().sync();
  replacement->commit();
  dir->sync();
}

kj::Promise<Supervisor::Client> BackendImpl::bootGrain(
    kj::StringPtr grainId, kj::StringPtr packageId,
    spk::Manifest::Command::Reader command, bool isNew, bool devMode, bool mountProc,
    uint32_t generation, bool isRetry, int creationFd) {
  requireLaunchGeneration(grainId, generation);
  auto iter = supervisors.find(grainId.cStr());
  if (iter != supervisors.end()) {
    KJ_REQUIRE(!isNew, "new grain matched existing grainId");

    // Supervisor for this grain is already running. Join that.
    return iter->second.addBranch()
        .then([=](Supervisor::Client&& client) mutable {
      // We should send a keepAlive() to make sure the supervisor is still up. We should also
      // send a new SandstormCore capability in case the front-end has restarted.
      auto keepAliveReq = client.keepAliveRequest();
      keepAliveReq.setCore(coreForGrain(grainId));
      auto promise = keepAliveReq.send();
      return promise.then([KJ_MVCAP(client)](auto) mutable -> kj::Promise<Supervisor::Client> {
        // Success.
        return kj::mv(client);
      }, [=](kj::Exception&& exception) mutable -> kj::Promise<Supervisor::Client> {
        // Exception?
        if (exception.getType() == kj::Exception::Type::DISCONNECTED) {
          // Oops, disconnected. onDisconnect() should have already fired causing the RunningGrain
          // to unregister itself. Give it an extra turn using evalLater() just in case, then
          // re-run.
          KJ_ASSERT(!isRetry, "retry supervisor startup logic failed");
          return kj::evalLater([=]() mutable {
            return bootGrain(grainId, packageId, command, isNew, devMode, mountProc, generation, true, creationFd);
          });
        } else {
          return kj::mv(exception);
        }
      });
    });
  }

  // Grain is not currently running, so let's start it.
  kj::Own<kj::AsyncInputStream> stdoutPipe;
  kj::Vector<kj::String> argv;

  argv.add(kj::heapString("supervisor"));
  argv.add(kj::heapString("--generation"));
  argv.add(kj::str(generation));

  KJ_IF_MAYBE(u, sandboxUid) {
    argv.add(kj::heapString("--uid"));
    argv.add(kj::str(*u));
  }

  if (isNew) {
    argv.add(kj::heapString("-n"));
    if (creationFd >= 0) argv.add(kj::heapString("--creation-lock"));
  }

  if (devMode) {
    argv.add(kj::heapString("--dev"));

    if (mountProc) {
      argv.add(kj::heapString("--proc"));
    }
  }

  if (useExperimentalSeccompFilter) {
    argv.add(kj::heapString("--use-experimental-seccomp-filter"));
  }

  if (logSeccompViolations) {
    argv.add(kj::heapString("--log-seccomp-violations"));
  }

  for (auto env: command.getEnviron()) {
    argv.add(kj::str("-e", env.getKey(), "=", env.getValue()));
  }
  argv.add(kj::str("-eSERVER_RUNTIME=", SERVER_RUNTIME));

  argv.add(kj::heapString(packageId));
  argv.add(kj::heapString(grainId));

  argv.add(kj::heapString("--"));

  if (command.hasDeprecatedExecutablePath()) {
    argv.add(kj::heapString(command.getDeprecatedExecutablePath()));
  }
  for (auto arg: command.getArgv()) {
    argv.add(kj::heapString(arg));
  }

  Subprocess::Options options(KJ_MAP(a, argv) -> const kj::StringPtr { return a; });
  options.executable = "/sandstorm";
  if (creationFd >= 0) options.moreFds = kj::arrayPtr(&creationFd, 1);

  if (sandboxUid != nullptr) {
    // Supervisor must run as root since user namespaces are not available.
    options.uid = uid_t(0);
  }

  int pipefds[2];
  KJ_SYSCALL(pipe2(pipefds, O_CLOEXEC));
  kj::AutoCloseFd stdoutOut(pipefds[1]);
  stdoutPipe = ioProvider.wrapInputFd(pipefds[0],
      kj::LowLevelAsyncIoProvider::TAKE_OWNERSHIP |
      kj::LowLevelAsyncIoProvider::ALREADY_CLOEXEC);
  options.stdout = stdoutOut;
  Subprocess process(kj::mv(options));

  // Wait until supervisor prints something on stdout, indicating that it is ready.
  static byte dummy[256];
  auto promise = stdoutPipe->read(dummy, 1, sizeof(dummy));

  // Meanwhile parse the socket address.
  auto addressPromise =
      network.parseAddress(kj::str("unix:/var/sandstorm/grains/", grainId, "/socket"));

  // When both of those are done, connect to the address, and move the
  // supervisor into a cgroup.
  auto finalPromise = promise
      .then([KJ_MVCAP(addressPromise)](size_t n) mutable {
    return kj::mv(addressPromise);
  }).then([](kj::Own<kj::NetworkAddress>&& address) {
    return address->connect();
  }).then([this,KJ_MVCAP(stdoutPipe),KJ_MVCAP(process),grainId = kj::heapString(grainId)]
          (kj::Own<kj::AsyncIoStream>&& connection) mutable {

    KJ_IF_MAYBE(cg, cgroup) {
      cg->getOrMakeChild(grainId)
          .addPid(process.getPid());
    }

    // Connected. Create the RunningGrain and fulfill promises.
    auto ignorePromise = ignoreAll(*stdoutPipe);
    tasks.add(ignorePromise.attach(kj::mv(stdoutPipe)));

    auto core = coreForGrain(grainId);
    auto grain = kj::heap<RunningGrain>(*this, kj::mv(grainId), kj::mv(connection), kj::mv(core));
    auto client = grain->getSupervisor();
    tasks.add(grain->onDisconnect().attach(kj::mv(grain), kj::mv(process)));
    return client;
  }).fork();

  // Add the promise to our map.
  auto result = finalPromise.addBranch();
  tasks.add(finalPromise.addBranch().then([](Supervisor::Client) {},
      [this, id = std::string(grainId.cStr())](kj::Exception&&) { supervisors.erase(id); }));
  KJ_ASSERT(supervisors.emplace(grainId.cStr(), kj::mv(finalPromise)).second);
  return result;
}

kj::Promise<void> BackendImpl::ignoreAll(kj::AsyncInputStream& input) {
  static byte dummy[256];
  return input.tryRead(dummy, sizeof(dummy), sizeof(dummy))
      .then([&input](size_t n) -> kj::Promise<void> {
    if (n < sizeof(dummy)) {
      return kj::READY_NOW;
    } else {
      return ignoreAll(input);
    }
  });
}

kj::Promise<kj::String> BackendImpl::readAll(kj::AsyncInputStream& input, kj::Vector<char> soFar) {
  soFar.resize(soFar.size() + 4096);
  return input.tryRead(soFar.end() - 4096, 4096, 4096)
      .then([KJ_MVCAP(soFar),&input](size_t n) mutable -> kj::Promise<kj::String> {
    if (n < 4096) {
      // Must be EOF.
      soFar.resize(soFar.size() - 4096 + n);
      soFar.add('\0');
      return kj::String(soFar.releaseAsArray());
    } else {
      return readAll(input, kj::mv(soFar));
    }
  });
}

BackendImpl::RunningGrain::RunningGrain(
    BackendImpl& backend, kj::String grainId, kj::Own<kj::AsyncIoStream> stream,
    SandstormCore::Client&& core)
    : backend(backend), grainId(kj::mv(grainId)),
      stream(kj::mv(stream)), client(*this->stream, kj::mv(core)) {}

BackendImpl::RunningGrain::~RunningGrain() noexcept(false) {
  backend.supervisors.erase(grainId.cStr());
  KJ_IF_MAYBE(cg, backend.cgroup) {
    cg->removeChild(grainId);
  }
}

kj::Promise<void> BackendImpl::tryHoldGrainCreation(TryHoldGrainCreationContext context) {
  auto grainId = validateId(context.getParams().getGrainId());
  // An open-file-description lock survives a backend restart if the supervisor
  // has forked but has not yet published its socket. Use a stable byte offset
  // per grain in a single private file. A hash collision only delays admission.
  uint64_t hash = 14695981039346656037ull;
  for (auto c: grainId) hash = (hash ^ static_cast<unsigned char>(c)) * 1099511628211ull;
  auto fd = std::make_shared<kj::AutoCloseFd>(raiiOpen(
      "/var/sandstorm/.grain-creation-locks", O_RDWR | O_CREAT | O_CLOEXEC | O_NOFOLLOW, 0600));
  struct flock lock = {};
  lock.l_type = F_WRLCK;
  lock.l_whence = SEEK_SET;
  lock.l_start = hash & 0x3fffffffffffffffull;
  lock.l_len = 1;
  KJ_SYSCALL_HANDLE_ERRORS(fcntl(*fd, F_OFD_SETLK, &lock)) {
    case EAGAIN: case EACCES: return kj::READY_NOW;
    default: KJ_FAIL_SYSCALL("fcntl(F_OFD_SETLK)", error);
  }
  auto inserted = creationHolds->emplace(grainId.cStr(), kj::mv(fd));
  if (inserted.second) {
    auto release = kj::defer([holds = creationHolds, entry = inserted.first]() {
      holds->erase(entry);
    });
    context.getResults().setHold(kj::heap<Handle::Server>().attach(kj::mv(release)));
  }
  return kj::READY_NOW;
}

kj::Promise<void> BackendImpl::ping(PingContext context) {
  return kj::READY_NOW;
}

kj::Promise<void> BackendImpl::startGrain(StartGrainContext context) {
  auto grainId = validateId(context.getParams().getGrainId());
  std::shared_ptr<kj::AutoCloseFd> hold;
  if (context.getParams().getIsNew()) {
    auto it = creationHolds->find(grainId.cStr());
    if (it != creationHolds->end()) hold = it->second;
  }
  return serialize(grainId, [this, context, grainId, hold]() mutable {
    auto params = context.getParams();
    return bootGrain(grainId, validateId(params.getPackageId()), params.getCommand(),
        params.getIsNew(), params.getDevMode(), params.getMountProc(), params.getGeneration(), false,
        hold ? static_cast<int>(*hold) : -1)
        .then([context](Supervisor::Client client) mutable {
      context.getResults().setSupervisor(kj::mv(client));
    });
  });
}

kj::Promise<void> BackendImpl::serialize(
    kj::StringPtr grainId, kj::Function<kj::Promise<void>()> action) {
  auto id = std::string(grainId.cStr());
  auto iter = operations.find(id);
  kj::Promise<void> ready = kj::READY_NOW;
  if (iter != operations.end()) ready = iter->second.tail.addBranch();
  auto work = ready.then(kj::mv(action)).fork();
  auto ticket = ++nextTicket;
  auto tail = work.addBranch().catch_([](kj::Exception&&) {}).fork();
  // Drive the chain even after caller disconnect, and release the map entry at idle.
  tasks.add(tail.addBranch().then([this, id, ticket]() {
    auto iter = operations.find(id);
    if (iter != operations.end() && iter->second.ticket == ticket) operations.erase(iter);
  }));
  operations.insert_or_assign(id, GrainOperation{ticket, kj::mv(tail)});
  return work.addBranch();
}

kj::Promise<kj::Maybe<Supervisor::Client>> BackendImpl::findRunningSupervisor(
    kj::StringPtr grainId) {
  auto iter = supervisors.find(grainId.cStr());
  if (iter != supervisors.end()) {
    return iter->second.addBranch().then([](Supervisor::Client client) -> kj::Maybe<Supervisor::Client> {
      return kj::mv(client);
    });
  }

  // A supervisor can survive a backend restart. Connect only to its existing socket.
  sockaddr_un address = {};
  address.sun_family = AF_UNIX;
  auto path = kj::str("/var/sandstorm/grains/", grainId, "/socket");
  KJ_REQUIRE(path.size() < sizeof(address.sun_path));
  memcpy(address.sun_path, path.cStr(), path.size() + 1);
  int socketFd;
  KJ_SYSCALL(socketFd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0));
  kj::AutoCloseFd fd(socketFd);
  KJ_SYSCALL_HANDLE_ERRORS(connect(fd, reinterpret_cast<sockaddr*>(&address), sizeof(address))) {
    case ENOENT:
    case ECONNREFUSED:
      return kj::Maybe<Supervisor::Client>();
    default:
      KJ_FAIL_SYSCALL("connect supervisor", error);
  }
  // Accepting this connection redirects the supervisor's SandstormCore. Keep
  // the core bootstrap alive even if the original caller goes away.
  auto grain = kj::heap<RunningGrain>(*this, kj::str(grainId), ioProvider.wrapSocketFd(kj::mv(fd)),
                                      coreForGrain(grainId));
  auto client = grain->getSupervisor();
  KJ_ASSERT(supervisors.emplace(grainId.cStr(),
      kj::Promise<Supervisor::Client>(kj::cp(client)).fork()).second);
  tasks.add(grain->onDisconnect().attach(kj::mv(grain)));
  return kj::Maybe<Supervisor::Client>(kj::mv(client));
}

kj::Promise<void> BackendImpl::getGrain(GetGrainContext context) {
  auto grainId = validateId(context.getParams().getGrainId());
  return findRunningSupervisor(grainId).then([this, context, grainId](auto found) mutable
      -> kj::Promise<void> {
    KJ_IF_MAYBE(grain, found) {
      // Confirm liveness and refresh the core after a front-end restart.
      auto req = grain->keepAliveRequest();
      req.setCore(coreForGrain(grainId));
      return req.send().then([context, client = kj::mv(*grain)](auto&&) mutable -> kj::Promise<void> {
        context.getResults().setSupervisor(kj::mv(client));
        return kj::READY_NOW;
      }, [](kj::Exception&& e) -> kj::Promise<void> {
        if (e.getType() != kj::Exception::Type::DISCONNECTED) {
          KJ_LOG(ERROR, "Exception when trying to keepAlive() a supervisor in getGrain().", e);
          return KJ_EXCEPTION(DISCONNECTED, "grain is not running");
        }
        return kj::mv(e);
      });
    }
    return KJ_EXCEPTION(DISCONNECTED, "grain is not running");
  });
}

kj::Promise<void> BackendImpl::finishWakeLock(FinishWakeLockContext context) {
  return findRunningSupervisor(validateId(context.getParams().getGrainId())).then(
      [context](auto found) mutable -> kj::Promise<void> {
    KJ_IF_MAYBE(grain, found) {
      auto req = grain->finishWakeLockRequest();
      req.setId(context.getParams().getId());
      req.setCancel(context.getParams().getCancel());
      req.setToken(context.getParams().getToken());
      return req.send().ignoreResult();
    }
    return kj::READY_NOW;
  });
}

namespace {
kj::Promise<void> stopSupervisor(Supervisor::Client client) {
  return client.shutdownRequest().send().ignoreResult().then([]() -> kj::Promise<void> {
    return KJ_EXCEPTION(FAILED, "expected shutdown() to throw disconnected exception");
  }, [](kj::Exception&& e) -> kj::Promise<void> {
    if (e.getType() == kj::Exception::Type::DISCONNECTED) return kj::READY_NOW;
    return kj::mv(e);
  });
}

class PinnedShutdown final: public Backend::ShutdownTarget::Server {
public:
  explicit PinnedShutdown(kj::Function<kj::Promise<void>()> stop): stopPinned(kj::mv(stop)) {}

  kj::Promise<void> stop(StopContext context) override {
    return stopPinned();
  }

private:
  kj::Function<kj::Promise<void>()> stopPinned;
};
}  // namespace

kj::Promise<void> BackendImpl::pinGrainShutdown(PinGrainShutdownContext context) {
  auto grainId = validateId(context.getParams().getGrainId());
  advanceLaunchGeneration(grainId, context.getParams().getGeneration());
  return serialize(grainId, [this, context, grainId]() mutable {
    return findRunningSupervisor(grainId).then([this, context, grainId](auto found) mutable {
      KJ_IF_MAYBE(grain, found) {
        // A target can outlive its issuing RPC. Retain the backend and the exact
        // supervisor it pinned while queueing stops alongside later backups.
        context.getResults().setTarget(kj::heap<PinnedShutdown>(
            [this, backend = thisCap(), id = kj::str(grainId), client = kj::mv(*grain)]() mutable {
          return serialize(id, [client = kj::cp(client)]() mutable {
            return stopSupervisor(kj::mv(client));
          });
        }));
      }
    });
  });
}

kj::Promise<void> BackendImpl::shutdownGrain(ShutdownGrainContext context) {
  auto grainId = validateId(context.getParams().getGrainId());
  return serialize(grainId, [this, id = kj::str(grainId)]() mutable {
    return stopGrain(kj::mv(id));
  });
}

kj::Promise<void> BackendImpl::stopGrain(kj::String grainId) {
  return findRunningSupervisor(grainId).then([](auto found) -> kj::Promise<void> {
    KJ_IF_MAYBE(client, found) { return stopSupervisor(kj::mv(*client)); }
    return kj::READY_NOW;
  });
}

kj::Promise<void> BackendImpl::deleteGrain(DeleteGrainContext context) {
  auto grainId = validateId(context.getParams().getGrainId());
  return serialize(grainId, [this, id = kj::str(grainId)]() mutable {
    return stopGrain(kj::str(id)).then([id = kj::mv(id)]() {
      tryRecursivelyDelete(kj::str("/var/sandstorm/grains/", id));
    });
  });
}

kj::Promise<void> BackendImpl::transferGrain(TransferGrainContext context) {
  // Nothing to do: Grains aren't stored by owner.
  return kj::READY_NOW;
}

kj::Promise<void> BackendImpl::deleteUser(DeleteUserContext context) {
  // Nothing to do: We store no per-user data in the back-end.
  return kj::READY_NOW;
}

// =======================================================================================

class BackendImpl::PackageUploadStreamImpl final: public Backend::PackageUploadStream::Server {
public:
  PackageUploadStreamImpl(BackendImpl& backend, Pipe inPipe = Pipe::make(),
                          Pipe outPipe = Pipe::make())
      : saves(backend.packageSaves), sandboxUid(backend.sandboxUid),
        inputWriteFd(kj::mv(inPipe.writeEnd)),
        outputReadFd(kj::mv(outPipe.readEnd)),
        inputWriteEnd(backend.ioProvider.wrapOutputFd(inputWriteFd,
            kj::LowLevelAsyncIoProvider::ALREADY_CLOEXEC)),
        outputReadEnd(backend.ioProvider.wrapInputFd(outputReadFd,
            kj::LowLevelAsyncIoProvider::ALREADY_CLOEXEC)),
        unpackProcess(startProcess(kj::mv(inPipe.readEnd), kj::mv(outPipe.writeEnd),
                                   stage.output, backend.sandboxUid)) {}

  ~PackageUploadStreamImpl() noexcept(false) {
    KJ_IF_MAYBE(entry, registration) { saves->erase(*entry); }
  }

protected:
  kj::Promise<void> bindPackage(BindPackageContext context) override {
    bind(context.getParams().getPackageId());
    return kj::READY_NOW;
  }

  kj::Promise<void> write(WriteContext context) override {
    auto forked = writeQueue.then([this,context]() mutable {
      auto data = context.getParams().getData();
      return KJ_REQUIRE_NONNULL(inputWriteEnd, "called write() after done()")
          ->write(data.begin(), data.size());
    }).fork();

    writeQueue = forked.addBranch();
    return forked.addBranch();
  }

  kj::Promise<void> done(DoneContext context) override {
    auto forked = writeQueue.then([this]() mutable {
      KJ_REQUIRE(inputWriteEnd != nullptr, "called done() multiple times");
      inputWriteEnd = nullptr;
      inputWriteFd = nullptr;
    }).fork();

    writeQueue = forked.addBranch();
    return forked.addBranch();
  }

  kj::Promise<void> expectSize(ExpectSizeContext context) override {
    // don't care
    return kj::READY_NOW;
  }

  kj::Promise<void> saveAs(SaveAsContext context) override {
    KJ_REQUIRE(!saveCalled, "saveAs() already called");
    bind(context.getParams().getPackageId());
    saveCalled = true;
    return readAll(*outputReadEnd).then([this,context](kj::String text) mutable {
      unpackProcess.waitForSuccess();

      KJ_REQUIRE(!KJ_ASSERT_NONNULL(registration)->second, "package deleted before publication");
      auto packageId = context.getParams().getPackageId();
      auto finalName = kj::str("/var/sandstorm/apps/", packageId);
      bool exists = pathExists(finalName);
      KJ_ON_SCOPE_FAILURE(if (!exists) { deletePackageFiles(finalName); });
      if (!exists) {
        // Write app ID file.
        kj::FdOutputStream(
            raiiOpen(kj::str(finalName, ".appid"), O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC))
            .write(text.begin(), text.size());

        // Move directory into place.
        KJ_SYSCALL(rename(stage.output.cStr(), finalName.cStr()));
      }

      capnp::ReaderOptions manifestLimits;
      manifestLimits.traversalLimitInWords = spk::Manifest::SIZE_LIMIT_IN_WORDS;
      capnp::StreamFdMessageReader reader(raiiOpen(
          kj::str(finalName, "/sandstorm-manifest"), O_RDONLY), manifestLimits);
      auto manifest = reader.getRoot<spk::Manifest>();

      capnp::MessageSize sizeHint = manifest.totalSize();
      sizeHint.wordCount += 8 + text.size() / sizeof(capnp::word);
      auto results = context.getResults(sizeHint);
      results.setAppId(trim(text));
      results.setManifest(manifest);
      KJ_IF_MAYBE(fp, checkPgpSignature(results.getAppId(), manifest.getMetadata(), sandboxUid)) {
        results.setAuthorPgpKeyFingerprint(*fp);
      }
    });
  }

private:
  std::shared_ptr<PackageSaves> saves;
  kj::Maybe<PackageSaves::iterator> registration;
  void bind(kj::StringPtr packageId) {
    validatePackageId(packageId);
    KJ_IF_MAYBE(entry, registration) {
      KJ_REQUIRE((*entry)->first == packageId.cStr(), "upload already bound to another package");
      KJ_REQUIRE(!(*entry)->second, "package deleted before publication");
    } else {
      registration = saves->emplace(packageId.cStr(), false);
    }
  }

  kj::Maybe<uid_t> sandboxUid;
  kj::AutoCloseFd inputWriteFd;
  kj::AutoCloseFd outputReadFd;
  kj::Maybe<kj::Own<kj::AsyncOutputStream>> inputWriteEnd;
  kj::Own<kj::AsyncInputStream> outputReadEnd;
  kj::Promise<void> writeQueue = kj::READY_NOW;
  // Create the parent before forking so a child surviving a backend crash cannot
  // recreate its old output path after restart recovery has removed the parent.
  struct Stage {
    kj::String directory = kj::str("/var/sandstorm/tmp/unpacking.XXXXXX");
    kj::String output;
    Stage() {
      if (mkdtemp(directory.begin()) == nullptr) KJ_FAIL_SYSCALL("mkdtemp", errno, directory);
      output = kj::str(directory, "/package");
    }
    ~Stage() noexcept(false) {
      KJ_IF_MAYBE(e, kj::runCatchingExceptions([&]() { recursivelyDelete(directory); })) {
        KJ_LOG(ERROR, *e);
      }
    }
  } stage;
  // Destruction kills and reaps the child before removing its staging directory.
  Subprocess unpackProcess;
  bool saveCalled = false;

  static Subprocess startProcess(
      kj::AutoCloseFd input, kj::AutoCloseFd output, kj::StringPtr outdir,
      kj::Maybe<uid_t> sandboxUid) {
    Subprocess::Options options({"spk", "unpack", "-", outdir});
    options.uid = sandboxUid;
    options.executable = "/proc/self/exe";
    options.stdin = input;
    options.stdout = output;
    return Subprocess(kj::mv(options));
  }
};

kj::Promise<void> BackendImpl::installPackage(InstallPackageContext context)  {
  context.getResults().setStream(kj::heap<PackageUploadStreamImpl>(*this));
  return kj::READY_NOW;
}

kj::Promise<void> BackendImpl::tryGetPackage(TryGetPackageContext context) {
  auto path = kj::str("/var/sandstorm/apps/", validatePackageId(context.getParams().getPackageId()));

  KJ_IF_MAYBE(file, raiiOpenIfExists(kj::str(path, "/sandstorm-manifest"), O_RDONLY)) {
    capnp::ReaderOptions manifestLimits;
    manifestLimits.traversalLimitInWords = spk::Manifest::SIZE_LIMIT_IN_WORDS;
    capnp::StreamFdMessageReader reader(kj::mv(*file), manifestLimits);
    auto manifest = reader.getRoot<spk::Manifest>();

    kj::String appid = sandstorm::readAll(kj::str(path, ".appid"));

    capnp::MessageSize sizeHint = manifest.totalSize();
    sizeHint.wordCount += 8 + appid.size() / sizeof(capnp::word);
    auto results = context.getResults(sizeHint);
    results.setAppId(trim(appid));
    results.setManifest(manifest);
    KJ_IF_MAYBE(fp, checkPgpSignature(results.getAppId(), manifest.getMetadata(), sandboxUid)) {
      results.setAuthorPgpKeyFingerprint(*fp);
    }
  }

  return kj::READY_NOW;
}

kj::Promise<void> BackendImpl::deletePackage(DeletePackageContext context) {
  auto id = validatePackageId(context.getParams().getPackageId());
  auto entries = packageSaves->equal_range(id.cStr());
  for (auto it = entries.first; it != entries.second; ++it) it->second = true;
  deletePackageFiles(kj::str("/var/sandstorm/apps/", id));
  return kj::READY_NOW;
}

// =======================================================================================

struct BackendImpl::BackupRequest {
  kj::String backupId;
  kj::String grainId;
  kj::Own<capnp::MallocMessageBuilder> metadata;

  BackupRequest(kj::StringPtr backupId, kj::StringPtr grainId, GrainInfo::Reader info)
      : backupId(kj::str(backupId)), grainId(kj::str(grainId)),
        metadata(kj::heap<capnp::MallocMessageBuilder>(info.totalSize().wordCount + 4)) {
    metadata->setRoot(info);
  }
};

kj::Promise<void> BackendImpl::backupGrain(BackupGrainContext context) {
  auto params = context.getParams();
  auto work = beginBackup(params.getBackupId(), params.getGrainId(), params.getInfo(), nullptr);
  context.releaseParams();
  return work;
}

kj::Promise<void> BackendImpl::backupGrainChecked(BackupGrainCheckedContext context) {
  auto params = context.getParams();
  KJ_REQUIRE(params.hasAdmission(), "checked backup requires admission");
  auto work = beginBackup(params.getBackupId(), params.getGrainId(), params.getInfo(),
                          params.getAdmission());
  context.releaseParams();
  return work;
}

kj::Promise<void> BackendImpl::beginBackup(kj::StringPtr backupId, kj::StringPtr grainId,
    GrainInfo::Reader info, kj::Maybe<Backend::BackupAdmission::Client> admission) {
  std::string id(validateBackupId(backupId).cStr());
  KJ_REQUIRE(backups.find(id) == backups.end(), "backup is already running");
  auto request = kj::heap<BackupRequest>(backupId, validateId(grainId), info);
  // serialize() schedules its action for a later turn. The map entry below
  // covers the admission callback, even if deleteBackup arrives during it.
  auto work = serialize(grainId,
      [this, request = kj::mv(request), admission = kj::mv(admission)]() mutable {
    kj::Promise<void> admitted = kj::READY_NOW;
    KJ_IF_MAYBE(check, admission) admitted = check->admitRequest().send().ignoreResult();
    return admitted.then([this, request = kj::mv(request)]() mutable {
      return backupGrainImpl(*request).attach(kj::mv(request));
    });
  });
  auto inserted = backups.emplace(id, work.fork());
  auto result = inserted.first->second.addBranch();
  // Keep creation alive through client disconnect, and let deleteBackup wait
  // for it before unlinking. Otherwise a late writer can recreate the archive.
  tasks.add(inserted.first->second.addBranch().then(
      [this, id]() { backups.erase(id); },
      [this, id](kj::Exception&&) { backups.erase(id); }));
  return result;
}

kj::Promise<void> BackendImpl::backupGrainImpl(BackupRequest& request) {
  auto grainId = request.grainId.asPtr();
  return findRunningSupervisor(grainId).then([this, &request, grainId](auto found) mutable
      -> kj::Promise<void> {
    if (found != nullptr) {
      KJ_IF_MAYBE(cg, cgroup) {
        auto handle = cg->freezeChild(grainId);
        KJ_IF_MAYBE(h, handle) {
          auto owner = kj::heap<Cgroup::FreezeHandle>(kj::mv(*h));
          return owner->whenFrozen(ioProvider.getTimer()).then([this, &request]() mutable {
            return writeBackup(request);
          }).attach(kj::mv(owner));
        }
      }
    }
    return writeBackup(request);
  });
}

namespace {
kj::Promise<void> waitForBackup(kj::Timer& timer, Subprocess& process) {
  // Observe only this child. Other subprocess owners reap their own children.
  siginfo_t info = {};
  KJ_SYSCALL(waitid(P_PID, process.getPid(), &info, WEXITED | WNOHANG | WNOWAIT));
  if (info.si_pid != 0) {
    process.waitForSuccess();
    return kj::READY_NOW;
  }
  return timer.afterDelay(25 * kj::MILLISECONDS).then([&timer, &process]() {
    return waitForBackup(timer, process);
  });
}
}  // namespace

kj::Promise<void> BackendImpl::writeBackup(BackupRequest& request) {
  auto path = kj::str("/var/sandstorm/backups/", request.backupId);
  auto grainDir = kj::str("/var/sandstorm/grains/", request.grainId);
  recursivelyCreateParent(path);

  // Similar to the supervisor, the "backup" command sets up its own sandbox, and for that to work
  // we need to pass along root privileges to it.
  kj::Vector<kj::StringPtr> argv;
  kj::String ownUid;
  argv.add("backup");
  KJ_IF_MAYBE(u, sandboxUid) {
    argv.add("--uid");
    ownUid = kj::str(*u);
    argv.add(ownUid);
  }
  argv.add(path);
  argv.add(grainDir);

  Subprocess::Options processOptions(argv.asPtr());
  if (sandboxUid != nullptr) processOptions.uid = uid_t(0);
  processOptions.executable = "/proc/self/exe";
  auto inPipe = Pipe::make();
  processOptions.stdin = inPipe.readEnd;
  Subprocess process(kj::mv(processOptions));
  inPipe.readEnd = nullptr;

  auto metadataStreamFd = kj::mv(inPipe.writeEnd);
  auto output = ioProvider.wrapOutputFd(
      metadataStreamFd, kj::LowLevelAsyncIoProvider::ALREADY_CLOEXEC);
  auto promise = capnp::writeMessage(*output, *request.metadata);

  return promise.attach(kj::mv(request.metadata), kj::mv(metadataStreamFd), kj::mv(output))
      .then([this, process = kj::heap<Subprocess>(kj::mv(process))]() mutable {
    return waitForBackup(ioProvider.getTimer(), *process).attach(kj::mv(process));
  });
}

kj::Promise<void> BackendImpl::restoreGrain(RestoreGrainContext context) {
  auto id = std::string(validateId(context.getParams().getGrainId()).cStr());
  KJ_REQUIRE(restores.find(id) == restores.end(), "restore is already running");
  auto work = serialize(context.getParams().getGrainId(), [this, context]() mutable {
    return restoreGrainImpl(context);
  });
  auto inserted = restores.emplace(id, work.fork());
  auto result = inserted.first->second.addBranch();
  // Keep extraction alive if its caller disconnects. A subsequent cleanup RPC
  // can then wait for this work rather than racing a surviving child process.
  tasks.add(inserted.first->second.addBranch().then(
      [this, id]() { restores.erase(id); },
      [this, id](kj::Exception&&) { restores.erase(id); }));
  return result;
}

kj::Promise<void> BackendImpl::restoreGrainImpl(RestoreGrainContext context) {
  auto params = context.getParams();

  auto path = kj::str("/var/sandstorm/backups/", validateBackupId(params.getBackupId()));
  auto grainDir = kj::str("/var/sandstorm/grains/", validateId(params.getGrainId()));

  // Similar to the supervisor, the "backup" command sets up its own sandbox, and for that to work
  // we need to pass along root privileges to it.
  kj::Vector<kj::StringPtr> argv;
  kj::String ownUid;
  argv.add("backup");
  KJ_IF_MAYBE(u, sandboxUid) {
    argv.add("--uid");
    ownUid = kj::str(*u);
    argv.add(ownUid);
  }
  argv.add("-r");
  argv.add(path);
  argv.add(grainDir);

  KJ_SYSCALL(mkdir(grainDir.cStr(), 0777));
  // Install rollback only after mkdir succeeds: never remove an existing grain.
  auto complete = kj::heap<bool>(false);
  auto completePtr = complete.get();
  auto rollback = kj::defer([dir = kj::str(grainDir), complete = kj::mv(complete)]() {
    if (!*complete) {
      KJ_IF_MAYBE(error, kj::runCatchingExceptions([&]() { tryRecursivelyDelete(dir); })) {
        KJ_LOG(ERROR, "failed to clean up incomplete restore", *error);
      }
    }
  });
  Subprocess::Options processOptions(argv.asPtr());
  if (sandboxUid != nullptr) processOptions.uid = uid_t(0);
  processOptions.executable = "/proc/self/exe";
  auto outPipe = Pipe::make();
  processOptions.stdout = outPipe.writeEnd;
  Subprocess process(kj::mv(processOptions));
  outPipe.writeEnd = nullptr;

  bool reportInvalidArchive = params.getReportInvalidArchive();
  context.releaseParams();

  auto input = kj::mv(outPipe.readEnd);
  auto asyncInput = ioProvider.wrapInputFd(input, kj::LowLevelAsyncIoProvider::ALREADY_CLOEXEC);

  auto inputPtr = asyncInput.get();
  return capnp::tryReadMessage(*asyncInput).then(
      [context, inputPtr, completePtr, reportInvalidArchive, process = kj::mv(process)](
          kj::Maybe<kj::Own<capnp::MessageReader>> message) mutable {
    return ignoreAll(*inputPtr).then([context, completePtr, reportInvalidArchive,
                                      process = kj::mv(process), message = kj::mv(message)]() mutable {
      int status = process.waitForExit();
      if (status == INVALID_BACKUP_EXIT) {
        KJ_REQUIRE(reportInvalidArchive, "Invalid Sandstorm backup archive");
        context.getResults().setInvalidArchive(true);
        return;  // Keep rollback armed.
      }
      KJ_REQUIRE(status == 0, "backup restore subprocess failed", status);
      auto metadata = KJ_REQUIRE_NONNULL(message, "Backup extractor returned no metadata")
          ->getRoot<GrainInfo>();
      context.getResults(capnp::MessageSize { metadata.totalSize().wordCount + 4, 0 })
          .setInfo(metadata);
      *completePtr = true;
    });
  }).attach(kj::mv(input), kj::mv(asyncInput)).attach(kj::mv(rollback));
}

class BackendImpl::FileUploadStream final: public ByteStream::Server {
public:
  FileUploadStream(kj::String finalPath)
      : tmpPath(kj::str(finalPath, ".uploading")),
        finalPath(kj::mv(finalPath)),
        fd(raiiOpen(tmpPath, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC)) {}

  ~FileUploadStream() noexcept(false) {
    if (!isDone) {
      // Delete file that was never used. (Ignore errors here.)
      unlink(tmpPath.cStr());
    }
  }

protected:
  kj::Promise<void> write(WriteContext context) override {
    KJ_REQUIRE(!isDone, "write() after done()");
    auto data = context.getParams().getData();
    kj::FdOutputStream(fd.get()).write(data.begin(), data.size());
    return kj::READY_NOW;
  }

  kj::Promise<void> done(DoneContext context) override {
    KJ_REQUIRE(!isDone, "done() already called");
    KJ_SYSCALL(fsync(fd));
    KJ_SYSCALL(rename(tmpPath.cStr(), finalPath.cStr()));
    isDone = true;
    fd = nullptr;
    return kj::READY_NOW;
  }

  kj::Promise<void> expectSize(ExpectSizeContext context) override {
    // don't care
    return kj::READY_NOW;
  }

private:
  kj::String tmpPath;
  kj::String finalPath;
  kj::AutoCloseFd fd;
  bool isDone = false;

  static kj::String dirname(kj::StringPtr path) {
    KJ_IF_MAYBE(pos, path.findLast('/')) {
      return kj::heapString(path.slice(0, *pos));
    } else {
      return kj::heapString(".");
    }
  }
};

kj::Promise<void> BackendImpl::uploadBackup(UploadBackupContext context) {
  auto path = kj::str("/var/sandstorm/backups/", validateBackupId(context.getParams().getBackupId()));
  context.releaseParams();

  recursivelyCreateParent(path);

  context.getResults(capnp::MessageSize { 4, 1 }).setStream(
      kj::heap<FileUploadStream>(kj::mv(path)));
  return kj::READY_NOW;
}

kj::Promise<void> BackendImpl::downloadBackup(DownloadBackupContext context) {
  auto params = context.getParams();
  auto path = kj::str("/var/sandstorm/backups/", validateBackupId(params.getBackupId()));
  auto stream = params.getStream();
  context.releaseParams();

  auto fd = raiiOpen(path, O_RDONLY | O_CLOEXEC);
  struct stat stats;
  KJ_SYSCALL(fstat(fd, &stats));
  auto expectReq = stream.expectSizeRequest();
  expectReq.setSize(stats.st_size);
  auto expectPromise = expectReq.send();

  auto file = kj::heap<kj::FdInputStream>(kj::mv(fd));

  auto promise = pump(*file, kj::mv(stream));
  return promise.attach(kj::mv(file), kj::mv(expectPromise));
}

kj::Promise<void> BackendImpl::deleteBackup(DeleteBackupContext context) {
  auto id = validateBackupId(context.getParams().getBackupId());
  auto path = kj::str("/var/sandstorm/backups/", id);
  kj::Promise<void> ready = kj::READY_NOW;
  auto pending = backups.find(std::string(id.cStr()));
  if (pending != backups.end()) {
    // Failed creation can leave a partial archive, which also needs unlinking.
    ready = pending->second.addBranch().then([]() {}, [](kj::Exception&&) {});
  }
  return ready.then([path = kj::mv(path)]() {
    KJ_REQUIRE(!pathExists(kj::str(path, ".uploading")), "backup upload still active");
    unlinkIfPresent(path);
  });
}

// =======================================================================================

static uint64_t recursivelyCountSize(kj::StringPtr path) {
  KJ_REQUIRE(!path.endsWith("/"),
      "refusing to recursively traverse directory name with trailing / to reduce risk of "
      "catastrophic empty-string bugs");

  struct stat stats;
  KJ_SYSCALL_HANDLE_ERRORS(lstat(path.cStr(), &stats)) {
    case ENOENT: return 0;  // Already removed, including files disappearing during the walk.
    default: KJ_FAIL_SYSCALL("lstat", error, path);
  }

  // Count blocks, not length, because what we care about is allocated space.
  uint64_t total = stats.st_blocks * 512;

  if (S_ISDIR(stats.st_mode)) {
    for (auto& file: listDirectory(path)) {
      total += recursivelyCountSize(kj::str(path, '/', file));
    }
  } else if (stats.st_nlink != 0) {
    // Don't overcount hard links. (Note that st_nlink can in fact be zero in cases where we are
    // racing with directory modifications, so we check for that to avoid divide-by-zero crashes.)
    total /= stats.st_nlink;
  }

  return total;
}

kj::Promise<void> BackendImpl::getGrainStorageUsage(GetGrainStorageUsageContext context) {
  context.getResults(capnp::MessageSize { 4, 0 }).setSize(recursivelyCountSize(
      kj::str("/var/sandstorm/grains/", validateId(context.getParams().getGrainId()))));
  return kj::READY_NOW;
}

} // namespace sandstorm

