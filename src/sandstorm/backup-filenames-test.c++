// Exercise the sandboxed backup command in a child so its mount namespace and
// standard streams are independent of the KJ test runner.
#include "backup.h"
#include "sandstorm/grain.capnp.h"
#include "util.h"
#include <capnp/serialize.h>
#include <kj/test.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>

namespace sandstorm {
namespace {

// After pivot_root, relative paths belong to the backup sandbox. Ekam would
// otherwise redirect them into its build tree. See test.ekam-rule.
[[gnu::used]] constexpr char EKAM_MODE[] = "EKAM_TEST_DISABLE_INTERCEPTOR";

void runBackup(kj::StringPtr archive, kj::StringPtr grain, int metadata, bool restore) {
  Subprocess child([&]() {
    alarm(30);
    KJ_SYSCALL(dup2(metadata, restore ? STDOUT_FILENO : STDIN_FILENO));
    kj::TopLevelProcessContext context("backup");
    BackupMain command(context);
    command.setFile(archive);
    if (restore) command.setRestore();
    return command.run(grain) ? 0 : 1;
  });
  child.waitForSuccess();
}

kj::Array<byte> archiveEntry(kj::StringPtr archive, kj::StringPtr name, int expectedStatus = 0) {
  Pipe pipe = Pipe::make();
  Subprocess::Options options({"unzip", "-p", archive, name});
  options.stdout = pipe.writeEnd;
  Subprocess child(kj::mv(options));
  pipe.writeEnd = nullptr;
  auto bytes = readAllBytes(pipe.readEnd);
  KJ_REQUIRE(child.waitForExit() == expectedStatus, name);
  return bytes;
}

KJ_TEST("grain backups round-trip newlines and literal version suffixes in Unix filenames") {
  // BackupMain mounts over /tmp before binding the grain directory.
  char root[] = "/var/tmp/sandstorm-backup.XXXXXX";
  KJ_REQUIRE(mkdtemp(root) != nullptr);
  KJ_DEFER(recursivelyDelete(root));
  auto grain = kj::str(root, "/grain");
  auto data = kj::str(grain, "/sandbox");
  auto dest = kj::str(root, "/restore");
  auto restored = kj::str(dest, "/sandbox");
  auto archive = kj::str(root, "/backup.zip");
  auto second = kj::str(root, "/second.zip");
  constexpr auto name = "directory\nname/nested/file\nname;123"_kj;
  constexpr auto distinct = "directory\nname/nested/filename;123"_kj;
  constexpr auto empty = "directory\nname/nested/empty\ndir"_kj;
  recursivelyCreateParent(kj::str(data, "/", empty, "/"));
  auto write = [](kj::StringPtr path, kj::ArrayPtr<const byte> bytes) {
    kj::FdOutputStream file(raiiOpen(path, O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC));
    file.write(bytes.begin(), bytes.size());
  };
  auto content = kj::heapArray<byte>(256);
  for (auto i: kj::indices(content)) content[i] = i;
  write(kj::str(data, "/", name), content.asPtr());
  write(kj::str(data, "/", distinct), "distinct"_kj.asBytes());
  write(kj::str(grain, "/log"), "grain log"_kj.asBytes());
  KJ_SYSCALL(symlink(name.cStr(), kj::str(data, "/link").cStr()));
  KJ_SYSCALL(mkfifo(kj::str(data, "/fifo").cStr(), 0600));
  struct sockaddr_un address = {};
  address.sun_family = AF_UNIX;
  auto path = kj::str(data, "/socket");
  KJ_REQUIRE(path.size() < sizeof(address.sun_path));
  memcpy(address.sun_path, path.cStr(), path.size() + 1);
  int fd;
  KJ_SYSCALL(fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0));
  kj::AutoCloseFd socketFd(fd);
  KJ_SYSCALL(bind(fd, reinterpret_cast<sockaddr*>(&address), sizeof(address)));

  capnp::MallocMessageBuilder message;
  message.initRoot<GrainInfo>().setTitle("Filename test");
  auto metadata = capnp::messageToFlatArray(message);
  auto input = openTemporary(root);
  kj::FdOutputStream(input.get()).write(metadata.asBytes().begin(), metadata.asBytes().size());
  KJ_SYSCALL(lseek(input, 0, SEEK_SET));
  runBackup(archive, grain, input, false);
  KJ_EXPECT(archiveEntry(archive, kj::str("data/", name)).asPtr() == content.asPtr());
  KJ_EXPECT(archiveEntry(archive, "log").asPtr() == "grain log"_kj.asBytes());

  KJ_SYSCALL(mkdir(dest.cStr(), 0700));
  auto output = openTemporary(root);
  runBackup(archive, dest, output, true);
  KJ_SYSCALL(lseek(output, 0, SEEK_SET));
  KJ_EXPECT(readAllBytes(output).asPtr() == metadata.asBytes());
  KJ_EXPECT(readAllBytes(raiiOpen(kj::str(restored, "/", name), O_RDONLY)).asPtr() == content.asPtr());
  KJ_EXPECT(readAll(kj::str(restored, "/", distinct)) == "distinct");
  KJ_EXPECT(isDirectory(kj::str(restored, "/", empty)));
  char target[128];
  ssize_t size;
  KJ_SYSCALL(size = readlink(kj::str(restored, "/link").cStr(), target, sizeof(target)));
  KJ_EXPECT(kj::arrayPtr(target, size_t(size)) == name.asArray());
  for (auto entry: {"fifo", "socket"}) {
    struct stat st;
    KJ_EXPECT(lstat(kj::str(restored, "/", entry).cStr(), &st) == -1 && errno == ENOENT);
  }

  // A restored grain has no log until it runs for the first time.
  KJ_SYSCALL(lseek(input, 0, SEEK_SET));
  runBackup(second, dest, input, false);
  KJ_EXPECT(archiveEntry(second, kj::str("data/", name)).asPtr() == content.asPtr());
  archiveEntry(second, "log", 11);  // Info-ZIP found no matching entry.
}

}  // namespace
}  // namespace sandstorm
