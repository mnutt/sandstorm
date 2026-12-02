// The backend test launcher provides a private /var. Model the cgroup files
// here so the regression never freezes processes in the host's real cgroups.
#include "cgroup2.h"
#include "util.h"
#include <kj/async-io.h>
#include <kj/test.h>
#include <signal.h>
#include <sys/wait.h>

namespace sandstorm {
namespace {
constexpr kj::StringPtr ROOT = "/var/sandstorm/grains/freezer-test"_kj;

void writeControl(kj::StringPtr file, kj::StringPtr value) {
  kj::FdOutputStream(raiiOpen(file, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC))
      .write(value.begin(), value.size());
}

KJ_TEST("backend loss thaws only the cgroup frozen by the interrupted backup") {
  KJ_REQUIRE(getenv("SANDSTORM_UPGRADE_TEST_PRIVATE_VAR") != nullptr);
  KJ_SYSCALL(mkdir(ROOT.cStr(), 0700));
  Cgroup groups(ROOT);
  groups.getOrMakeChild("backed-up");
  auto freeze = kj::str(ROOT, "/backed-up/cgroup.freeze");
  auto events = kj::str(ROOT, "/backed-up/cgroup.events");
  writeControl(freeze, "0\n");
  writeControl(events, "populated 1\nfrozen 0\n");

  {
    auto io = kj::setupAsyncIo();
    auto handle = groups.freezeChild("backed-up");
    auto wait = KJ_REQUIRE_NONNULL(handle).whenFrozen(io.provider->getTimer());
    KJ_EXPECT(!wait.poll(io.waitScope));
    writeControl(events, "populated 1\nfrozen 1\n");
    wait.wait(io.waitScope);
    KJ_EXPECT(trim(readAll(freeze)) == "1");
  }
  KJ_EXPECT(trim(readAll(freeze)) == "0");

  auto interrupt = [&]() {
    auto pipe = Pipe::make();
    Subprocess child([&]() -> int {
      pipe.readEnd = nullptr;
      auto handle = groups.freezeChild("backed-up");
      KJ_REQUIRE(handle != nullptr);
      KJ_SYSCALL(write(pipe.writeEnd, "!", 1));
      for (;;) pause();
    });
    pipe.writeEnd = nullptr;
    char ready;
    KJ_REQUIRE(kj::FdInputStream(pipe.readEnd.get()).tryRead(&ready, 1, 1) == 1);
    child.signal(SIGKILL);
    KJ_REQUIRE(WIFSIGNALED(child.waitForExitOrSignal()));
    KJ_EXPECT(trim(readAll(freeze)) == "1");
  };
  auto io = kj::setupAsyncIo();
  interrupt();
  // A transiently unusable marker directory must not disable recovery, or
  // let new freezes be confused with work inherited from the dead backend.
  constexpr kj::StringPtr journal = "/var/sandstorm/backup-freezes"_kj;
  auto saved = kj::str(journal, ".saved");
  KJ_SYSCALL(rename(journal.cStr(), saved.cStr()));
  writeControl(journal, "");
  kj::TimerImpl clock(io.provider->getTimer().now());
  KJ_EXPECT_LOG(ERROR, "cannot list backup freeze records");
  auto recovery = groups.recoverBackupFreezes(clock);
  KJ_EXPECT(!recovery.poll(io.waitScope));
  KJ_EXPECT_THROW_MESSAGE("not been inventoried", groups.freezeChild("backed-up"));
  KJ_SYSCALL(unlink(journal.cStr()));
  KJ_SYSCALL(rename(saved.cStr(), journal.cStr()));
  writeControl(kj::str(journal, "/malformed"), "");
  clock.advanceTo(clock.now() + 5 * kj::SECONDS);
  recovery.wait(io.waitScope);
  KJ_EXPECT(trim(readAll(freeze)) == "0");

  interrupt();
  // Keep the old inode alive, and put an independently frozen replacement at
  // the same pathname. Its freeze does not belong to our stale marker.
  KJ_SYSCALL(rename(freeze.cStr(), kj::str(freeze, ".old").cStr()));
  writeControl(freeze, "1\n");
  groups.recoverBackupFreezes(io.provider->getTimer()).wait(io.waitScope);
  KJ_EXPECT(trim(readAll(freeze)) == "1");
  KJ_EXPECT(listDirectory("/var/sandstorm/backup-freezes").size() == 0);
}

}  // namespace
}  // namespace sandstorm
