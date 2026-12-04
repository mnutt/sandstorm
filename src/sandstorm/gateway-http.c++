#include "gateway-http.h"
#include <arpa/inet.h>
#include <kj/debug.h>

namespace sandstorm::gatewayHttp {
using kj::byte;
using kj::uint;

bool localRedirectPath(kj::StringPtr path) {
  if (!path.startsWith("/") || path.startsWith("//")) return false;
  for (unsigned char c: path) {
    if (c == '\\' || c < 0x20 || c == 0x7f) return false;
  }
  return true;
}

kj::Maybe<kj::String> canonicalAuthority(kj::StringPtr authority, kj::StringPtr scheme) {
  if (authority.size() == 0) return nullptr;
  kj::String host;
  size_t end;
  if (authority.startsWith("[")) {
    auto close = authority.findFirst(']').orDefault(authority.size());
    if (close == authority.size()) return nullptr;
    struct in6_addr ip;
    auto literal = kj::str(authority.slice(1, close));
    if (inet_pton(AF_INET6, literal.cStr(), &ip) != 1) return nullptr;
    char text[INET6_ADDRSTRLEN];
    KJ_ASSERT(inet_ntop(AF_INET6, &ip, text, sizeof(text)) != nullptr);
    host = kj::str('[', text, ']');
    end = close + 1;
  } else {
    end = authority.findFirst(':').orDefault(authority.size());
    if (end == 0 || end > 254) return nullptr;
    host = kj::str(authority.slice(0, end));
    size_t label = 0;
    for (auto& c: host) {
      if (c == '.') {
        if (label == 0) return nullptr;
        label = 0;
      } else {
        if ((!asciiAlnum(c) && c != '-' && c != '_') || ++label > 63) return nullptr;
        if (c >= 'A' && c <= 'Z') c += 'a' - 'A';
      }
    }
  }

  if (end == authority.size()) return kj::mv(host);
  if (authority[end] != ':' || end + 1 == authority.size()) return nullptr;
  uint port = 0;
  for (char c: authority.slice(end + 1)) {
    if (c < '0' || c > '9') return nullptr;
    port = port * 10 + (c - '0');
    if (port > 65535) return nullptr;
  }
  if (port == 0) return nullptr;
  if ((scheme == "https" && port == 443) || (scheme == "http" && port == 80)) return kj::mv(host);
  return kj::str(host, ':', port);
}

kj::Maybe<kj::String> davPath(
    kj::StringPtr destination, kj::StringPtr host, kj::StringPtr scheme) {
  if (destination.findFirst('#') != nullptr) return nullptr;
  if (destination.startsWith("/")) {
    if (!localRedirectPath(destination)) return nullptr;
    return kj::str(destination);
  }
  auto prefix = kj::str(scheme, "://");
  if (strncasecmp(destination.cStr(), prefix.cStr(), prefix.size()) != 0) return nullptr;
  auto rest = destination.slice(prefix.size());
  auto end = kj::min(rest.findFirst('/').orDefault(rest.size()),
                     rest.findFirst('?').orDefault(rest.size()));
  auto authority = canonicalAuthority(kj::str(rest.slice(0, end)), scheme);
  KJ_IF_MAYBE(a, authority) {
    if (*a != host) return nullptr;
    auto path = rest.slice(end);
    if (!path.startsWith("/")) return kj::str('/', path);
    if (localRedirectPath(path)) return kj::str(path);
  }
  return nullptr;
}

namespace {
// Read at most one byte beyond the requested limit. A short read from the real stream
// remains distinguishable from overflow, including for decompressed DAV XML.
class BodyWindow final: public kj::AsyncInputStream {
public:
  BodyWindow(kj::AsyncInputStream& body, uint64_t remaining): body(body), remaining(remaining) {}
  bool exceeded() const { return remaining == 0; }
  kj::Promise<size_t> tryRead(void* buffer, size_t min, size_t max) override {
    if (!remaining) return size_t(0);
    size_t count = kj::min(max, remaining);
    return body.tryRead(buffer, kj::min(min, count), count).then([this](size_t n) {
      remaining -= n;
      return n;
    });
  }
private:
  kj::AsyncInputStream& body;
  uint64_t remaining;
};

}  // namespace

kj::Promise<kj::Maybe<kj::Array<byte>>> readBounded(kj::AsyncInputStream& body, size_t limit) {
  KJ_IF_MAYBE(length, body.tryGetLength()) {
    if (*length > limit) return kj::Maybe<kj::Array<byte>>(nullptr);
  }
  auto window = kj::heap<BodyWindow>(body, limit + 1);
  // AllReader rejects on reaching this sentinel before flattening its chunks.
  auto read = window->readAllBytes(limit + 1).then(
      [](kj::Array<byte> bytes) -> kj::Maybe<kj::Array<byte>> { return kj::mv(bytes); },
      [&window = *window](kj::Exception&& e) -> kj::Maybe<kj::Array<byte>> {
    if (window.exceeded()) return nullptr;
    kj::throwRecoverableException(kj::mv(e));
    return nullptr;
  });
  return read.attach(kj::mv(window));
}

}  // namespace sandstorm::gatewayHttp
