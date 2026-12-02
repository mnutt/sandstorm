#pragma once
#include <kj/compat/http.h>

namespace sandstorm::util::http {

// Native picture handlers can reject a request before reading its body.
kj::Own<kj::HttpService> newNativeShellHttpService(kj::HttpClient& client, kj::String staticHost);

class ExtraHeadersResponse final : public kj::HttpService::Response {
public:
  ExtraHeadersResponse(kj::HttpService::Response& orig, const kj::HttpHeaders& extraHeaders);

  kj::HttpHeaders& headers();
  bool hasStarted() const { return started; }

  // Implements Response
  kj::Own<kj::AsyncOutputStream> send(
      kj::uint statusCode, kj::StringPtr statusText, const kj::HttpHeaders& headers,
      kj::Maybe<uint64_t> expectedBodySize = nullptr);
  kj::Own<kj::WebSocket> acceptWebSocket(const kj::HttpHeaders& headers);

private:
  kj::HttpHeaders addExtraHeaders(const kj::HttpHeaders& headers);

  bool started = false;
  kj::HttpService::Response& origResponse;
  const kj::HttpHeaders& extraHeaders;
};
};
