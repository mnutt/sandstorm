#ifndef SANDSTORM_CGROUP2_H_
#define SANDSTORM_CGROUP2_H_

#include <sys/types.h>  // For pid_t
#include <kj/io.h>
#include <kj/timer.h>

namespace sandstorm {
class Cgroup {
  // A Linux control group (version 2).

  public:
    class FreezeHandle {
      // A handle for a currently-frozen cgroup. When the handle is
      // destroyed, the cgroup is unfrozen.

      friend class Cgroup;
      public:
        FreezeHandle() = delete;
        KJ_DISALLOW_COPY(FreezeHandle);
        FreezeHandle(FreezeHandle&&) noexcept = default;

        ~FreezeHandle() noexcept(false);
        kj::Promise<void> whenFrozen(kj::Timer& timer);
      private:
        kj::AutoCloseFd fd;
        kj::AutoCloseFd events;
        kj::String marker;
        kj::UnwindDetector unwindDetector;

        FreezeHandle(kj::AutoCloseFd fd, kj::AutoCloseFd events, kj::String marker);
    };

    Cgroup() = delete;
    KJ_DISALLOW_COPY(Cgroup);
    Cgroup(Cgroup&&) noexcept = default;

    Cgroup(kj::StringPtr path);
    // Open the cgroup corresponding to the directory `path`.

    Cgroup getOrMakeChild(kj::StringPtr path);
    // Open a cgroup that is a child of this one, creating it if it does not
    // exist.

    Cgroup getChild(kj::StringPtr path);
    // Open a cgroup that is a child of this one. The child must already
    // exist.

    void removeChild(kj::StringPtr path);
    // Delete a child of this cgroup. The child must not contain any
    // processes.

    void addPid(pid_t pid);
    // Add the given process to the cgroup.

    kj::Maybe<FreezeHandle> freezeChild(kj::StringPtr grainId);
    // Freeze the cgroup, suspending all processes within it. The cgroup will
    // be unfrozen when the returned handle is dropped.
    //
    // This may return nullptr if the 'cgroup.freeze' file does not exist,
    // which can happen if the feature is not compiled into the running
    // kernel.

    kj::Promise<void> recoverBackupFreezes(kj::Timer& timer);
    // Called on the grains parent before a restarted backend serves requests.

  private:
    Cgroup(kj::AutoCloseFd&& dirfd);
    kj::AutoCloseFd dirfd;
    bool freezeInventoryReady = true;
};
};

#endif
