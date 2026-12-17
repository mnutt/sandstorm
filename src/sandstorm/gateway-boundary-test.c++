#include "gateway.h"
#include "gateway-http.h"
#include <sandstorm/api-session.capnp.h>
#include <arpa/inet.h>
#include <kj/test.h>
#include <kj/compat/gzip.h>

namespace sandstorm {
namespace {

class Input final: public kj::AsyncInputStream {
public:
  Input(size_t size = 0, bool known = true): size(size), known(known) {}
  explicit Input(kj::ArrayPtr<const byte> data): size(data.size()), known(true), data(data) {}
  kj::Maybe<uint64_t> tryGetLength() override {
    if (known) return size - consumed;
    return nullptr;
  }
  kj::Promise<size_t> tryRead(void* p, size_t min, size_t max) override {
    size_t n = kj::min(size - consumed, max);
    if (data != nullptr) memcpy(p, data.begin() + consumed, n);
    else memset(p, 'a', n);
    consumed += n;
    return n;
  }
  size_t consumed = 0;
private:
  size_t size;
  bool known;
  kj::ArrayPtr<const byte> data;
};

class Sink final: public kj::AsyncOutputStream {
public:
  kj::Promise<void> write(const void*, size_t) override { return kj::READY_NOW; }
  kj::Promise<void> write(kj::ArrayPtr<const kj::ArrayPtr<const byte>>) override { return kj::READY_NOW; }
  kj::Promise<void> whenWriteDisconnected() override { return kj::NEVER_DONE; }
};

class Response final: public kj::HttpService::Response {
public:
  Response(const kj::HttpHeaderTable& table): headers(table) {}
  kj::Own<kj::AsyncOutputStream> send(uint status, kj::StringPtr, const kj::HttpHeaders& out,
                                      kj::Maybe<uint64_t>) override {
    code = status;
    headers = out.clone();
    return kj::heap<Sink>();
  }
  kj::Own<kj::WebSocket> acceptWebSocket(const kj::HttpHeaders&) override { KJ_UNIMPLEMENTED("test"); }
  uint code = 0;
  kj::HttpHeaders headers;
};

class Shell final: public kj::HttpService {
public:
  kj::Promise<void> request(kj::HttpMethod, kj::StringPtr, const kj::HttpHeaders& headers,
      kj::AsyncInputStream&, Response& out) override {
    out.send(204, "No Content", headers, uint64_t(0));
    return kj::READY_NOW;
  }
};

class Api final: public ApiSession::Server {
public:
  kj::Promise<void> copy(CopyContext ctx) override { return record(ctx); }
  kj::Promise<void> move(MoveContext ctx) override { return record(ctx); }
  kj::Promise<void> get(GetContext ctx) override {
    ctx.getResults().initNoContent();
    return kj::READY_NOW;
  }
  class Stream final: public WebSession::RequestStream::Server {
  public:
    Stream(size_t& written): written(written) {}
    kj::Promise<void> write(WriteContext ctx) override {
      written += ctx.getParams().getData().size();
      return kj::READY_NOW;
    }
    kj::Promise<void> done(DoneContext) override { return kj::READY_NOW; }
    kj::Promise<void> getResponse(GetResponseContext ctx) override {
      ctx.getResults().initNoContent();
      return kj::READY_NOW;
    }
  private:
    size_t& written;
  };
  kj::Promise<void> postStreaming(PostStreamingContext ctx) override {
    if (!streaming) KJ_UNIMPLEMENTED("streaming");
    ctx.getResults().setStream(kj::heap<Stream>(written));
    return kj::READY_NOW;
  }
  bool streaming = false;
  size_t written = 0;
  uint mutations = 0;
private:
  template <typename Context>
  kj::Promise<void> record(Context& ctx) {
    KJ_EXPECT(ctx.getParams().getPath() == "from");
    KJ_EXPECT(ctx.getParams().getDestination() == "to%20file");
    ++mutations;
    ctx.getResults().initNoContent();
    return kj::READY_NOW;
  }
};

class Router final: public GatewayRouter::Server {
public:
  Router(ApiSession::Client api): api(kj::mv(api)) {}
  kj::Promise<void> openApiSession(OpenApiSessionContext ctx) override {
    ++opens;
    auto params = ctx.getParams().getParams();
    if (params.hasRemoteAddress()) {
      ++addressOpens;
      KJ_EXPECT(params.getRemoteAddress().getUpper64() == 0);
      KJ_EXPECT(params.getRemoteAddress().getLower64() == 0x0000ffffc0000208ull);
    }
    ctx.getResults().setSession(api);
    return kj::READY_NOW;
  }
  kj::Promise<void> keepaliveApiToken(KeepaliveApiTokenContext ctx) override {
    ++renewals;
    ctx.getResults().setValid(true);
    return kj::READY_NOW;
  }
  kj::Promise<void> getApiHostResource(GetApiHostResourceContext ctx) override {
    ctx.getResults().initResource().setBody("ok"_kj.asBytes());
    return kj::READY_NOW;
  }
  kj::Promise<void> routeForeignHostname(RouteForeignHostnameContext ctx) override {
    auto info = ctx.getResults().initInfo();
    info.setStandalone();
    info.setTtlSeconds(30);
    return kj::READY_NOW;
  }
  uint opens = 0, addressOpens = 0, renewals = 0;
private:
  ApiSession::Client api;
};

class Fixture {
public:
  kj::AsyncIoContext io = kj::setupAsyncIo();
  kj::HttpHeaderTable::Builder builder;
  GatewayService::Tables tables{builder};
  kj::HttpHeaderId destination = builder.add("Destination"), auth = builder.add("Authorization"),
      cookie = builder.add("Cookie"), vary = builder.add("Vary"), ip = builder.add("X-Real-IP"),
      passthrough = builder.add("X-Sandstorm-Passthrough"),
      keepalive = builder.add("X-Sandstorm-Token-Keepalive");
  kj::Own<kj::HttpHeaderTable> table = builder.build();
  Shell shell;
  kj::Own<kj::HttpClient> shellClient = kj::newHttpClient(shell);
  kj::Own<Api> api = kj::heap<Api>();
  Api& app = *api;
  kj::Own<Router> router = kj::heap<Router>(kj::mv(api));
  Router& backend = *router;
  GatewayService gateway{io.provider->getTimer(), *shellClient, kj::mv(router), tables,
      "https://example.org", "*.example.org", nullptr, false};
  kj::Promise<void> purge = gateway.cleanupLoop();
  kj::HttpHeaders headers{*table};

  Response send(kj::HttpService& service, kj::HttpMethod method, kj::StringPtr path) {
    Input empty;
    Response response(*table);
    service.request(method, path, headers, empty, response).wait(io.waitScope);
    return response;
  }
};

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

KJ_TEST("grain requests wait for the Rust app router at startup and across reconnect attempts") {
  class Source final: public TlsKeySource::Server {
  public:
    explicit Source(kj::StringPtr cookie): cookie(cookie) {}
    kj::StringPtr cookie;
    class Apps final: public GatewayRouter::Server {
    public:
      explicit Apps(kj::StringPtr cookie): cookie(cookie) {}
      kj::StringPtr cookie;
      kj::Promise<void> openUiSession(OpenUiSessionContext ctx) override {
        KJ_EXPECT(ctx.getParams().getSessionCookie() == cookie);
        ctx.getResults().setParentOrigin("https://example.org");
        ctx.getResults().setSession(kj::heap<Api>());
        return kj::READY_NOW;
      }
    };
    kj::Promise<void> appRouter(AppRouterContext ctx) override {
      ctx.getResults().setRouter(kj::heap<Apps>(cookie));
      return kj::READY_NOW;
    }
  };

  Fixture f;
  f.gateway.setRustShellService(f.shell, true);
  f.headers.set(kj::HttpHeaderId::HOST, "ui-test.example.org");
  f.headers.set(f.cookie, "sandstorm-sid=ro-current");
  Input empty;
  Response response(*f.table);
  auto first = f.gateway.request(kj::HttpMethod::GET, "/", f.headers, empty, response);
  KJ_EXPECT(!first.poll(f.io.waitScope));
  f.gateway.connectAppRouter(kj::heap<Source>("ro-current"));
  first.wait(f.io.waitScope);
  KJ_EXPECT(response.code == 204);

  f.gateway.waitForAppRouter();
  f.headers.set(f.cookie, "sandstorm-sid=ro-after-restart");
  Response afterRestart(*f.table);
  auto next = f.gateway.request(kj::HttpMethod::GET, "/", f.headers, empty, afterRestart);
  KJ_EXPECT(!next.poll(f.io.waitScope));
  f.gateway.waitForAppRouter();  // A failed socket connection must preserve the queued open.
  KJ_EXPECT(!next.poll(f.io.waitScope));
  f.headers.set(kj::HttpHeaderId::HOST, "api-16719a7fb79cf2ceff83a1ca7a7f9455.example.org");
  KJ_EXPECT(f.send(f.gateway, kj::HttpMethod::GET, "/discovery").code == 503);
  f.headers.set(f.auth, "Bearer example");
  f.headers.set(f.keepalive, "1000");
  KJ_EXPECT(f.send(f.gateway, kj::HttpMethod::POST, "/").code == 503);
  f.gateway.connectAppRouter(kj::heap<Source>("ro-after-restart"));
  next.wait(f.io.waitScope);
  KJ_EXPECT(afterRestart.code == 204);
}

KJ_TEST("Rust-only cutover retires old UI sessions without contacting Meteor") {
  Fixture f;
  f.gateway.setRustShellService(f.shell, true);
  f.headers.set(kj::HttpHeaderId::HOST, "ui-test.example.org");
  KJ_EXPECT(f.send(f.gateway, kj::HttpMethod::GET, "/").code == 403);
  f.headers.set(f.cookie, "sandstorm-sid=previous-session");
  KJ_EXPECT(f.send(f.gateway, kj::HttpMethod::GET, "/").code == 410);
  KJ_EXPECT(f.send(f.gateway, kj::HttpMethod::GET,
      "/_sandstorm-init?sessionid=previous-session&path=%2F").code == 410);
  KJ_EXPECT(f.send(f.gateway, kj::HttpMethod::GET,
      "/_sandstorm-init?sessionid=ro-current&path=%2F").code == 303);
}

KJ_TEST("API routes bind discovery and renewal to the endpoint and normalize DAV paths") {
  Fixture f;
  constexpr auto host = "api-16719a7fb79cf2ceff83a1ca7a7f9455.example.org"_kj;
  f.headers.set(kj::HttpHeaderId::HOST, host);
  for (auto method: {kj::HttpMethod::GET, kj::HttpMethod::HEAD}) {
    auto response = f.send(f.gateway, method, "/discovery");
    KJ_EXPECT(response.code == 200 && response.headers.get(f.vary).orDefault("") == "Authorization");
  }
  f.headers.set(f.destination, "https://api-16719a7fb79cf2ceff83a1ca7a7f9455.example.org/.sandstorm-token/example/to%20file");
  for (auto method: {kj::HttpMethod::COPY, kj::HttpMethod::MOVE}) {
    auto response = f.send(f.gateway, method, "/.sandstorm-token/example/from");
    KJ_EXPECT(response.code == 204);
  }
  KJ_EXPECT(f.app.mutations == 2 && f.backend.opens == 1);
  f.headers.set(f.auth, "Bearer example");
  f.headers.set(f.keepalive, "1000");
  KJ_EXPECT(f.send(f.gateway, kj::HttpMethod::POST, "/").code == 200);
  f.headers.set(kj::HttpHeaderId::HOST, "api-other.example.org");
  KJ_EXPECT(f.send(f.gateway, kj::HttpMethod::POST, "/").code == 403 && f.backend.renewals == 1);
  f.headers.unset(f.keepalive);
  KJ_EXPECT(f.send(f.gateway, kj::HttpMethod::GET, "/").code == 403 && f.backend.opens == 1);
  f.headers.set(kj::HttpHeaderId::HOST, "api.example.org");
  f.headers.set(f.passthrough, "address");
  for (auto address: {"192.0.2.8", "::ffff:c000:208", "unavailable", "unknown"}) {
    f.headers.set(f.ip, address);
    KJ_EXPECT(f.send(f.gateway, kj::HttpMethod::GET, "/").code == 204);
  }
  KJ_EXPECT(f.backend.opens == 2 && f.backend.addressOpens == 1);
}

// Supply the same peer information that the server obtains from getpeername(),
// keeping all listener-policy checks in process.
class Peer final: public kj::AsyncIoStream {
public:
  Peer(const char* ip) {
    address.sin_family = AF_INET;
    KJ_REQUIRE(inet_pton(AF_INET, ip, &address.sin_addr) == 1);
  }
  void getpeername(struct sockaddr* out, uint* size) override {
    KJ_REQUIRE(*size >= sizeof(address));
    memcpy(out, &address, sizeof(address));
    *size = sizeof(address);
  }
  kj::Promise<size_t> tryRead(void*, size_t, size_t) override { KJ_UNIMPLEMENTED("test"); }
  kj::Promise<void> write(const void*, size_t) override { KJ_UNIMPLEMENTED("test"); }
  kj::Promise<void> write(kj::ArrayPtr<const kj::ArrayPtr<const byte>>) override { KJ_UNIMPLEMENTED("test"); }
  kj::Promise<void> whenWriteDisconnected() override { return kj::NEVER_DONE; }
  void shutdownWrite() override {}
private:
  struct sockaddr_in address = {};
};

KJ_TEST("primary, alternate, and Rust-secondary listeners apply canonical Host and peer policy") {
  Fixture f;
  Peer direct("192.0.2.8"), proxy("127.0.0.1");
  RealIpService primary(f.gateway, f.ip, direct, *f.table, "https");
  RealIpService secondary(f.shell, f.ip, direct, *f.table, "https", "example.org:7443"_kj);
  AltPortService alt(f.gateway, *f.table, "https://example.org", "*.example.org");
  RealIpService alternate(alt, f.ip, direct, *f.table, "http");
  AltPortService bookmarks(f.gateway, *f.table, "https://example.org", "*.example.org", 7443);
  RealIpService retired(bookmarks, f.ip, proxy, *f.table, "https");
  RealIpService proxied(f.shell, f.ip, proxy, *f.table, "https");

  f.headers.set(f.ip, "198.51.100.5");
  f.headers.set(kj::HttpHeaderId::HOST, "EXAMPLE.org:443");
  auto fromPrimary = f.send(primary, kj::HttpMethod::GET, "/");
  KJ_EXPECT(fromPrimary.code == 204 && fromPrimary.headers.get(f.ip).orDefault("") == "192.0.2.8");
  KJ_EXPECT(fromPrimary.headers.get(kj::HttpHeaderId::HOST).orDefault("") == "example.org");
  KJ_EXPECT(f.send(proxied, kj::HttpMethod::GET, "/").headers.get(f.ip).orDefault("") == "198.51.100.5");
  KJ_EXPECT(f.send(secondary, kj::HttpMethod::GET, "/").code == 421);
  f.headers.set(kj::HttpHeaderId::HOST, "Example.org:7443");
  KJ_EXPECT(f.send(secondary, kj::HttpMethod::GET, "/").headers.get(f.ip).orDefault("") == "192.0.2.8");
  auto redirect = f.send(retired, kj::HttpMethod::GET, "/folder?q=one");
  KJ_EXPECT(redirect.code == 307 && redirect.headers.get(kj::HttpHeaderId::LOCATION).orDefault("") ==
      "https://example.org/folder?q=one");
  f.headers.set(kj::HttpHeaderId::HOST, "APP.Example.org:8080");
  KJ_EXPECT(f.send(retired, kj::HttpMethod::GET, "/").code == 421);
  auto wildcard = f.send(alternate, kj::HttpMethod::POST, "/folder");
  KJ_EXPECT(wildcard.code == 308 && wildcard.headers.get(kj::HttpHeaderId::LOCATION).orDefault("") ==
      "https://app.example.org/folder");
  f.headers.set(kj::HttpHeaderId::HOST, "custom.test");
  auto viewer = f.send(alternate, kj::HttpMethod::GET, "/consent");
  KJ_EXPECT(viewer.code == 307 && viewer.headers.get(kj::HttpHeaderId::LOCATION).orDefault("") ==
      "https://custom.test/consent");
  KJ_EXPECT(f.send(primary, kj::HttpMethod::GET, "/consent").headers.get(f.ip).orDefault("") == "192.0.2.8");
  KJ_EXPECT(f.send(retired, kj::HttpMethod::GET, "/").code == 421);
  KJ_EXPECT(f.send(alternate, kj::HttpMethod::OPTIONS, "*").code == 204);
  f.headers.set(kj::HttpHeaderId::HOST, "example.org:wrong");
  KJ_EXPECT(f.send(primary, kj::HttpMethod::GET, "/").code == 400);
  KJ_EXPECT(KJ_ASSERT_NONNULL(gatewayHttp::canonicalAuthority("[2001:0db8::1]:443", "https")) == "[2001:db8::1]");
}

KJ_TEST("capability HTTP proxy accepts same-authority HTTPS DAV destinations") {
  Fixture f;
  kj::HttpHeaderTable::Builder builder;
  WebSessionBridge::Tables tables(builder);
  auto dest = builder.add("Destination");
  auto table = builder.build();
  auto api = kj::heap<Api>();
  auto bridge = kj::refcounted<WebSessionBridge>(f.io.provider->getTimer(),
      ApiSession::Client(kj::mv(api)), nullptr, tables, WebSessionBridge::Options());
  kj::HttpHeaders headers(*table);
  headers.set(kj::HttpHeaderId::HOST, "Example.org:443");
  headers.set(dest, "https://example.org/to%20file");
  Input empty;
  Response out(*table);
  bridge->request(kj::HttpMethod::COPY, "/from", headers, empty, out).wait(f.io.waitScope);
  KJ_EXPECT(out.code == 204);
}

KJ_TEST("initialization validates request before emitting redirect and cookie") {
  Fixture f;
  f.headers.set(kj::HttpHeaderId::HOST, "ui-test.example.org");
  auto valid = f.send(f.gateway, kj::HttpMethod::GET, "/_sandstorm-init?sessionid=ro-test&path=%2Fdocs%3Fa%3Db");
  KJ_EXPECT(valid.code == 303 && valid.headers.get(kj::HttpHeaderId::LOCATION).orDefault("") == "/docs?a=b");
  bool sawCookie = false;
  valid.headers.forEach([&](kj::StringPtr name, kj::StringPtr value) {
    if (strcasecmp(name.cStr(), "Set-Cookie") == 0) sawCookie = value.startsWith("sandstorm-sid=ro-test;");
  });
  KJ_EXPECT(sawCookie);
  KJ_EXPECT(!gatewayHttp::localRedirectPath("//elsewhere.example/"));
  auto root = f.send(f.gateway, kj::HttpMethod::GET, "/_sandstorm-init?sessionid=provider&path=");
  KJ_EXPECT(root.code == 303 && root.headers.get(kj::HttpHeaderId::LOCATION).orDefault("") == "/");
  for (auto method: {kj::HttpMethod::GET, kj::HttpMethod::POST}) {
    auto result = f.send(f.gateway, method, "/_sandstorm-init?sessionid=ro-test&path=relative");
    KJ_EXPECT(result.code == (method == kj::HttpMethod::GET ? 400 : 405));
    KJ_EXPECT(result.headers.get(kj::HttpHeaderId::LOCATION) == nullptr);
    result.headers.forEach([](kj::StringPtr name, kj::StringPtr) { KJ_EXPECT(strcasecmp(name.cStr(), "Set-Cookie") != 0); });
  }
}

KJ_TEST("whole-message reader detects overflow before dispatch and preserves exact-limit bodies") {
  Fixture f;
  for (bool known: {false, true}) {
    Input exact(17, known), over(24, known);
    auto data = gatewayHttp::readBounded(exact, 17).wait(f.io.waitScope);
    KJ_EXPECT(KJ_ASSERT_NONNULL(data).size() == 17);
    KJ_EXPECT(gatewayHttp::readBounded(over, 17).wait(f.io.waitScope) == nullptr);
    KJ_EXPECT(over.consumed == (known ? 0 : 18));
  }
  kj::VectorOutputStream compressed;
  {
    kj::GzipOutputStream encoder(compressed);
    encoder.write("123456789012345678", 18);
  }
  for (size_t limit: {17u, 18u}) {
    Input wire(compressed.getArray());
    kj::GzipAsyncInputStream decoded(wire);
    auto data = gatewayHttp::readBounded(decoded, limit).wait(f.io.waitScope);
    KJ_EXPECT((data != nullptr) == (limit == 18));
  }
  f.headers.set(kj::HttpHeaderId::HOST, "api.example.org");
  f.headers.set(f.auth, "Bearer example");
  for (auto method: {kj::HttpMethod::POST, kj::HttpMethod::PUT, kj::HttpMethod::PATCH,
                     kj::HttpMethod::MKCOL, kj::HttpMethod::REPORT, kj::HttpMethod::PROPFIND}) {
    // The data alone fits the 64 MiB reader, but its RPC envelope would not.
    Input body(64 * 1024 * 1024 - 1);
    Response out(*f.table);
    f.gateway.request(method, "/", f.headers, body, out).wait(f.io.waitScope);
    KJ_EXPECT(out.code == 413 && body.consumed == 0);
  }
  f.app.streaming = true;
  Input upload(65536);
  Response success(*f.table);
  f.gateway.request(kj::HttpMethod::POST, "/", f.headers, upload, success).wait(f.io.waitScope);
  KJ_EXPECT(success.code == 204 && f.app.written == 65536);
}

} // namespace
} // namespace sandstorm
