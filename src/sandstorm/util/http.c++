#include "http.h"

namespace sandstorm::util::http {

namespace {
bool isNativeUpload(kj::StringPtr url) {
  auto path = url.slice(0, url.findFirst('?').orDefault(url.size()));
  if (path == "/profile-picture"_kj.asArray() || path == "/upload-package"_kj.asArray()) {
    return true;
  }
  constexpr auto backupPrefix = "/upload-backup/"_kj;
  if (!url.startsWith(backupPrefix) || path.size() <= backupPrefix.size()) return false;
  return path.slice(backupPrefix.size(), path.size()).findFirst('/') == nullptr;
}

class NativeShellHttpService final: public kj::HttpService {
public:
  NativeShellHttpService(kj::HttpClient& client, kj::String staticHost)
      : client(client), fallback(kj::newHttpService(client)), staticHost(kj::mv(staticHost)) {}

  kj::Promise<void> request(kj::HttpMethod method, kj::StringPtr url, const kj::HttpHeaders& headers,
                            kj::AsyncInputStream& body, Response& response) override {
    if (method != kj::HttpMethod::POST || headers.isWebSocket() ||
        (headers.get(kj::HttpHeaderId::HOST).orDefault("") != staticHost &&
         !isNativeUpload(url))) {
      return fallback->request(method, url, headers, body, response);
    }

    auto req = client.request(method, url, headers, body.tryGetLength());
    auto upload = body.pumpTo(*req.body).ignoreResult().attach(kj::mv(req.body)).fork();
    // An upload error terminates a pending request. Successful completion of
    // the upload still needs the server's response.
    auto reply = req.response.exclusiveJoin(upload.addBranch().then([]()
        -> kj::Promise<kj::HttpClient::Response> { return kj::NEVER_DONE; }));
    return reply.then([&response, upload = upload.addBranch()](kj::HttpClient::Response&& upstream)
        mutable -> kj::Promise<void> {
      auto out = response.send(upstream.statusCode, upstream.statusText, *upstream.headers,
                               upstream.body->tryGetLength());
      auto send = upstream.body->pumpTo(*out).ignoreResult().attach(kj::mv(out), kj::mv(upstream.body));
      // Dropping the last upload branch releases the upstream entity writer.
      // KJ then handles bounded draining of the incoming body and connection reuse.
      if (upstream.statusCode >= 400) return send;
      return kj::joinPromises(kj::arr(kj::mv(send), kj::mv(upload)));
    });
  }

  kj::Promise<void> connect(kj::StringPtr host, const kj::HttpHeaders& headers,
                            ConnectResponse& response) override {
    return fallback->connect(host, headers, response);
  }

private:
  kj::HttpClient& client;
  kj::Own<kj::HttpService> fallback;
  kj::String staticHost;
};
}  // namespace

kj::Own<kj::HttpService> newNativeShellHttpService(kj::HttpClient& client, kj::String staticHost) {
  return kj::heap<NativeShellHttpService>(client, kj::mv(staticHost));
}

ExtraHeadersResponse::ExtraHeadersResponse(kj::HttpService::Response& orig, const kj::HttpHeaders& extraHeaders)
  : origResponse(orig),
  extraHeaders(extraHeaders) {}

kj::HttpHeaders ExtraHeadersResponse::addExtraHeaders(const kj::HttpHeaders& headers) {
  // Return a shallow copy of `headers` with `extraHeaders` added to it.
  kj::HttpHeaders newHeaders = headers.cloneShallow();
  extraHeaders.forEach(
    [&](kj::HttpHeaderId id, kj::StringPtr value) {
      newHeaders.set(id, value);
    },
    [&](kj::StringPtr name, kj::StringPtr value) {
      newHeaders.add(name, value);
    }
  );
  return kj::mv(newHeaders);
}

kj::Own<kj::AsyncOutputStream> ExtraHeadersResponse::send(
    kj::uint statusCode, kj::StringPtr statusText, const kj::HttpHeaders& headers,
    kj::Maybe<uint64_t> expectedBodySize) {
  started = true;
  return origResponse.send(statusCode, statusText, addExtraHeaders(headers), expectedBodySize);
}

kj::Own<kj::WebSocket> ExtraHeadersResponse::acceptWebSocket(const kj::HttpHeaders& headers) {
  started = true;
  return origResponse.acceptWebSocket(addExtraHeaders(headers));
}

};
