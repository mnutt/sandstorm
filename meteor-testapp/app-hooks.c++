// The Meteor fixture sends one scheduled callback ID per line. Keep the
// bridge connection open so a fresh grain can also restore earlier jobs.
#include <capnp/rpc-twoparty.h>
#include <kj/async-io.h>
#include <kj/debug.h>
#include <sandstorm/sandstorm-http-bridge.capnp.h>
#include <sandstorm/test-app/test-app.capnp.h>
#include <iostream>

namespace sandstorm::testapp {
namespace {

class Callback final: public PersistentCallback::Server {
public:
  explicit Callback(kj::String id): id(kj::mv(id)) {}

  kj::Promise<void> save(SaveContext context) override {
    context.getResults().initObjectId().setText(id);
    context.getResults().initLabel().setDefaultText("Test callback");
    return kj::READY_NOW;
  }

  kj::Promise<void> run(RunContext context) override {
    std::cout << "Running callback: " << id.cStr() << std::endl;
    context.getResults().setCancelFutureRuns(true);
    return kj::READY_NOW;
  }

private:
  kj::String id;
};

class Hooks final: public AppHooks<ObjectId>::Server {
public:
  kj::Promise<void> restore(RestoreContext context) override {
    auto id = context.getParams().getObjectId().getText();
    std::cout << "Restoring callback: " << id.cStr() << std::endl;
    context.getResults().setCap(kj::heap<Callback>(kj::heapString(id)));
    return kj::READY_NOW;
  }

  kj::Promise<void> drop(DropContext) override { return kj::READY_NOW; }
};

}  // namespace
}  // namespace sandstorm::testapp

int main() {
  auto io = kj::setupAsyncIo();
  auto address = io.provider->getNetwork().parseAddress("unix:/tmp/sandstorm-api").wait(io.waitScope);
  auto socket = address->connect().wait(io.waitScope);
  capnp::TwoPartyClient client(*socket, kj::heap<sandstorm::testapp::Hooks>());
  auto bridge = client.bootstrap().castAs<sandstorm::SandstormHttpBridge>();
  auto api = bridge.getSandstormApiRequest().send().getApi();
  auto input = io.lowLevelProvider->wrapInputFd(0);
  char id[128];
  size_t size = 0;
  while (input->tryRead(id + size, 1, 1).wait(io.waitScope)) {
    if (id[size] != '\n') {
      ++size;
      KJ_REQUIRE(size < sizeof(id));
      continue;
    }
    auto request = api.scheduleRequest();
    request.initName().setDefaultText("test job");
    request.setCallback(kj::heap<sandstorm::testapp::Callback>(kj::heapString(id, size)));
    request.getSchedule().setPeriodic(sandstorm::SchedulingPeriod::HOURLY);
    request.send().wait(io.waitScope);
    size = 0;
  }
}
