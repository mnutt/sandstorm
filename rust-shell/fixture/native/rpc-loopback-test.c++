#include <sandstorm/ip.capnp.h>
#include <capnp/rpc-twoparty.h>
#include <kj/test.h>
#include <kj/debug.h>

namespace sandstorm {
namespace {

class Echo final: public TcpPort::Server {
  kj::Promise<void> connect(ConnectContext context) override {
    context.getResults().setUpstream(context.getParams().getDownstream());
    return kj::READY_NOW;
  }
};

class Recorder final: public ByteStream::Server {
public:
  Recorder(bool promise, uint& calls): promise(promise), calls(calls) {}
  bool promise;
  uint& calls;
  kj::Maybe<kj::Promise<capnp::Capability::Client>> shortenPath() override {
    if (promise) return kj::Promise<capnp::Capability::Client>(kj::NEVER_DONE);
    return nullptr;
  }
  kj::Promise<void> expectSize(ExpectSizeContext context) override {
    KJ_REQUIRE(context.getParams().getSize() == calls);
    ++calls;
    return kj::READY_NOW;
  }
};

void checkLoopback(bool promise) {
  // Like a Powerbox claim returning to its provider via the backend and shell.
  kj::EventLoop loop;
  kj::WaitScope wait(loop);
  auto front = kj::newTwoWayPipe();
  auto back = kj::newTwoWayPipe();
  using capnp::TwoPartyClient;
  using capnp::rpc::twoparty::Side;
  TwoPartyClient caller(*front.ends[0]);
  TwoPartyClient toShell(*back.ends[0]);
  TwoPartyClient proxy(*front.ends[1], toShell.bootstrap(), Side::SERVER);
  TwoPartyClient shell(*back.ends[1], kj::heap<Echo>(), Side::SERVER);
  auto request = caller.bootstrap().castAs<TcpPort>().connectRequest();
  uint calls = 0;
  request.setDownstream(kj::heap<Recorder>(promise, calls));
  auto result = request.send();
  auto pipeline = result.getUpstream();
  auto call = [](ByteStream::Client& cap, uint n) {
    auto req = cap.expectSizeRequest();
    req.setSize(n);
    return req.send();
  };
  auto first = call(pipeline, 0);
  auto second = call(pipeline, 1);
  result.wait(wait);
  auto third = call(pipeline, 2);
  first.wait(wait);
  second.wait(wait);
  third.wait(wait);
  KJ_EXPECT(calls == 3);
}

KJ_TEST("a capability returned through a proxy preserves pipelined call order") {
  checkLoopback(false);
}

KJ_TEST("a loopback does not wait for the caller's own promise to settle") {
  checkLoopback(true);
}

}  // namespace
}  // namespace sandstorm
