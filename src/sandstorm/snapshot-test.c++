// Sandstorm - Personal Cloud Sandbox
// Licensed under the Apache License, Version 2.0 (see LICENSE).

#include "snapshot.h"
#include "util.h"
#include <kj/test.h>
#include <capnp/message.h>
#include <sqlite3.h>
#include <sys/file.h>
#include <sys/stat.h>
#include <unistd.h>
#include <filesystem>
#include <fstream>
#include <future>
#include <memory>
#include <random>

namespace sandstorm {
namespace {
namespace fs = std::filesystem;
using Error = SnapshotResult::Error;

class Fixture {
  char dir[64] = "/tmp/sandstorm-snapshot-XXXXXX";
  std::unique_ptr<capnp::MallocMessageBuilder> response;

public:
  fs::path grain, live, copyDir, db;
  size_t budget = 1024 * 1024;

  Fixture() {
    KJ_REQUIRE(mkdtemp(dir) != nullptr);
    grain = fs::path(dir) / "grain";
    live = grain / "sandbox";
    db = grain / "snapshots.sqlite";
    copyDir = fs::path(dir) / "copy";
    fs::create_directories(live);
  }
  ~Fixture() noexcept(false) { fs::remove_all(dir); }

  template <typename F>
  SnapshotResult::Reader run(F fill, Error expected = Error::NONE) {
    capnp::MallocMessageBuilder request;
    auto op = request.initRoot<SnapshotRequest>();
    op.setMaxBytes(budget);
    fill(op);
    response = std::make_unique<capnp::MallocMessageBuilder>();
    auto result = response->initRoot<SnapshotResult>();
    runSnapshot(grain.c_str(), op, result);
    KJ_REQUIRE(result.getError() == expected, result.getError(), expected);
    return result.asReader();
  }

  static void capture(SnapshotRequest::Capture::Builder info, kj::StringPtr id) {
    info.setId(id);
    info.setPackageId("package");
    info.setAppVersion(3);
  }

  SnapshotResult::Reader create(kj::StringPtr id, Error error = Error::NONE) {
    return run([&](auto op) { capture(op.initCreate(), id); }, error);
  }
  SnapshotResult::Reader restore(kj::StringPtr id, kj::StringPtr safety, Error error = Error::NONE) {
    return run([&](auto op) {
      auto restore = op.initRestore();
      restore.setId(id);
      capture(restore.initSafety(), safety);
    }, error);
  }
  SnapshotResult::Reader copy(kj::StringPtr id, Error error = Error::NONE) {
    return run([&](auto op) {
      auto copy = op.initCopy();
      copy.setId(id);
      copy.setAppVersion(3);
      copy.setDestination("copy");
    }, error);
  }
  auto list() { return run([](auto op) { op.setList(); }).getSnapshots(); }
  auto remove(kj::StringPtr id) { return run([&](auto op) { op.setDelete(id); }); }

  void damage(const char* query) {
    sqlite3* handle;
    KJ_REQUIRE(sqlite3_open(db.c_str(), &handle) == SQLITE_OK);
    KJ_DEFER(sqlite3_close(handle));
    KJ_REQUIRE(sqlite3_exec(handle, query, nullptr, nullptr, nullptr) == SQLITE_OK);
  }
};

KJ_TEST("Snapshot versions are permanent, per grain, and independent of editable titles") {
  Fixture f;
  KJ_EXPECT(f.list().size() == 0 && !fs::exists(f.db));
  KJ_EXPECT(f.create("first").getVersion() == 1);
  f.create("middle");
  f.create("last");
  f.remove("middle");
  f.run([](auto op) {
    auto rename = op.initRename();
    rename.setId("last");
    rename.setTitle("Before \"big\" edit — 你好");
  });
  auto rows = f.list();
  KJ_REQUIRE(rows.size() == 2);
  KJ_EXPECT(rows[0].getVersion() == 3 && rows[1].getVersion() == 1);
  KJ_EXPECT(rows[0].getTitle() == "Before \"big\" edit — 你好");
  f.remove("last");
  KJ_EXPECT(f.restore("first", "before").getVersion() == 4);
  f.remove("before");
  f.remove("first");
  KJ_EXPECT(f.create("again").getVersion() == 5);
  f.copy("again");
  f.grain = f.copyDir;
  KJ_EXPECT(f.create("copy").getVersion() == 1);
}

KJ_TEST("Chunks are shared, incremental sizes remain stable and deleted chunks free space") {
  Fixture f;
  std::mt19937 random(42);
  std::string data(256 * 1024, ' ');
  for (char& c: data) c = random();
  std::ofstream(f.live / "data") << data;
  auto first = f.create("first");
  KJ_ASSERT(first.getUsageKnown() && first.getGrainBytes() == recursivelyCountSize(f.grain.c_str()));
  auto size = fs::file_size(f.db);
  f.create("middle");
  KJ_EXPECT(f.list()[0].getAddedBytes() == 0);
  data[0] ^= 1;
  std::ofstream(f.live / "data") << data;
  f.create("last");
  auto added = f.list()[0].getAddedBytes();
  KJ_EXPECT(added > 0 && added < 70000);
  KJ_EXPECT(fs::file_size(f.db) < size + 100 * 1024);
  f.remove("middle");
  f.remove("first");
  KJ_EXPECT(f.list()[0].getAddedBytes() == added);
  auto copy = f.copy("last");
  KJ_EXPECT(copy.getGrainBytes() == recursivelyCountSize(f.copyDir.c_str()));
  KJ_EXPECT(readAll((f.copyDir / "sandbox/data").c_str()).size() == data.size());
  f.copy("last", Error::FAILED);
  auto usage = f.remove("last");
  KJ_EXPECT(fs::file_size(f.db) < size);
  KJ_EXPECT(usage.getGrainBytes() == recursivelyCountSize(f.grain.c_str()));
}

KJ_TEST("Failed initial capture leaves an empty, usable history") {
  Fixture f;
  f.budget = 4096;
  f.create("first", Error::LIMIT);
  KJ_EXPECT(f.list().size() == 0);
  f.budget = 1024 * 1024;
  KJ_EXPECT(f.create("retry").getVersion() == 1);
}

KJ_TEST("A copy reads a consistent version during a concurrent capture") {
  Fixture writer, reader;
  reader.grain = writer.grain;
  std::ofstream(writer.live / "state") << "old";
  writer.create("first");
  std::ofstream(writer.live / "state") << "new";
  auto copy = std::async(std::launch::async, [&]() { reader.copy("first"); });
  writer.create("second");
  copy.get();
  KJ_EXPECT(readAll((writer.copyDir / "sandbox/state").c_str()) == "old");
  KJ_EXPECT(writer.list().size() == 2);
}

KJ_TEST("Snapshot failure under lock, missing target or page pressure preserves live data") {
  Fixture f;
  std::ofstream(f.live / "file") << "old";
  f.create("first");
  std::ofstream(f.live / "file") << "latest";
  {
    auto fd = raiiOpen(f.grain.c_str(), O_DIRECTORY | O_RDONLY);
    KJ_SYSCALL(flock(fd, LOCK_SH));
    f.create("second", Error::BUSY);
    f.restore("first", "safety", Error::BUSY);
  }
  f.restore("missing", "safety", Error::MISSING);
  f.budget = 4096;
  f.create("second", Error::LIMIT);
  f.restore("first", "safety", Error::LIMIT);
  KJ_EXPECT(readAll((f.live / "file").c_str()) == "latest");
  KJ_EXPECT(f.list().size() == 1);
  f.budget = 1024 * 1024;
  KJ_EXPECT(f.create("second").getVersion() == 2);
}

KJ_TEST("Restoration and undo handle restrictive modes and interrupted staging trees") {
  Fixture f;
  std::ofstream(f.live / "state") << "old";
  f.create("first");
  std::ofstream(f.live / "state") << "latest";
  fs::create_directory(f.live / "data");
  std::ofstream(f.live / "data/file") << "keep";
  KJ_SYSCALL(chmod((f.live / "data").c_str(), 0555));
  auto stage = f.grain / ".rollback";
  fs::create_directory(stage);
  std::ofstream(stage / "partial") << "incomplete";
  f.restore("first", "before");
  KJ_EXPECT(!fs::exists(stage) && !fs::exists(f.live / "data"));
  KJ_EXPECT(f.list()[0].getRestoreVersion() == 1);
  KJ_EXPECT(readAll((f.live / "state").c_str()) == "old");
  fs::create_directory(stage);
  std::ofstream(stage / "discarded") << "previous";
  f.restore("before", "undo");
  KJ_EXPECT(!fs::exists(stage));
  KJ_EXPECT(readAll((f.live / "state").c_str()) == "latest");
  KJ_EXPECT(readAll((f.live / "data/file").c_str()) == "keep");
  KJ_EXPECT(fs::status(f.live / "data").permissions() == fs::perms(0555));
  KJ_SYSCALL(chmod((f.live / "data").c_str(), 0755));
  KJ_EXPECT(f.list()[0].getAddedBytes() == 0);
}

KJ_TEST("Restore and undo remain possible at a hundred versions") {
  Fixture f;
  for (uint i = 0; i < 100; ++i) f.create(kj::str(i));
  f.restore("0", "before");
  f.restore("before", "undo");
  KJ_EXPECT(f.list().size() == 102);
}

KJ_TEST("Corrupt chunks cannot be reused in any capture or restored") {
  Fixture f;
  std::ofstream(f.live / "state") << "old";
  f.create("first");
  f.damage("UPDATE chunks SET data=x'00'");
  f.create("second", Error::DAMAGED);
  f.restore("first", "before", Error::DAMAGED);
  std::ofstream(f.live / "state") << "new";
  f.restore("first", "before", Error::DAMAGED);
  f.copy("first", Error::DAMAGED);
  KJ_EXPECT(!fs::exists(f.copyDir) && !fs::exists(f.grain / ".rollback"));
  KJ_EXPECT(readAll((f.live / "state").c_str()) == "new");
  KJ_EXPECT(f.list().size() == 1);
}

KJ_TEST("Manifest verification detects missing files, missing blocks and changed metadata") {
  for (auto sql: {"DELETE FROM entries", "DELETE FROM parts", "DELETE FROM chunks",
                   "UPDATE entries SET mode=0"}) {
    Fixture f;
    std::ofstream(f.live / "state") << "old";
    f.create("first");
    f.damage(sql);
    std::ofstream(f.live / "state") << "new";
    f.restore("first", "before", Error::DAMAGED);
    f.copy("first", Error::DAMAGED);
    KJ_EXPECT(readAll((f.live / "state").c_str()) == "new");
    KJ_EXPECT(f.list().size() == 1);
  }
}

KJ_TEST("Both ends of app compatibility are checked before restore and copy") {
  Fixture f;
  f.create("first");
  for (bool tooOld: {true, false}) {
    f.run([&](auto op) {
      auto restore = op.initRestore();
      restore.setId("first");
      restore.setMinVersion(tooOld ? 4 : 0);
      restore.initSafety().setAppVersion(tooOld ? 5 : 2);
    }, Error::INCOMPATIBLE);
    f.run([&](auto op) {
      auto copy = op.initCopy();
      copy.setId("first");
      copy.setMinVersion(tooOld ? 4 : 0);
      copy.setAppVersion(tooOld ? 5 : 2);
      copy.setDestination("copy");
    }, Error::INCOMPATIBLE);
  }
  KJ_EXPECT(!fs::exists(f.copyDir) && f.list().size() == 1);
}

KJ_TEST("Snapshots preserve sparse data, trailing holes, links and non-UTF8 names") {
  Fixture f;
  auto file = f.live / "file-\xff";
  std::ofstream(file).seekp(1024 * 1024 + 13) << "hello";
  fs::resize_file(file, 32 * 1024 * 1024);
  fs::create_hard_link(file, f.live / "other");
  fs::create_directory(f.live / "empty");
  fs::create_symlink("/outside", f.live / "link");
  f.create("first");
  f.copy("first");
  auto dest = f.copyDir / "sandbox";
  auto restored = dest / file.filename();
  KJ_EXPECT(fs::is_directory(dest / "empty"));
  KJ_EXPECT(fs::equivalent(restored, dest / "other"));
  KJ_EXPECT(fs::read_symlink(dest / "link") == "/outside");
  struct stat st;
  KJ_SYSCALL(stat(restored.c_str(), &st));
  KJ_EXPECT(st.st_size == 32 * 1024 * 1024 && st.st_blocks * 512 < 1024 * 1024);
  std::string word(5, 0);
  std::ifstream(restored).seekg(1024 * 1024 + 13).read(word.data(), word.size());
  KJ_EXPECT(word == "hello");
}

}  // namespace
}  // namespace sandstorm
