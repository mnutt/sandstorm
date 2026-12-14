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

KJ_TEST("Sandcats backend is explicit and preserves legacy configuration") {
  auto disabled = parseTestConfig("PORT=6080\n");
  KJ_EXPECT(disabled.sandcatsBackend == "legacy");
  KJ_EXPECT(disabled.sandcatsHostname.size() == 0);
  auto legacy = parseTestConfig("SANDCATS_BASE_DOMAIN=sandcats.io\n");
  KJ_EXPECT(legacy.sandcatsBackend == "legacy");
  KJ_EXPECT(legacy.sandcatsHostname == "sandcats.io");
  auto modern = parseTestConfig("SANDCATS_BACKEND=sandhost\n");
  KJ_EXPECT(modern.sandcatsHostname == "sandcats.org");
  auto custom = parseTestConfig("SANDCATS_BASE_DOMAIN=sandhost.org\n"
      "SANDCATS_BACKEND=sandhost\n");
  KJ_EXPECT(custom.sandcatsHostname == "sandhost.org");
}

KJ_TEST("Reject an unknown Sandcats backend") {
  KJ_EXPECT_THROW_MESSAGE("Invalid SANDCATS_BACKEND", parseTestConfig("SANDCATS_BACKEND=typo\n"));
}

}  // namespace
}  // namespace sandstorm
