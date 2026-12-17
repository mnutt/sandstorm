// Sandstorm - Personal Cloud Sandbox
// Licensed under the Apache License, Version 2.0 (see LICENSE).
//
// Private backend subprocess. One SQLite database per grain lives beside
// sandbox/, never inside the application's writable mount. Only the backend
// chooses the source and destination directories.
#include "snapshot.h"
#include "util.h"
#include "version.h"
#include <capnp/serialize.h>
#include <kj/debug.h>
#include <sqlite3.h>
#include <sodium/crypto_hash_sha256.h>
#include <zlib.h>
#include <fcntl.h>
#include <sys/file.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <linux/fs.h>
#include <unistd.h>

#include <algorithm>
#include <filesystem>
#include <chrono>
#include <iostream>
#include <map>
#include <memory>
#include <set>
#include <stdexcept>
#include <string>
#include <vector>

namespace sandstorm {
namespace {
namespace fs = std::filesystem;
using std::string;
using Bytes = std::vector<unsigned char>;
constexpr size_t BLOCK = 65536;

using Error = SnapshotResult::Error;

struct Failure: std::runtime_error {
  Error code;
  Failure(Error code, const string& message): std::runtime_error(message), code(code) {}
};

void require(bool ok, const string& message, Error code = Error::DAMAGED) {
  if (!ok) throw Failure(code, message);
}

void checkIo(bool ok, const char* operation, const fs::path& path) {
  if (!ok) throw fs::filesystem_error(operation, path, std::error_code(errno, std::generic_category()));
}

void check(int result, sqlite3* db) {
  if (result == SQLITE_OK) return;
  Error code = Error::FAILED;
  switch (result & 0xff) {
    case SQLITE_LOCKED:
    case SQLITE_BUSY: code = Error::BUSY; break;
    case SQLITE_FULL:
      code = sqlite3_system_errno(db) == ENOSPC ? Error::NO_SPACE : Error::LIMIT;
      break;
    case SQLITE_NOTADB:
    case SQLITE_CORRUPT: code = Error::DAMAGED; break;
  }
  throw Failure(code, sqlite3_errmsg(db));
}

void exec(sqlite3* db, const string& sql) {
  check(sqlite3_exec(db, sql.c_str(), nullptr, nullptr, nullptr), db);
}

class Transaction {
  sqlite3* db;
public:
  Transaction(sqlite3* db, bool writing): db(db) {
    exec(db, writing ? "BEGIN IMMEDIATE" : "BEGIN");
  }
  ~Transaction() {
    if (!sqlite3_get_autocommit(db)) sqlite3_exec(db, "ROLLBACK", nullptr, nullptr, nullptr);
  }
  void commit() { exec(db, "COMMIT"); }
};

class Statement {
  sqlite3* db;
  sqlite3_stmt* stmt = nullptr;

public:
  Statement(sqlite3* db, const string& sql): db(db) {
    check(sqlite3_prepare_v2(db, sql.c_str(), -1, &stmt, nullptr), db);
  }
  Statement(const Statement&) = delete;
  ~Statement() { sqlite3_finalize(stmt); }

  Statement& bind(int i, const string& s) {
    check(sqlite3_bind_text(stmt, i, s.data(), s.size(), SQLITE_TRANSIENT), db);
    return *this;
  }
  Statement& bind(int i, const Bytes& data) {
    check(sqlite3_bind_blob(stmt, i, data.data(), data.size(), SQLITE_TRANSIENT), db);
    return *this;
  }
  Statement& bind(int i, int64_t n) {
    check(sqlite3_bind_int64(stmt, i, n), db);
    return *this;
  }
  bool next() {
    int result = sqlite3_step(stmt);
    if (result == SQLITE_ROW) return true;
    if (result != SQLITE_DONE) check(result, db);
    return false;
  }
  void reset() { check(sqlite3_reset(stmt), db); }
  void run() {
    require(!next(), "unexpected query result");
    reset();
  }
  int64_t integer(int i) { return sqlite3_column_int64(stmt, i); }
  string text(int i) {
    auto p = sqlite3_column_text(stmt, i);
    require(p != nullptr, "missing text");
    return string(reinterpret_cast<const char*>(p), sqlite3_column_bytes(stmt, i));
  }
  kj::ArrayPtr<const unsigned char> field(int i) {
    auto p = static_cast<const unsigned char*>(sqlite3_column_blob(stmt, i));
    return kj::arrayPtr(p, sqlite3_column_bytes(stmt, i));
  }
  Bytes bytes(int i) {
    auto p = static_cast<const unsigned char*>(sqlite3_column_blob(stmt, i));
    require(p != nullptr, "missing data");
    return Bytes(p, p + sqlite3_column_bytes(stmt, i));
  }
};

int64_t scalar(sqlite3* db, const string& sql) {
  Statement query(db, sql);
  require(query.next(), "missing scalar");
  return query.integer(0);
}

Bytes digest(const Bytes& data) {
  Bytes hash(crypto_hash_sha256_BYTES);
  crypto_hash_sha256(hash.data(), data.data(), data.size());
  return hash;
}

Bytes decode(const Bytes& compressed, size_t size, const Bytes& hash) {
  uLongf len = size;
  Bytes data(size);
  require(uncompress(data.data(), &len, compressed.data(), compressed.size()) == Z_OK
      && len == size && digest(data) == hash, "damaged chunk");
  return data;
}

// Hash length-prefixed fields in a stable order, including the mapping between
// files and chunks. Individual chunk hashes alone cannot detect missing rows.
Bytes manifestDigest(sqlite3* db, int64_t version) {
  crypto_hash_sha256_state state;
  crypto_hash_sha256_init(&state);
  Statement rows(db,
      "SELECT e.id,path,kind,target,mode,mtime,ns,size,p.position,p.hash "
      "FROM entries e LEFT JOIN parts p ON p.entry=e.id "
      "WHERE e.snapshot=? ORDER BY e.id,p.position");
  rows.bind(1, version);
  while (rows.next()) {
    for (int i = 0; i < 10; ++i) {
      auto value = rows.field(i);
      auto length = std::to_string(value.size()) + ":";
      crypto_hash_sha256_update(&state, reinterpret_cast<const unsigned char*>(length.data()),
                                length.size());
      if (value.size()) crypto_hash_sha256_update(&state, value.begin(), value.size());
    }
  }
  Bytes hash(crypto_hash_sha256_BYTES);
  crypto_hash_sha256_final(&state, hash.data());
  return hash;
}

int64_t capture(sqlite3* db, const fs::path& root, SnapshotRequest::Capture::Reader info,
                int64_t restoreVersion = 0) {
  int64_t addedBytes = 0;
  auto now = std::chrono::system_clock::now().time_since_epoch();
  Statement(db, "INSERT INTO snapshots(id,created,package_id,app_version,restore_version)"
                " VALUES (?,?,?,?,?)")
      .bind(1, info.getId().cStr()).bind(2, std::chrono::duration_cast<std::chrono::milliseconds>(now).count())
      .bind(3, info.getPackageId().cStr()).bind(4, info.getAppVersion()).bind(5, restoreVersion).run();
  auto version = sqlite3_last_insert_rowid(db);
  Statement entry(db, "INSERT INTO entries(snapshot,path,kind,target,mode,mtime,ns,size)"
                      " VALUES (?,?,?,?,?,?,?,?)");
  Statement exists(db, "SELECT data FROM chunks WHERE hash=?");
  Statement chunk(db, "INSERT INTO chunks VALUES (?,?)");
  Statement part(db, "INSERT INTO parts VALUES (?,?,?)");
  std::map<std::pair<dev_t, ino_t>, string> links;
  require(fs::is_directory(fs::symlink_status(root)), "missing sandbox");
  // The supervisor lock excludes writers. Do not follow symlinks, including
  // when computing the relative path of an entry.
  for (const auto& item: fs::recursive_directory_iterator(root)) {
    auto path = item.path();
    auto name = path.lexically_relative(root).native();
    struct stat st;
    checkIo(lstat(path.c_str(), &st) == 0, "lstat", path);
    string kind, target;
    if (S_ISDIR(st.st_mode)) {
      kind = "dir";
    } else if (S_ISLNK(st.st_mode)) {
      kind = "symlink";
      target = fs::read_symlink(path);
    } else if (S_ISREG(st.st_mode)) {
      kind = "file";
      if (st.st_nlink > 1) {
        auto link = links.emplace(std::make_pair(st.st_dev, st.st_ino), name);
        if (!link.second) {
          kind = "link";
          target = link.first->second;
        }
      }
    } else if (S_ISSOCK(st.st_mode)) {
      continue;  // A stopped process's Unix socket is not persistent data.
    } else {
      throw Failure(Error::UNSUPPORTED, "unsupported special file: " + path.string());
    }
    entry.bind(1, version).bind(2, name).bind(3, kind).bind(4, target).bind(5, st.st_mode & 0777)
        .bind(6, st.st_mtim.tv_sec).bind(7, st.st_mtim.tv_nsec).bind(8, st.st_size).run();
    if (kind != "file") continue;
    auto file = sqlite3_last_insert_rowid(db);
    kj::AutoCloseFd input(open(path.c_str(), O_RDONLY | O_CLOEXEC | O_NOFOLLOW));
    checkIo(input.get() >= 0, "open", path);
    // Omitted blocks are holes. SEEK_DATA avoids reading large sparse regions
    // on filesystems supporting it. Other filesystems use the zero check below.
    bool seekData = true;
    for (int64_t pos = 0; pos < st.st_size; pos += BLOCK) {
      if (seekData) {
        auto next = lseek(input, pos, SEEK_DATA);
        if (next < 0) {
          if (errno == ENXIO) break;
          checkIo(errno == EINVAL || errno == EOPNOTSUPP, "seek data", path);
          seekData = false;
        } else {
          pos = next / BLOCK * BLOCK;
        }
      }
      Bytes data(std::min<int64_t>(BLOCK, st.st_size - pos));
      size_t offset = 0;
      while (offset < data.size()) {
        auto n = pread(input, data.data() + offset, data.size() - offset, pos + offset);
        if (n < 0 && errno == EINTR) continue;
        checkIo(n >= 0, "read", path);
        require(n > 0, "short read: " + path.string(), Error::FAILED);
        offset += n;
      }
      seekData = false;
      if (std::all_of(data.begin(), data.end(), [](auto b) { return b == 0; })) {
        seekData = true;
        continue;
      }
      auto hash = digest(data);
      bool known = exists.bind(1, hash).next();
      if (known) decode(exists.bytes(0), data.size(), hash);
      exists.reset();
      if (!known) {
        uLongf len = compressBound(data.size());
        Bytes compressed(len);
        require(compress2(compressed.data(), &len, data.data(), data.size(), Z_BEST_SPEED) == Z_OK,
                "compression failed");
        compressed.resize(len);
        addedBytes += len;
        chunk.bind(1, hash).bind(2, compressed).run();
      }
      part.bind(1, file).bind(2, pos).bind(3, hash).run();
    }
  }

  Statement(db, "UPDATE snapshots SET added=?,manifest=? WHERE version=?")
      .bind(1, addedBytes).bind(2, manifestDigest(db, version)).bind(3, version).run();
  return version;
}

void syncPath(const fs::path& path) {
  kj::AutoCloseFd fd(open(path.c_str(), O_RDONLY | O_NOFOLLOW | O_CLOEXEC));
  checkIo(fd.get() >= 0, "open for sync", path);
  checkIo(fsync(fd) == 0, "fsync", path);
}

void restoreFile(Statement& parts, const fs::path& path, int64_t size) {
  kj::AutoCloseFd fd(open(path.c_str(), O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0600));
  checkIo(fd.get() >= 0, "create", path);
  int64_t end = 0;
  while (parts.next()) {
    auto pos = parts.integer(0);
    require(pos >= end && pos < size && pos % BLOCK == 0, "invalid chunk position");
    auto data = decode(parts.bytes(2), std::min<int64_t>(BLOCK, size - pos), parts.bytes(1));
    size_t offset = 0;
    while (offset < data.size()) {
      auto n = pwrite(fd, data.data() + offset, data.size() - offset, pos + offset);
      if (n < 0 && errno == EINTR) continue;
      checkIo(n > 0, "write", path);
      offset += n;
    }
    end = pos + data.size();
  }
  checkIo(ftruncate(fd, size) == 0, "truncate", path);
  parts.reset();
}

int64_t selectVersion(sqlite3* db, const string& id, uint32_t minVersion, uint32_t appVersion) {
  Statement snapshot(db, "SELECT version,app_version,manifest FROM snapshots WHERE id=?");
  require(snapshot.bind(1, id).next(), "unknown snapshot", Error::MISSING);
  auto version = snapshot.integer(0);
  require(snapshot.integer(1) >= minVersion && snapshot.integer(1) <= appVersion,
          "incompatible app version", Error::INCOMPATIBLE);
  require(snapshot.bytes(2) == manifestDigest(db, version), "damaged snapshot manifest");
  return version;
}

void restore(sqlite3* db, int64_t version, const fs::path& root) {
  // Count non-hole data once per inode. The filesystem may require extra
  // space for metadata, so still handle ENOSPC during materialization.
  Statement size(db, "SELECT coalesce(sum(min(65536,size-position)),0) FROM entries "
                     "JOIN parts ON entry=entries.id WHERE snapshot=?");
  require(size.bind(1, version).next(), "missing size");
  require(uint64_t(size.integer(0)) <= fs::space(root.parent_path()).available,
          "insufficient space for restore", Error::NO_SPACE);
  Statement entries(db, "SELECT id,path,kind,target,mode,mtime,ns,size FROM entries "
                        "WHERE snapshot=? ORDER BY id");
  Statement parts(db, "SELECT position,hash,data FROM parts LEFT JOIN chunks USING(hash) "
                      "WHERE entry=? ORDER BY position");
  entries.bind(1, version);
  // Require each parent to be a directory we created, never a symlink.
  std::set<fs::path> dirs{fs::path()}, files;
  struct Attributes { fs::path path; mode_t mode; timespec time; };
  std::vector<Attributes> attrs;
  while (entries.next()) {
    fs::path name(entries.text(1));
    require(!name.empty() && !name.is_absolute() && name.native().find('\0') == string::npos
        && dirs.count(name.parent_path()) && name.filename() != "." && name.filename() != ".."
        && !name.filename().empty(), "invalid entry path");
    auto path = root / name;
    auto kind = entries.text(2);
    auto target = entries.text(3);
    if (kind == "dir") {
      require(fs::create_directory(path), "duplicate directory");
      dirs.insert(name);
    } else if (kind == "file") {
      require(!fs::exists(fs::symlink_status(path)), "duplicate file");
      restoreFile(parts.bind(1, entries.integer(0)), path, entries.integer(7));
      files.insert(name);
    } else if (kind == "link") {
      require(files.count(target), "invalid hard link");
      fs::create_hard_link(root / target, path);
      continue;
    } else if (kind == "symlink") {
      fs::create_symlink(target, path);
    } else {
      throw std::runtime_error("invalid entry kind");
    }
    attrs.push_back({path, static_cast<mode_t>(entries.integer(4) & 0777),
                     {entries.integer(5), entries.integer(6)}});
  }
  // Set restrictive permissions and timestamps after populating children.
  for (auto i = attrs.rbegin(); i != attrs.rend(); ++i) {
    timespec times[] = {i->time, i->time};
    checkIo(utimensat(AT_FDCWD, i->path.c_str(), times, AT_SYMLINK_NOFOLLOW) == 0,
            "set mtime", i->path);
    if (!fs::is_symlink(fs::symlink_status(i->path))) {
      kj::AutoCloseFd fd(open(i->path.c_str(), O_RDONLY | O_NOFOLLOW | O_CLOEXEC));
      checkIo(fd.get() >= 0, "open restored file", i->path);
      checkIo(fchmod(fd, i->mode) == 0, "chmod", i->path);
      checkIo(fsync(fd) == 0, "fsync", i->path);
    }
  }
}

// Only touch an owned staging tree. Old app directories can be read-only.
// Never chmod a symlink, including one pointing outside the grain.
void removeTree(const fs::path& path) {
  if (fs::is_directory(fs::symlink_status(path))) {
    fs::permissions(path, fs::perms::owner_all, fs::perm_options::add);
    for (const auto& item: fs::directory_iterator(path)) removeTree(item.path());
  }
  fs::remove(path);
}

class StagingTree {
  fs::path path;
  bool owned = true;
public:
  explicit StagingTree(fs::path path): path(path) {
    require(fs::create_directory(path), "destination already exists", Error::FAILED);
  }
  void release() { owned = false; }
  ~StagingTree() {
    if (owned) {
      try {
        removeTree(path);
      } catch (const std::exception& e) {
        std::cerr << "Snapshot cleanup pending: " << e.what() << std::endl;
      }
    }
  }
};

void initialize(sqlite3* db) {
  // Never reuse a committed version, even if the entire history is deleted.
  exec(db, R"sql(
    CREATE TABLE snapshots(
      version INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL UNIQUE,
      created INTEGER NOT NULL, title TEXT NOT NULL DEFAULT '',
      package_id TEXT NOT NULL, app_version INTEGER NOT NULL, restore_version INTEGER NOT NULL,
      added INTEGER NOT NULL DEFAULT 0, manifest BLOB);
    CREATE TABLE entries(
      id INTEGER PRIMARY KEY, snapshot INTEGER NOT NULL REFERENCES snapshots ON DELETE CASCADE,
      path TEXT NOT NULL, kind TEXT NOT NULL, target TEXT NOT NULL,
      mode INTEGER NOT NULL, mtime INTEGER NOT NULL, ns INTEGER NOT NULL,
      size INTEGER NOT NULL, UNIQUE(snapshot,path));
    CREATE TABLE chunks(hash BLOB PRIMARY KEY, data BLOB NOT NULL) WITHOUT ROWID;
    CREATE TABLE parts(
      entry INTEGER REFERENCES entries ON DELETE CASCADE, position INTEGER,
      hash BLOB NOT NULL REFERENCES chunks, PRIMARY KEY(entry,position)) WITHOUT ROWID;
    CREATE INDEX part_refs ON parts(hash);
    PRAGMA user_version=3;
  )sql");
}

void listSnapshots(sqlite3* db, SnapshotResult::Builder result) {
  auto list = result.initSnapshots(scalar(db, "SELECT count(*) FROM snapshots"));
  Statement rows(db, "SELECT id,version,created,title,package_id,app_version,added,restore_version "
                     "FROM snapshots ORDER BY version DESC");
  uint i = 0;
  while (rows.next()) {
    auto item = list[i++];
    item.setId(rows.text(0));
    item.setVersion(rows.integer(1));
    item.setCreated(rows.integer(2));
    item.setTitle(rows.text(3));
    item.setPackageId(rows.text(4));
    item.setAppVersion(rows.integer(5));
    item.setAddedBytes(rows.integer(6));
    item.setRestoreVersion(rows.integer(7));
  }
}

void apply(sqlite3* db, const fs::path& grain, SnapshotRequest::Reader request,
           SnapshotResult::Builder result) {
  check(sqlite3_busy_timeout(db, 5000), db);
  exec(db, "PRAGMA foreign_keys=ON; PRAGMA auto_vacuum=FULL; PRAGMA synchronous=FULL;");
  Transaction transaction(db, !request.isList() && !request.isCopy());
  auto format = scalar(db, "PRAGMA user_version");
  // A failed first capture can leave an empty SQLite file after rollback.
  if (format == 0 && scalar(db, "SELECT count(*) FROM sqlite_master") == 0) {
    if (request.isList()) return;
    require(request.isCreate(), "no snapshots", Error::MISSING);
  } else {
    require(format == 3, "unknown snapshot format", Error::UNSUPPORTED);
  }

  if (request.isCreate() || request.isRestore() || request.isRename()) {
    auto pages = request.getMaxBytes() / scalar(db, "PRAGMA page_size");
    require(pages > 0 && scalar(db, "PRAGMA max_page_count=" + std::to_string(pages)) <= pages,
            "snapshot budget exceeded", Error::LIMIT);
    if (format == 0) initialize(db);
  }

  auto live = grain / "sandbox";
  switch (request.which()) {
    case SnapshotRequest::LIST:
      listSnapshots(db, result);
      break;
    case SnapshotRequest::CREATE:
      result.setVersion(capture(db, live, request.getCreate()));
      break;
    case SnapshotRequest::RESTORE: {
      auto restoreRequest = request.getRestore();
      auto safety = restoreRequest.getSafety();
      auto version = selectVersion(db, restoreRequest.getId().cStr(),
                                   restoreRequest.getMinVersion(), safety.getAppVersion());
      result.setVersion(capture(db, live, safety, version));
      auto stage = grain / ".rollback";
      StagingTree cleanup(stage);
      restore(db, version, stage);
      fs::permissions(stage, fs::status(live).permissions() & fs::perms::all);
      syncPath(stage);
      syncPath(grain);
      // Before exchange the old sandbox is authoritative. After exchange the
      // safety snapshot is committed and cleanup owns the old sandbox.
      transaction.commit();
      checkIo(syscall(SYS_renameat2, AT_FDCWD, live.c_str(), AT_FDCWD, stage.c_str(),
                      RENAME_EXCHANGE) == 0, "exchange sandbox", stage);
      try {
        syncPath(grain);
      } catch (const std::exception& e) {
        // The exchange already happened. Never encourage retrying this restore.
        std::cerr << "Restored grain, directory sync failed: " << e.what() << std::endl;
      }
      return;
    }
    case SnapshotRequest::COPY: {
      auto copy = request.getCopy();
      auto version = selectVersion(db, copy.getId().cStr(), copy.getMinVersion(), copy.getAppVersion());
      auto dest = grain.parent_path() / copy.getDestination().cStr();
      StagingTree cleanup(dest);
      fs::create_directory(dest / "sandbox");
      restore(db, version, dest / "sandbox");
      syncPath(dest / "sandbox");
      syncPath(dest);
      syncPath(dest.parent_path());
      transaction.commit();
      cleanup.release();
      return;
    }
    case SnapshotRequest::RENAME: {
      auto rename = request.getRename();
      require(rename.getTitle().size() > 0 && rename.getTitle().size() <= 512,
              "invalid snapshot title", Error::FAILED);
      Statement(db, "UPDATE snapshots SET title=? WHERE id=?")
          .bind(1, rename.getTitle().cStr()).bind(2, rename.getId().cStr()).run();
      require(sqlite3_changes(db) == 1, "unknown snapshot", Error::MISSING);
      break;
    }
    case SnapshotRequest::DELETE:
      Statement(db, "DELETE FROM snapshots WHERE id=?").bind(1, request.getDelete().cStr()).run();
      require(sqlite3_changes(db) == 1, "unknown snapshot", Error::MISSING);
      exec(db, "DELETE FROM chunks WHERE NOT EXISTS (SELECT 1 FROM parts WHERE parts.hash=chunks.hash)");
      break;
  }
  transaction.commit();
}

void operate(const fs::path& grain, SnapshotRequest::Reader request, SnapshotResult::Builder result) {
  auto path = grain / "snapshots.sqlite";
  if (!fs::exists(path) && !request.isCreate()) {
    if (request.isList()) return;
    throw Failure(Error::MISSING, "no snapshot database");
  }
  kj::AutoCloseFd lock;
  if (request.isCreate() || request.isRestore()) {
    lock = kj::AutoCloseFd(open(grain.c_str(), O_DIRECTORY | O_RDONLY | O_NOFOLLOW));
    checkIo(lock.get() >= 0, "open grain", grain);
    require(flock(lock, LOCK_EX | LOCK_NB) == 0, "grain still running", Error::BUSY);
    // A crash on either side of RENAME_EXCHANGE can leave a discarded tree.
    // Never infer the current sandbox from the contents of staging.
    removeTree(grain / ".rollback");
  }
  sqlite3* handle = nullptr;
  int rc = sqlite3_open_v2(path.c_str(), &handle,
      SQLITE_OPEN_READWRITE | (request.isCreate() ? SQLITE_OPEN_CREATE : 0), nullptr);
  std::unique_ptr<sqlite3, decltype(&sqlite3_close)> connection(handle, sqlite3_close);
  require(rc == SQLITE_OK, "cannot open " + path.string(), Error::FAILED);
  apply(handle, grain, request, result);
  connection.reset();

  // Accounting is best-effort after commit. Keep this walk in the worker.
  if (!request.isList() && !request.isRename()) {
    auto changed = request.isCopy() ? grain.parent_path() / request.getCopy().getDestination().cStr()
                                    : grain;
    KJ_IF_MAYBE(e, kj::runCatchingExceptions([&]() {
      result.setGrainBytes(recursivelyCountSize(changed.c_str()));
      result.setUsageKnown(true);
    })) {
      KJ_LOG(WARNING, "Snapshot committed, accounting failed", *e);
    }
  }
}

}  // namespace

void runSnapshot(kj::StringPtr grainDir, SnapshotRequest::Reader request,
                 SnapshotResult::Builder result) {
  try {
    operate(grainDir.cStr(), request, result);
    return;
  } catch (const Failure& e) {
    result.setError(e.code);
    std::cerr << "Snapshot failed: " << e.what() << std::endl;
  } catch (const std::system_error& e) {
    auto code = e.code().value();
    if (code == ENOSPC || code == EDQUOT) {
      result.setError(Error::NO_SPACE);
    } else if (code == ENOSYS || code == EOPNOTSUPP || code == EINVAL) {
      result.setError(Error::UNSUPPORTED);
    } else {
      result.setError(Error::FAILED);
    }
    std::cerr << "Snapshot filesystem error: " << e.what() << std::endl;
  } catch (const std::exception& e) {
    result.setError(Error::FAILED);
    std::cerr << "Snapshot failed: " << e.what() << std::endl;
  }
}

kj::MainFunc SnapshotMain::getMain() {
  return kj::MainBuilder(context, "Sandstorm version " SANDSTORM_VERSION,
                         "Process a grain snapshot request from the backend.")
      .expectArg("<grain>", KJ_BIND_METHOD(*this, run))
      .build();
}

bool SnapshotMain::run(kj::StringPtr grainDir) {
  umask(0077);
  capnp::StreamFdMessageReader input(STDIN_FILENO);
  capnp::MallocMessageBuilder output;
  runSnapshot(grainDir, input.getRoot<SnapshotRequest>(), output.initRoot<SnapshotResult>());
  capnp::writeMessageToFd(STDOUT_FILENO, output);
  return true;
}

}  // namespace sandstorm
