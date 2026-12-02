#include <sandstorm/cgroup2.h>
#include <sandstorm/util.h>

#include <kj/debug.h>

namespace sandstorm {
Cgroup::Cgroup(kj::StringPtr path)
  : dirfd(raiiOpen(path, O_DIRECTORY|O_CLOEXEC))
{}

Cgroup::Cgroup(kj::AutoCloseFd&& dirfd)
  : dirfd(kj::mv(dirfd))
{}

Cgroup Cgroup::getOrMakeChild(kj::StringPtr path) {
  KJ_SYSCALL_HANDLE_ERRORS(mkdirat(dirfd.get(), path.cStr(), 0700)) {
    case EEXIST:
      break;
    default:
      KJ_FAIL_SYSCALL("mkdirat()", error);
  }

  return getChild(path);
}

Cgroup Cgroup::getChild(kj::StringPtr path) {
  return Cgroup(raiiOpenAt(dirfd.get(), path, O_DIRECTORY|O_CLOEXEC));
}

void Cgroup::removeChild(kj::StringPtr path) {
  KJ_SYSCALL(unlinkat(dirfd.get(), path.cStr(), AT_REMOVEDIR));
}

void Cgroup::addPid(pid_t pid) {
  auto procsfd = raiiOpenAt(dirfd.get(), "cgroup.procs", O_WRONLY);
  auto pidStr = kj::str(pid);
  auto cStr = pidStr.cStr();
  KJ_SYSCALL(write(procsfd.get(), cStr, strlen(cStr)));
}

namespace {
constexpr kj::StringPtr FREEZES = "/var/sandstorm/backup-freezes"_kj;

kj::String freezeIdentity(int fd) {
  struct stat st;
  KJ_SYSCALL(fstat(fd, &st));
  static const kj::String bootId = trim(readAll("/proc/sys/kernel/random/boot_id"));
  return kj::str(bootId, "-", st.st_dev, "-", st.st_ino);
}

void setFreeze(int fd, bool frozen) {
  const char* value = frozen ? "1" : "0";
  ssize_t written;
  KJ_SYSCALL(written = pwrite(fd, value, 1, 0));
  KJ_REQUIRE(written == 1, "short write to cgroup.freeze");
}
}  // namespace

kj::Maybe<Cgroup::FreezeHandle> Cgroup::freezeChild(kj::StringPtr grainId) {
  KJ_REQUIRE(freezeInventoryReady, "previous backup freezes have not been inventoried");
  auto group = getChild(grainId);
  KJ_IF_MAYBE(fd, raiiOpenAtIfExists(group.dirfd, "cgroup.freeze", O_RDWR | O_CLOEXEC)) {
    KJ_REQUIRE(trim(readAll(*fd)) == "0", "grain already frozen", grainId);
    auto events = raiiOpenAt(group.dirfd, "cgroup.events", O_RDONLY | O_CLOEXEC);
    auto marker = kj::str(FREEZES, "/", grainId);
    KJ_SYSCALL_HANDLE_ERRORS(mkdir(FREEZES.cStr(), 0700)) {
      case EEXIST: break;
      default: KJ_FAIL_SYSCALL("mkdir", error, FREEZES);
    }
    // A symlink records the complete identity in one syscall. Never follow it.
    // Install this first: even SIGKILL immediately after freezing is recoverable.
    KJ_SYSCALL(symlink(freezeIdentity(*fd).cStr(), marker.cStr()));
    // An unsuccessful cgroup control write has not applied a freeze.
    KJ_ON_SCOPE_FAILURE(unlink(marker.cStr()));
    setFreeze(*fd, true);
    return FreezeHandle(kj::mv(*fd), kj::mv(events), kj::mv(marker));
  }
  return nullptr;
}

Cgroup::FreezeHandle::FreezeHandle(kj::AutoCloseFd fd, kj::AutoCloseFd events, kj::String marker)
    : fd(kj::mv(fd)), events(kj::mv(events)), marker(kj::mv(marker)) {}

namespace {
kj::Promise<void> waitForFrozen(int events, kj::Timer& timer) {
  KJ_SYSCALL(lseek(events, 0, SEEK_SET));
  for (auto& line: splitLines(readAll(events))) {
    if (line == "frozen 1") return kj::READY_NOW;
  }
  return timer.afterDelay(10 * kj::MILLISECONDS).then([events, &timer]() {
    return waitForFrozen(events, timer);
  });
}

}  // namespace

kj::Promise<void> Cgroup::FreezeHandle::whenFrozen(kj::Timer& timer) {
  // If the kernel cannot quiesce a task, fail the backup and release the freeze.
  return timer.timeoutAfter(30 * kj::SECONDS, waitForFrozen(events, timer));
}

Cgroup::FreezeHandle::~FreezeHandle() noexcept(false) {
  if (fd.get() >= 0) {
    unwindDetector.catchExceptionsIfUnwinding([&]() {
      setFreeze(fd, false);
      KJ_SYSCALL(unlink(marker.cStr()));
    });
  }
}

namespace {
void recoverFreeze(int groups, int records, kj::StringPtr grain) {
  char target[128];
  ssize_t size;
  KJ_SYSCALL_HANDLE_ERRORS(size = readlinkat(records, grain.cStr(), target, sizeof(target))) {
    case EINVAL:
      KJ_LOG(WARNING, "removing invalid backup freeze record", grain);
      KJ_SYSCALL(unlinkat(records, grain.cStr(), 0));
      return;
    case ENOENT: return;
    default: KJ_FAIL_SYSCALL("readlinkat", error, grain);
  }
  KJ_IF_MAYBE(child, raiiOpenAtIfExists(groups, grain, O_RDONLY | O_DIRECTORY | O_CLOEXEC)) {
    KJ_IF_MAYBE(fd, raiiOpenAtIfExists(*child, "cgroup.freeze", O_PATH | O_CLOEXEC)) {
      if (freezeIdentity(*fd).asArray() == kj::arrayPtr(target, size)) {
        // Reopen this exact control file for writing, even if its pathname changes.
        setFreeze(raiiOpen(kj::str("/proc/self/fd/", fd->get()), O_WRONLY | O_CLOEXEC), false);
      }
    }
  }
  KJ_SYSCALL(unlinkat(records, grain.cStr(), 0));
}

kj::Promise<void> recoverPending(int groups, int records, kj::Array<kj::String> pending,
                                 kj::Timer& timer) {
  kj::Vector<kj::String> retry;
  for (auto& grain: pending) {
    KJ_IF_MAYBE(error, kj::runCatchingExceptions([&]() { recoverFreeze(groups, records, grain); })) {
      KJ_LOG(ERROR, "could not recover backup freeze", grain, *error);
      retry.add(kj::mv(grain));
    }
  }
  if (retry.size() == 0) return kj::READY_NOW;
  // Never rescan current freezes: only these pre-start records can be retried.
  return timer.afterDelay(5 * kj::SECONDS).then(
      [groups, records, pending = retry.releaseAsArray(), &timer]() mutable {
    return recoverPending(groups, records, kj::mv(pending), timer);
  });
}
}  // namespace

kj::Promise<void> Cgroup::recoverBackupFreezes(kj::Timer& timer) {
  freezeInventoryReady = false;
  kj::Maybe<kj::AutoCloseFd> directory;
  kj::Array<kj::String> pending;
  KJ_IF_MAYBE(error, kj::runCatchingExceptions([&]() {
    directory = raiiOpenIfExists(FREEZES, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    KJ_IF_MAYBE(fd, directory) { pending = listDirectoryFd(*fd); }
  })) {
    KJ_LOG(ERROR, "cannot list backup freeze records", *error);
    return timer.afterDelay(5 * kj::SECONDS).then([this, &timer]() {
      return recoverBackupFreezes(timer);
    });
  }
  freezeInventoryReady = true;
  KJ_IF_MAYBE(fd, directory) {
    return recoverPending(dirfd, *fd, kj::mv(pending), timer).attach(kj::mv(*fd));
  }
  return kj::READY_NOW;
}

}  // namespace sandstorm
