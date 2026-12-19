#include "config.h"
#include <kj/debug.h>
#include <kj/test.h>
#include <cstdio>

namespace sandstorm {
namespace {

Config parseTestConfig(kj::StringPtr text) {
  auto file = tmpfile();
  KJ_REQUIRE(file != nullptr);
  KJ_DEFER(fclose(file));
  KJ_REQUIRE(fwrite(text.begin(), 1, text.size(), file) == text.size());
  KJ_REQUIRE(fflush(file) == 0);
  return readConfig(kj::str("/proc/self/fd/", fileno(file)).cStr(), false);
}

Config parse(kj::StringPtr extra) {
  return parseTestConfig(kj::str("PORT=6080\nHTTPS_PORT=443\nBASE_URL=https://example.test\n",
      "MONGO_PORT=6081\n", extra, "\n"));
}

KJ_TEST("Rust runs as the primary shell only") {
  KJ_EXPECT(!parse("").rustShellOnly);
  KJ_EXPECT(parse("RUST_SHELL_ONLY=yes").rustShellOnly);
}

KJ_TEST("Standalone Rust shell accepts local HTTP only on loopback") {
  auto local = [](kj::StringPtr extra) {
    return parseTestConfig(kj::str("PORT=6080\nRUST_SHELL_ONLY=true\n"
        "BASE_URL=http://sandstorm.localhost:6080\n", extra, "\n"));
  };
  KJ_EXPECT(local("").rootUrl == "http://sandstorm.localhost:6080");
  KJ_EXPECT_THROW_MESSAGE("requires", local("BIND_IP=0.0.0.0"));
  KJ_EXPECT_THROW_MESSAGE("requires", local("BASE_URL=http://notlocalhost:6080"));
  KJ_EXPECT_THROW_MESSAGE("requires", local("BASE_URL=http://localhost:6080@other.test"));
  KJ_EXPECT_THROW_MESSAGE("requires", local("HTTPS_PORT=443"));
}

KJ_TEST("Rust frontend development proxy is opt-in and rejects conflicting ports") {
  KJ_EXPECT(parse("RUST_SHELL_ONLY=yes").rustShellDevPort == nullptr);
  auto config = parse("RUST_SHELL_ONLY=yes\nRUST_SHELL_DEV_PORT=5173");
  KJ_EXPECT(KJ_REQUIRE_NONNULL(config.rustShellDevPort) == 5173);
  KJ_EXPECT_THROW_MESSAGE("requires", parse("RUST_SHELL_DEV_PORT=5173"));
  KJ_EXPECT_THROW_MESSAGE("invalid", parse("RUST_SHELL_ONLY=yes\nRUST_SHELL_DEV_PORT=0"));
  KJ_EXPECT_THROW_MESSAGE("conflicts", parse("RUST_SHELL_ONLY=yes\nRUST_SHELL_DEV_PORT=443"));
}

}  // namespace
}  // namespace sandstorm
