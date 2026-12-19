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

#ifndef SANDSTORM_BACKEND_H_
#define SANDSTORM_BACKEND_H_

#include <sandstorm/backend.capnp.h>
#include <sandstorm/grain-callbacks.capnp.h>
#include <map>
#include <memory>
#include <set>
#include <string>
#include <kj/async-io.h>
#include <capnp/rpc-twoparty.h>
#include <kj/function.h>
#include <kj/vector.h>
#include <sandstorm/cgroup2.h>

namespace kj {
  class InputStream;
}

namespace sandstorm {

class BackendImpl final: public Backend::Server, private kj::TaskSet::ErrorHandler {
public:
  BackendImpl(kj::LowLevelAsyncIoProvider& ioProvider,
              kj::Network& network,
              SandstormCoreFactory::Client&& sandstormCoreFactory,
              kj::Maybe<Cgroup>&& cgroup,
              kj::Maybe<uid_t> sandboxUid,
              bool useExperimentalSeccompFilter,
              bool logSeccompViolations, bool nativeNetwork = false);

protected:
  kj::Promise<void> ping(PingContext context) override;
  kj::Promise<void> tryHoldGrainCreation(TryHoldGrainCreationContext context) override;
  kj::Promise<void> startGrain(StartGrainContext context) override;
  kj::Promise<void> getGrain(GetGrainContext context) override;
  kj::Promise<void> admitNotificationHandle(AdmitNotificationHandleContext context) override;
  kj::Promise<void> claimedNotificationHandle(ClaimedNotificationHandleContext context) override;
  kj::Promise<void> finishWakeLock(FinishWakeLockContext context) override;
  kj::Promise<void> pinGrainShutdown(PinGrainShutdownContext context) override;
  kj::Promise<void> shutdownGrain(ShutdownGrainContext context) override;
  kj::Promise<void> deleteGrain(DeleteGrainContext context) override;
  kj::Promise<void> transferGrain(TransferGrainContext context) override;
  kj::Promise<void> deleteUser(DeleteUserContext context) override;
  kj::Promise<void> installPackage(InstallPackageContext context) override;
  kj::Promise<void> tryGetPackage(TryGetPackageContext context) override;
  kj::Promise<void> deletePackage(DeletePackageContext context) override;
  kj::Promise<void> backupGrain(BackupGrainContext context) override;
  kj::Promise<void> backupGrainChecked(BackupGrainCheckedContext context) override;
  kj::Promise<void> restoreGrain(RestoreGrainContext context) override;
  kj::Promise<void> uploadBackup(UploadBackupContext context) override;
  kj::Promise<void> downloadBackup(DownloadBackupContext context) override;
  kj::Promise<void> deleteBackup(DeleteBackupContext context) override;
  kj::Promise<void> getGrainStorageUsage(GetGrainStorageUsageContext context) override;

private:
  struct BackupRequest;
  kj::Promise<void> beginBackup(kj::StringPtr backupId, kj::StringPtr grainId, GrainInfo::Reader info,
      kj::Maybe<Backend::BackupAdmission::Client> admission);
  kj::Promise<void> backupGrainImpl(BackupRequest& request);
  kj::Promise<void> writeBackup(BackupRequest& request);
  kj::Promise<void> restoreGrainImpl(RestoreGrainContext context);

  kj::Promise<void> stopGrain(kj::String grainId);

  kj::LowLevelAsyncIoProvider& ioProvider;
  // Exported creation handles may outlive this backend.
  using CreationHolds = std::map<std::string, std::shared_ptr<kj::AutoCloseFd>>;
  std::shared_ptr<CreationHolds> creationHolds = std::make_shared<CreationHolds>();
  kj::Network& network;
  SandstormCoreFactory::Client coreFactory;
  class GrainCore;
  SandstormCore::Client coreForGrain(kj::StringPtr grainId);
  SandstormCore::Client legacyCoreForGrain(kj::StringPtr grainId);
  GrainCallbacks::Client driverSource();
  bool nativeNetwork;
  kj::Maybe<GrainCallbacks::Client> source;
  kj::Maybe<uid_t> sandboxUid;   // if not using user namespaces
  kj::Maybe<Cgroup> cgroup;
  bool useExperimentalSeccompFilter;
  bool logSeccompViolations;

  kj::Promise<kj::Maybe<Supervisor::Client>> findRunningSupervisor(kj::StringPtr grainId);

  class RunningGrain {
  public:
    RunningGrain(BackendImpl& backend, kj::String grainId, kj::Own<kj::AsyncIoStream> stream,
                 SandstormCore::Client&& sandstormCoreFactory);
    ~RunningGrain() noexcept(false);

    inline kj::StringPtr getGrainId() { return grainId; }
    inline kj::Promise<void> onDisconnect() { return client.onDisconnect(); }

    inline Supervisor::Client getSupervisor() {
      return client.bootstrap().castAs<Supervisor>();
    }

  private:
    BackendImpl& backend;
    kj::String grainId;
    kj::Own<kj::AsyncInputStream> stdout;
    kj::Own<kj::AsyncIoStream> stream;
    capnp::TwoPartyClient client;
  };

  std::map<std::string, kj::ForkedPromise<Supervisor::Client>> supervisors;

  // Each tail covers the previous operations on the same grain, including failures.
  struct GrainOperation {
    uint64_t ticket;
    kj::ForkedPromise<void> tail;
  };
  std::map<std::string, GrainOperation> operations;
  uint64_t nextTicket = 0;
  kj::Promise<void> serialize(kj::StringPtr grainId, kj::Function<kj::Promise<void>()> action);

  // Destroy pending RPC work before the maps referenced by its cleanup guards.
  std::map<std::string, kj::ForkedPromise<void>> backups;
  std::map<std::string, kj::ForkedPromise<void>> restores;
  kj::TaskSet tasks;

  // Each bound stream owns one entry. deletePackage marks its matching entries invalid.
  // Streams may outlive the original backend capability.
  using PackageSaves = std::multimap<std::string, bool>;
  std::shared_ptr<PackageSaves> packageSaves = std::make_shared<PackageSaves>();
  class PackageUploadStreamImpl;
  class FileUploadStream;

  kj::Promise<Supervisor::Client> bootGrain(kj::StringPtr grainId, kj::StringPtr packageId,
      spk::Manifest::Command::Reader command, bool isNew, bool devMode, bool mountProce,
      uint32_t generation, bool isRetry, int creationFd);

  static kj::Promise<void> ignoreAll(kj::AsyncInputStream& input);
  static kj::Promise<kj::String> readAll(kj::AsyncInputStream& input,
      kj::Vector<char> soFar = kj::Vector<char>());

  void taskFailed(kj::Exception&& exception) override;
};

}  // namespace sandstorm

#endif // SANDSTORM_BACKEND_H_
