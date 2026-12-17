// Invoked by the recovery harness in a private, disposable installation.
#include <sandstorm/backend.capnp.h>
#include <capnp/ez-rpc.h>
#include <kj/debug.h>
#include <filesystem>
#include <fstream>

namespace fs = std::filesystem;

int main(int argc, char** argv) {
  KJ_REQUIRE(argc == 7);
  KJ_REQUIRE(fs::current_path().filename().string().rfind("tmp-sandstorm.", 0) == 0);
  const auto owner = argv[1];
  const auto archive = argv[5];
  const auto target = argv[6];
  for (std::string id: {archive, target}) {
    KJ_REQUIRE(id.size() == 32 && id.find_first_not_of("0123456789abcdef") == std::string::npos);
  }
  auto directory = fs::path("var/sandstorm/grains") / target;
  capnp::EzRpcClient client("unix:var/sandstorm/socket/rust-shell-backend");
  auto backend = client.getMain<sandstorm::Backend>();
  auto& wait = client.getWaitScope();
  auto restore = [&](const char* backupId, const char* grainId) {
    auto request = backend.restoreGrainRequest();
    request.setBackupId(backupId);
    request.setOwnerId(owner);
    request.setGrainId(grainId);
    return request.send();
  };
  auto remove = [&]() {
    auto request = backend.deleteGrainRequest();
    request.setOwnerId(owner);
    request.setGrainId(target);
    return request.send();
  };
  auto discard = [&]() {
    auto request = backend.deleteBackupRequest();
    request.setBackupId(archive);
    request.send().wait(wait);
  };
  auto rejected = [&](auto promise) {
    KJ_REQUIRE(kj::runCatchingExceptions([&]() { promise.wait(wait); }) != nullptr);
  };
  const auto invalidIds = {"", "../escape", "abcdefgh/other"};
  for (auto invalid: invalidIds) {
    auto request = backend.uploadBackupRequest();
    request.setBackupId(invalid);
    rejected(request.send());
    rejected(restore(invalid, target));
  }
  {
    auto request = backend.uploadBackupRequest();
    request.setBackupId(archive);
    auto stream = request.send().wait(wait).getStream();
    auto write = stream.writeRequest();
    write.setData(kj::str("not a zip archive").asBytes());
    write.send().wait(wait);
    stream.doneRequest().send().wait(wait);
  }
  rejected(restore(archive, target));
  KJ_REQUIRE(!fs::exists(directory));

  // Failed extraction must leave a pre-existing directory intact.
  KJ_REQUIRE(fs::create_directory(directory));
  auto sentinel = directory / "sentinel";
  std::ofstream(sentinel) << "keep";
  rejected(restore(archive, target));
  std::string contents;
  std::ifstream(sentinel) >> contents;
  KJ_REQUIRE(contents == "keep");
  remove().wait(wait);
  discard();

  auto backup = backend.backupGrainRequest();
  backup.setBackupId(archive);
  backup.setOwnerId(owner);
  backup.setGrainId(argv[2]);
  auto info = backup.initInfo();
  info.setAppId(argv[3]);
  info.setAppVersion(std::stoul(argv[4]));
  info.setTitle("Restore lifecycle test");
  backup.send().wait(wait);
  for (auto invalid: invalidIds) rejected(restore(archive, invalid));
  KJ_REQUIRE(restore(archive, target).wait(wait).getInfo().getTitle() == "Restore lifecycle test");
  KJ_REQUIRE(fs::is_directory(directory / "sandbox"));
  remove().wait(wait);

  // Issue both calls on one connection without awaiting extraction.
  auto restored = restore(archive, target);
  auto removed = remove();
  restored.wait(wait);
  removed.wait(wait);
  KJ_REQUIRE(!fs::exists(directory));
  discard();
}
