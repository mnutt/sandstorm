// The extractor validates one bounded GrainInfo before writing any bytes.
#include "backup.h"
#include "sandstorm/grain.capnp.h"
#include "util.h"
#include <capnp/serialize.h>
#include <kj/test.h>
#include <sys/stat.h>

namespace sandstorm {
namespace {
KJ_TEST("restore metadata accepts a regular GrainInfo and preserves its bytes") {
  char dir[] = "/tmp/sandstorm-metadata.XXXXXX";
  KJ_REQUIRE(mkdtemp(dir) != nullptr);
  KJ_DEFER(recursivelyDelete(dir));
  auto path = kj::str(dir, "/metadata");
  capnp::MallocMessageBuilder message;
  message.initRoot<GrainInfo>().setTitle("Restore test");
  auto bytes = capnp::messageToFlatArray(message);
  {
    kj::FdOutputStream file(raiiOpen(path, O_WRONLY | O_CREAT | O_EXCL));
    file.write(bytes.asBytes().begin(), bytes.asBytes().size());
  }
  kj::VectorOutputStream output;
  KJ_EXPECT(writeRestoreMetadata(path, output));
  KJ_EXPECT(output.getArray() == bytes.asBytes());
}

KJ_TEST("restore metadata rejects absent, nonregular, oversized and malformed entries") {
  char dir[] = "/tmp/sandstorm-metadata.XXXXXX";
  KJ_REQUIRE(mkdtemp(dir) != nullptr);
  KJ_DEFER(recursivelyDelete(dir));
  auto path = kj::str(dir, "/metadata");
  kj::VectorOutputStream output;
  KJ_EXPECT(!writeRestoreMetadata(path, output));
  KJ_EXPECT(!writeRestoreMetadata(dir, output));
  KJ_SYSCALL(mkfifo(path.cStr(), 0600));
  KJ_EXPECT(!writeRestoreMetadata(path, output));
  KJ_SYSCALL(unlink(path.cStr()));
  KJ_SYSCALL(symlink(".", path.cStr()));
  KJ_EXPECT(!writeRestoreMetadata(path, output));
  KJ_SYSCALL(unlink(path.cStr()));
  auto file = raiiOpen(path, O_WRONLY | O_CREAT | O_EXCL);
  KJ_SYSCALL(ftruncate(file, 8 * 1024 * 1024 + 8));
  KJ_EXPECT(!writeRestoreMetadata(path, output));
  KJ_SYSCALL(ftruncate(file, 8));
  KJ_EXPECT(!writeRestoreMetadata(path, output));
  KJ_EXPECT(output.getArray().size() == 0);
}
}  // namespace
}  // namespace sandstorm
