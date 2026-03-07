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

#include "gateway.h"
#include <kj/test.h>

namespace sandstorm {
namespace {

class TestShell final: public kj::HttpService {
public:
  kj::Promise<void> request(kj::HttpMethod method, kj::StringPtr url,
      const kj::HttpHeaders& headers, kj::AsyncInputStream& body, Response& response) override {
    KJ_EXPECT(url == "/pwa-service-worker.js");
    response.send(200, "OK", headers, uint64_t(0));
    return kj::READY_NOW;
  }
};

KJ_TEST("service worker script requests are denied only on grain UI hosts") {
  kj::EventLoop loop;
  kj::WaitScope waitScope(loop);
  kj::TimerImpl timer(kj::origin<kj::TimePoint>());
  kj::HttpHeaderTable::Builder builder;
  GatewayService::Tables tables(builder);
  auto dest = builder.add("Sec-Fetch-Dest");
  auto headerTable = builder.build();
  TestShell shell;
  auto shellClient = kj::newHttpClient(shell);

  for (bool relaxed: {false, true}) {
    GatewayService gateway(timer, *shellClient, nullptr, tables, "https://example.test",
        "*.example.test", nullptr, relaxed);
    auto cleanup = gateway.cleanupLoop();
    auto client = kj::newHttpClient(gateway);
    kj::HttpHeaders headers(*headerTable);
    headers.set(kj::HttpHeaderId::HOST, "ui-test.example.test");
    // This gateway-handled URL gives an observable success without opening a grain session.
    auto initUrl = "/_sandstorm-init?sessionid=test&path=/"_kj;
    auto status = [&](kj::StringPtr path) {
      auto req = client->request(kj::HttpMethod::GET, path, headers, uint64_t(0));
      req.body = nullptr;
      return req.response.wait(waitScope).statusCode;
    };

    headers.set(dest, "worker");
    KJ_EXPECT(status(initUrl) == 303);
    headers.set(dest, "sharedworker");
    KJ_EXPECT(status(initUrl) == 303);
    headers.set(dest, "serviceworker");
    KJ_EXPECT(status(initUrl) == 403);
    headers.unset(dest);
    headers.add("Service-Worker", "script");
    KJ_EXPECT(status(initUrl) == 403);
    headers.set(kj::HttpHeaderId::HOST, "example.test");
    KJ_EXPECT(status("/pwa-service-worker.js") == 200);
  }
}

}  // namespace
}  // namespace sandstorm
