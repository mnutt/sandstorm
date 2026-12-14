// Sandstorm - Personal Cloud Sandbox
// Copyright (c) 2026 Sandstorm contributors
// All rights reserved.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//   http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

#include "supervisor.h"
#include <capnp/rpc-twoparty.h>
#include <kj/test.h>
#include <sandstorm/grain.capnp.h>

namespace sandstorm {
namespace {

class TestCore final: public SandstormCore::Server {
public:
  kj::Promise<void> makeChildToken(MakeChildTokenContext context) override {
    KJ_EXPECT(context.getParams().getParent() == kj::arrayPtr("parent", 6).asBytes());
    context.getResults().setToken(kj::arrayPtr("child", 5).asBytes());
    return kj::READY_NOW;
  }

  kj::Promise<void> makeToken(MakeTokenContext context) override {
    KJ_EXPECT(context.getParams().getRef().isAppRef());
    context.getResults().setToken(kj::arrayPtr("session", 7).asBytes());
    return kj::READY_NOW;
  }
};

class TestSession final: public AppPersistent<>::Server {
  kj::Promise<void> save(SaveContext context) override {
    context.getResults().getObjectId().setAs<capnp::Text>("session-id");
    return kj::READY_NOW;
  }
};

class TestView final: public UiView::Server {
  kj::Promise<void> newSession(NewSessionContext context) override {
    AppPersistent<>::Client session = kj::heap<TestSession>();
    context.getResults().setSession(session.castAs<UiSession>());
    return kj::READY_NOW;
  }
};

class PipelinedApp final: public MainView<>::Server {
public:
  explicit PipelinedApp(kj::Promise<void> finish): finish(kj::mv(finish)) {}

  kj::Promise<void> restore(RestoreContext context) override {
    UiView::Client view = kj::heap<TestView>();
    capnp::PipelineBuilder<MainView<>::RestoreResults> pipeline;
    pipeline.setCap(view);
    context.setPipeline(pipeline.build());
    context.getResults().setCap(view);
    return kj::mv(finish);
  }

private:
  kj::Promise<void> finish;
};

KJ_TEST("ordinary calls can use the restore pipeline while save waits for resolution") {
  kj::EventLoop loop;
  kj::WaitScope waitScope(loop);
  auto finish = kj::newPromiseAndFulfiller<void>();
  auto pipe = kj::newTwoWayPipe();
  capnp::TwoPartyClient client(*pipe.ends[0]);
  capnp::TwoPartyClient server(*pipe.ends[1], kj::heap<PipelinedApp>(kj::mv(finish.promise)),
                               capnp::rpc::twoparty::Side::SERVER);
  auto app = client.bootstrap().castAs<MainView<>>();
  SupervisorMembrane membrane(kj::heap<TestCore>());
  auto view = membrane.wrapRestored(app.restoreRequest().send().getCap(), kj::arrayPtr("parent", 6).asBytes());
  auto direct = view.castAs<SystemPersistent>().saveRequest().send();
  auto session = view.castAs<UiView>().newSessionRequest().send();

  // An app may need the first call to complete before it can finish restore().
  KJ_EXPECT(session.poll(waitScope));
  KJ_EXPECT(!direct.poll(waitScope));
  finish.fulfiller->fulfill();
  session.wait(waitScope);
  KJ_EXPECT(direct.wait(waitScope).getSturdyRef() == kj::arrayPtr("child", 5).asBytes());
}

KJ_TEST("a pending save follows a restored capability that resolves outside the grain") {
  class External final: public SystemPersistent::Server {
    kj::Promise<void> save(SaveContext context) override {
      context.getResults().setSturdyRef(kj::arrayPtr("external", 8).asBytes());
      return kj::READY_NOW;
    }
  };

  kj::EventLoop loop;
  kj::WaitScope waitScope(loop);
  SupervisorMembrane membrane(kj::heap<TestCore>());
  auto pending = kj::newPromiseAndFulfiller<capnp::Capability::Client>();
  auto view = membrane.wrapRestored(kj::mv(pending.promise), kj::arrayPtr("parent", 6).asBytes());
  auto save = view.castAs<SystemPersistent>().saveRequest().send();
  pending.fulfiller->fulfill(capnp::reverseMembrane(
      SystemPersistent::Client(kj::heap<External>()), membrane.rootPolicy()));
  KJ_EXPECT(save.wait(waitScope).getSturdyRef() == kj::arrayPtr("external", 8).asBytes());
}

KJ_TEST("only the restored capability saves as a child of the original token") {
  kj::EventLoop loop;
  kj::WaitScope waitScope(loop);
  SupervisorMembrane membrane(kj::heap<TestCore>());

  // MainView.restore() returns a promise. Queue both calls before it resolves, then
  // release the wrappers at the end of the test to exercise the membrane cache.
  auto pending = kj::newPromiseAndFulfiller<capnp::Capability::Client>();
  auto view = membrane.wrapRestored(kj::mv(pending.promise), kj::arrayPtr("parent", 6).asBytes());
  auto direct = view.castAs<SystemPersistent>().saveRequest().send();
  auto session = view.castAs<UiView>().newSessionRequest().send().getSession();
  auto derived = session.castAs<SystemPersistent>().saveRequest().send();
  pending.fulfiller->fulfill(UiView::Client(kj::heap<TestView>()));

  KJ_EXPECT(direct.wait(waitScope).getSturdyRef() == kj::arrayPtr("child", 5).asBytes());
  KJ_EXPECT(derived.wait(waitScope).getSturdyRef() == kj::arrayPtr("session", 7).asBytes());
}

}  // namespace
}  // namespace sandstorm
