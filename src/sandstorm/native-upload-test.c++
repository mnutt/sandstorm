#include "gateway.h"
#include <kj/test.h>
#include <kj/timer.h>
#include <kj/vector.h>

namespace sandstorm {
namespace {

class UploadService final: public kj::HttpService {
public:
  explicit UploadService(const kj::HttpHeaderTable& table): table(table) {}
  kj::Promise<void> request(kj::HttpMethod method, kj::StringPtr url, const kj::HttpHeaders& headers,
                            kj::AsyncInputStream& body, Response& response) override {
    if (url == "/unused" || url.startsWith("/profile-picture?")) {
      ++rejected;
      response.send(404, "Not Found", kj::HttpHeaders(table), uint64_t(0));
      return kj::READY_NOW;
    }
    if (url == "/upload-backup/fixture" || url == "/upload-package?fixture=1") {
      ++rejected;
      kj::HttpHeaders headers(table);
      headers.set(kj::HttpHeaderId::CONNECTION, "close");
      auto out = response.send(413, "Content Too Large", headers, 5);
      return out->write("limit", 5).attach(kj::mv(out));
    }
    return body.readAllText(16).then([this, &response](kj::String bytes) {
      KJ_EXPECT(bytes == "abcd");
      ++accepted;
      response.send(204, "No Content", kj::HttpHeaders(table), uint64_t(0));
    });
  }
  unsigned rejected = 0;
  unsigned accepted = 0;
private:
  const kj::HttpHeaderTable& table;
};

// Real HTTP parsers and a real connection pool, using only local in-memory pipes.
class LocalAddress final: public kj::NetworkAddress {
public:
  explicit LocalAddress(kj::HttpServer& server): server(server) {}
  kj::Promise<kj::Own<kj::AsyncIoStream>> connect() override {
    auto pipe = kj::newTwoWayPipe();
    connections.add(server.listenHttp(kj::mv(pipe.ends[0])).eagerlyEvaluate(nullptr));
    return kj::mv(pipe.ends[1]);
  }
  kj::Own<kj::ConnectionReceiver> listen() override { KJ_UNIMPLEMENTED("fixture"); }
  kj::Own<kj::NetworkAddress> clone() override { KJ_UNIMPLEMENTED("fixture"); }
  kj::String toString() override { return kj::str("local upload fixture"); }
  kj::Vector<kj::Promise<void>> connections;
private:
  kj::HttpServer& server;
};

KJ_TEST("native upload rejection completes with a pending body and safely serves the next upload") {
  auto io = kj::setupAsyncIo();
  auto& wait = io.waitScope;
  kj::TimerImpl timer(kj::origin<kj::TimePoint>());
  kj::HttpHeaderTable::Builder builder;
  auto realIp = builder.add("X-Real-Ip");
  auto table = builder.build();
  UploadService uploads(*table);
  kj::HttpServer upstream(timer, *table, uploads);
  LocalAddress address(upstream);
  auto client = kj::newHttpClient(timer, *table, address);
  auto adapter = util::http::newNativeShellHttpService(*client,
      WildcardMatcher("*.LOCALHOST:443", "https").makeHost("static"));
  auto peer = io.provider->newTwoWayPipe();
  RealIpService listener(*adapter, realIp, *peer.ends[0], *table, "https");
  kj::HttpServer gateway(timer, *table, listener);

  struct Rejection {
    kj::StringPtr host;
    kj::StringPtr path;
    kj::StringPtr nextPath;
    uint status;
  };
  const Rejection cases[] = {
    {"STATIC.localhost:443", "/unused", "/accepted", 404},
    {"shell.localhost:7443", "/profile-picture?account=local", "/profile-picture", 404},
    {"shell.localhost:7443", "/upload-backup/fixture", "/upload-backup/accepted", 413},
    {"shell.localhost:7443", "/upload-package?fixture=1", "/upload-package", 413},
  };
  for (const auto& test: cases) {
    auto pipe = kj::newTwoWayPipe();
    auto listening = gateway.listenHttp(kj::mv(pipe.ends[0])).eagerlyEvaluate(nullptr);
    auto browser = kj::newHttpClient(*table, *pipe.ends[1]);
    kj::HttpHeaders headers(*table);
    headers.set(kj::HttpHeaderId::HOST, test.host);
    auto upload = browser->request(kj::HttpMethod::POST, test.path, headers, 4);
    // Delay all four bytes of a small upload.
    KJ_ASSERT(upload.response.poll(wait), "gateway waited for the remainder of the upload");
    {
      auto reply = upload.response.wait(wait);
      KJ_EXPECT(reply.statusCode == test.status);
      auto body = reply.body->readAllText();
      KJ_ASSERT(body.poll(wait), "gateway delayed the rejection body");
      KJ_EXPECT(body.wait(wait) == (test.status == 413 ? "limit"_kj : ""_kj));
    }
    auto connectionsAtRejection = address.connections.size();

    // The downstream server drains the remaining four bytes. Its client can reuse
    // this same HTTP connection, but the truncated upstream stream must be retired.
    upload.body->write("abcd", 4).wait(wait);
    upload.body = nullptr;
    auto next = browser->request(kj::HttpMethod::POST, test.nextPath, headers, 4);
    next.body->write("abcd", 4).wait(wait);
    next.body = nullptr;
    KJ_EXPECT(next.response.wait(wait).statusCode == 204);
    KJ_EXPECT(address.connections.size() == connectionsAtRejection + 1);

    // A browser can instead stop a chunked upload after the final response.
    // KJ should then close this connection after its normal drain grace.
    auto stopped = browser->request(kj::HttpMethod::POST, test.path, headers);
    stopped.body->write("a", 1).wait(wait);
    KJ_ASSERT(stopped.response.poll(wait));
    {
      auto reply = stopped.response.wait(wait);
      KJ_EXPECT(reply.statusCode == test.status);
      auto body = reply.body->readAllText();
      KJ_ASSERT(body.poll(wait));
      KJ_EXPECT(body.wait(wait) == (test.status == 413 ? "limit"_kj : ""_kj));
    }
    KJ_ASSERT(!listening.poll(wait));
    timer.advanceTo(timer.now() + 2 * kj::SECONDS);
    KJ_ASSERT(listening.poll(wait), "gateway did not finish its canceled-upload grace period");
    listening.wait(wait);
  }
  KJ_EXPECT(uploads.rejected == 8 && uploads.accepted == 4);
}

}  // namespace
}  // namespace sandstorm
