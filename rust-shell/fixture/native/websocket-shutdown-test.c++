#include <kj/compat/http.h>
#include <kj/debug.h>
#include <kj/test.h>

namespace sandstorm {
namespace {

using kj::byte;
using kj::uint;

KJ_TEST("WebSocket proxy abort and upstream EOF half-close the TLS writer only once") {
  kj::EventLoop loop;
  kj::WaitScope wait(loop);
  class TlsWriter final: public kj::AsyncIoStream {
  public:
    uint shutdowns = 0;
    void shutdownWrite() override { KJ_REQUIRE(++shutdowns == 1, "already called shutdownWrite()"); }
    kj::Promise<size_t> tryRead(void*, size_t, size_t) override { return kj::NEVER_DONE; }
    kj::Promise<void> write(const void*, size_t) override { return kj::READY_NOW; }
    kj::Promise<void> write(kj::ArrayPtr<const kj::ArrayPtr<const byte>>) override { return kj::READY_NOW; }
    kj::Promise<void> whenWriteDisconnected() override { return kj::NEVER_DONE; }
  };
  class Mask final: public kj::EntropySource {
    void generate(kj::ArrayPtr<byte>) override { KJ_FAIL_ASSERT("no frames sent in this test"); }
  } mask;

  auto pipe = kj::newTwoWayPipe();
  auto upstream = kj::newWebSocket(kj::mv(pipe.ends[0]), mask);
  auto tls = kj::heap<TlsWriter>();
  auto& writer = *tls;
  auto downstream = kj::newWebSocket(kj::mv(tls), nullptr);
  auto pumping = upstream->pumpTo(*downstream);
  downstream->abort();
  pipe.ends[1]->shutdownWrite();
  pumping.wait(wait);
  KJ_EXPECT(writer.shutdowns == 1);
}

}  // namespace
}  // namespace sandstorm
