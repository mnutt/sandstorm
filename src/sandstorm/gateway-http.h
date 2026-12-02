#pragma once

#include <kj/async-io.h>

namespace sandstorm::gatewayHttp {

inline bool asciiAlnum(char c) {
  return (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9');
}

bool localRedirectPath(kj::StringPtr path);

// Serializes a DNS or bracketed IPv6 authority for comparison and upstream Host headers.
// Default ports are omitted. A trailing DNS dot remains distinct, as in browser origins.
kj::Maybe<kj::String> canonicalAuthority(kj::StringPtr authority, kj::StringPtr scheme);

// Extract the origin-relative request target without decoding its path.
kj::Maybe<kj::String> davPath(kj::StringPtr destination, kj::StringPtr host, kj::StringPtr scheme);

}
