// Sandstorm - Personal Cloud Sandbox
// Copyright (c) 2017 Sandstorm Development Group, Inc. and contributors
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
#include "gateway-http.h"
#include <capnp/rpc-twoparty.h>
#include <kj/compat/url.h>
#include <kj/debug.h>
#include <kj/encoding.h>
#include <sandstorm/mime.capnp.h>
#include "util.h"
#include "util/http.h"
#include "smtp-proxy.h"
#include <sodium/crypto_hash_sha256.h>
#include <sys/socket.h>
#include <arpa/inet.h>

namespace sandstorm {

static std::map<kj::StringPtr, kj::StringPtr> makeExtensionMap() {
  std::map<kj::StringPtr, kj::StringPtr> result;
  for (auto item: *MIME_TYPE_INFO_TABLE) {
    auto name = item.getName();
    for (auto ext: item.getExtensions()) {
      // It appears the list contains extensions prefixed with '*' to indicate that this mime type
      // can be associated with the extension but is not the preferred mime type for that
      // extension. So, we should only pay attention to the mapping that doesn't start with '*'.
      // (For some extensions, there are multiple '*' mappings, so if we don't filter them, we'll
      // fail the assert here...)
      if (!ext.startsWith("*")) {
        KJ_ASSERT(result.insert(std::make_pair(ext, name)).second, ext);
      }
    }
  }

  return result;
}

static const std::map<kj::StringPtr, kj::StringPtr>& extensionMap() {
  static const auto result = makeExtensionMap();
  return result;
}

namespace {

bool validSessionCookie(kj::StringPtr value) {
  if (value.size() == 0) return false;
  for (char c: value) {
    if (!gatewayHttp::asciiAlnum(c) && c != '-' && c != '_') return false;
  }
  return true;
}

bool isNativeUiSession(kj::StringPtr id) {
  return id.startsWith("ro-") || id.startsWith("rr-") || id.startsWith("rs-");
}

// Strip the gateway's own cookie before forwarding the remaining cookies to the app.
kj::String takeUiSessionCookie(kj::HttpHeaders& headers, kj::HttpHeaderId cookieHeader) {
  kj::Vector<kj::String> forwardedCookies;
  kj::String sessionId;

  KJ_IF_MAYBE(cookiesText, headers.get(cookieHeader)) {
    auto cookies = split(*cookiesText, ';');
    for (auto& cookie: cookies) {
      auto trimmed = trim(cookie);
      if (trimmed.startsWith("sandstorm-sid=")) {
        sessionId = kj::str(trimmed.slice(strlen("sandstorm-sid=")));
      } else {
        forwardedCookies.add(kj::mv(trimmed));
      }
    }
  }

  if (forwardedCookies.empty()) {
    headers.unset(cookieHeader);
  } else {
    headers.set(cookieHeader, kj::strArray(forwardedCookies, "; "));
  }
  return sessionId;
}

constexpr kj::StringPtr TOKEN_PATH_PREFIX = "/.sandstorm-token/"_kj;

struct PathCredential {
  kj::String token;
  kj::String path;
};

kj::Maybe<PathCredential> pathCredential(kj::StringPtr url) {
  if (!url.startsWith(TOKEN_PATH_PREFIX)) return nullptr;
  auto rest = url.slice(TOKEN_PATH_PREFIX.size());
  auto end = kj::min(rest.findFirst('/').orDefault(rest.size()), rest.findFirst('?').orDefault(rest.size()));
  auto path = rest.slice(end);
  return PathCredential{kj::str(rest.slice(0, end)), path.startsWith("/") ? kj::str(path) : kj::str('/', path)};
}

bool matchesApiHost(kj::StringPtr hostId, kj::StringPtr token) {
  auto input = kj::str('x', token);
  byte digest[crypto_hash_sha256_BYTES];
  crypto_hash_sha256(digest, input.asBytes().begin(), input.size());
  return hostId == kj::str("api-", kj::encodeHex(kj::arrayPtr(digest, 16)));
}
}  // namespace

static kj::String stripPort(kj::StringPtr hostport) {
  // We can't just search for a colon because of ipv6 literal addresses. We can only carefully
  // remove digits and then a : from the end.

  for (const char* ptr = hostport.end(); ptr != hostport.begin(); --ptr) {
    if (ptr[-1] == ':' && *ptr != '\0') {
      // Saw port!
      return kj::str(kj::arrayPtr(hostport.begin(), ptr - 1));
    }

    if (ptr[-1] < '0' || '9' < ptr[-1]) {
      // Not a digit, can't be part of port.
      break;
    }
  }

  // Did not find a port; just return the whole thing.
  return kj::str(hostport);
}

GatewayService::Tables::Tables(kj::HttpHeaderTable::Builder& headerTableBuilder)
    : headerTable(headerTableBuilder.getFutureTable()),
      hAccessControlAllowOrigin(headerTableBuilder.add("Access-Control-Allow-Origin")),
      hAccessControlExposeHeaders(headerTableBuilder.add("Access-Control-Expose-Headers")),
      hAcceptLanguage(headerTableBuilder.add("Accept-Language")),
      hAuthorization(headerTableBuilder.add("Authorization")),
      hCacheControl(headerTableBuilder.add("Cache-Control")),
      hContentType(headerTableBuilder.add("Content-Type")),
      hContentLanguage(headerTableBuilder.add("Content-Language")),
      hContentEncoding(headerTableBuilder.add("Content-Encoding")),
      hCookie(headerTableBuilder.add("Cookie")),
      hDav(headerTableBuilder.add("Dav")),
      hLocation(headerTableBuilder.add("Location")),
      hOrigin(headerTableBuilder.add("Origin")),
      hPermissionsPolicy(headerTableBuilder.add("Permissions-Policy")),
      hUserAgent(headerTableBuilder.add("User-Agent")),
      hWwwAuthenticate(headerTableBuilder.add("WWW-Authenticate")),
      hXRealIp(headerTableBuilder.add("X-Real-IP")),
      hXSandstormPassthrough(headerTableBuilder.add("X-Sandstorm-Passthrough")),
      hXSandstormTokenKeepalive(headerTableBuilder.add("X-Sandstorm-Token-Keepalive")),
      bridgeTables(headerTableBuilder) {}

GatewayService::GatewayService(
    kj::Timer& timer, kj::HttpClient& shellHttp, GatewayRouter::Client router,
    Tables& tables, kj::StringPtr baseUrl, kj::StringPtr wildcardHost,
    kj::Maybe<kj::StringPtr> termsPublicId, bool allowLegacyRelaxedCSP)
    : timer(timer), shellHttp(kj::newHttpService(shellHttp)), router(kj::mv(router)),
      appRouter(KJ_EXCEPTION(DISCONNECTED, "Rust app router unavailable")),
      tables(tables), baseUrl(kj::Url::parse(baseUrl, kj::Url::HTTP_PROXY_REQUEST)),
      wildcardHost(wildcardHost, this->baseUrl.scheme), termsPublicId(termsPublicId), tasks(*this),
      allowLegacyRelaxedCSP(allowLegacyRelaxedCSP),
      defaultHeaders(kj::HttpHeaders(tables.headerTable)) {
  this->baseUrl.host = KJ_REQUIRE_NONNULL(gatewayHttp::canonicalAuthority(this->baseUrl.host,
      this->baseUrl.scheme), "invalid BASE_URL authority");
  // Tell chrome not to involve us in its spying on its users:
  defaultHeaders.set(tables.hPermissionsPolicy, "interest-cohort=()");
}

template <typename Map>
static void removeExpired(Map& m, kj::TimePoint now, kj::Duration period) {
  auto iter = m.begin();
  while (iter != m.end()) {
    auto next = iter;
    ++next;

    if (now - iter->second.lastUsed >= period) {
      m.erase(iter);
    }
    iter = next;
  }
}

kj::Promise<void> GatewayService::cleanupLoop() {
  static constexpr auto PURGE_PERIOD = 2 * kj::MINUTES;

  isPurging = true;
  return timer.afterDelay(PURGE_PERIOD).then([this]() {
    auto now = timer.now();

    // TODO(perf): If we were more clever we could make these O(number of expired entries) rather
    //   than O(number of entries), but I doubt it matters.
    removeExpired(uiHosts, now, PURGE_PERIOD);
    removeExpired(apiHosts, now, PURGE_PERIOD);
    removeExpired(staticPublishers, now, PURGE_PERIOD);

    {
      auto iter = foreignHostnames.begin();
      while (iter != foreignHostnames.end()) {
        auto next = iter;
        ++next;
        if (iter->second.expires <= now) {
          foreignHostnames.erase(iter);
        }
        iter = next;
      }
    }

    return cleanupLoop();
  });
}

static constexpr kj::StringPtr MISSING_AUTHORIZATION_MESSAGE =
    "Missing or invalid authorization header.\n"
    "\n"
    "This address serves APIs, which allow external apps (such as a phone app) to\n"
    "access data on your Sandstorm server. This address is not meant to be opened\n"
    "in a regular browser.\n"_kj;

bool isAllowedBasicAuthUserAgent(kj::StringPtr ua) {
  // The "api" wildcard host (with no ID) can be used to access grain APIs, with routing being
  // based entirely on the token given in the Authorization header. However, because this endpoint
  // is shared by many grains, it is critical that a grain cannot serve HTML that is rendered by
  // the client. No browser sends "Authorization: Bearer <token>" when fetching HTML for rendering,
  // so this is fine so far. But we could like to allow API clients that insist on HTTP Basic Auth
  // rather than bearer tokens. But it's possible to convince a browser to use basic auth. So, we
  // can only allow basic auth if we're sure the client is not a browser. To that end, we check for
  // some known-good user agents.
  //
  // Eventually, we decided this wasn't scalable, and introduced API endpoints with unique IDs for
  // each grain. There, we can permit basic auth for all clients. We maintain this list for
  // backwards-compatibility only; it should never change.

  return ua.startsWith("git/")
      || ua.startsWith("GitHub-Hookshot/")
      || ua.startsWith("mirall/")
      || strstr(ua.cStr(), " mirall/") != nullptr
      || ua.startsWith("Mozilla/5.0 (iOS) ownCloud-iOS/")
      || ua.startsWith("Mozilla/5.0 (Android) ownCloud-android/")
      || ua.startsWith("litmus/");
}

kj::Promise<void> GatewayService::request(
    kj::HttpMethod method, kj::StringPtr url, const kj::HttpHeaders& headers,
    kj::AsyncInputStream& requestBody, Response& origResponse) {

  auto response = kj::heap<util::http::ExtraHeadersResponse>(origResponse, defaultHeaders);
  auto promise = requestHelper(method, url, headers, requestBody, *response);
  return promise.attach(kj::mv(response));
}

kj::Promise<void> GatewayService::requestHelper(
    kj::HttpMethod method, kj::StringPtr url, const kj::HttpHeaders& headers,
    kj::AsyncInputStream& requestBody, util::http::ExtraHeadersResponse& response) {
  KJ_ASSERT(isPurging, "forgot to call cleanupLoop()");

  kj::StringPtr host;
  KJ_IF_MAYBE(h, headers.get(kj::HttpHeaderId::HOST)) {
    host = *h;
  } else {
    return sendError(400, "Bad Request", response, "missing Host header");
  }

  if (host == baseUrl.host) {
    // Preserve the registered provider callback URLs. Only the Rust state's
    // namespace belongs to Rust; normal Meteor/Powerbox callbacks keep their owner.
    if (method == kj::HttpMethod::GET &&
        (url.startsWith("/_oauth/github?") || url.startsWith("/_oauth/google?") ||
         url.startsWith("/_oauth/oidc?"))) {
      KJ_IF_MAYBE(native, rustShellHttp) {
        auto parsed = kj::Url::parse(url, kj::Url::HTTP_REQUEST);
        for (auto& parameter: parsed.query) {
          if (parameter.name == "state" &&
              ((url.startsWith("/_oauth/github?") && parameter.value.startsWith("rust_github_")) ||
               (url.startsWith("/_oauth/google?") && parameter.value.startsWith("rust_google_")) ||
               (url.startsWith("/_oauth/oidc?") && parameter.value.startsWith("rust_oidc_")))) {
            return native->request(method, url, headers, requestBody, response);
          }
        }
      }
    }

    KJ_IF_MAYBE(tpi, termsPublicId) {
      auto parsedUrl = kj::Url::parse(url, kj::Url::HTTP_REQUEST);
      if (parsedUrl.path.size() > 0 &&
          (parsedUrl.path[0] == "terms" || parsedUrl.path[0] == "privacy")) {
        // Request for /terms or /privacy, and we've configured a special public ID for that.
        // (This is a backwards-compatibility hack mainly for Sandstorm Oasis, where an nginx
        // proxy used to map these paths to static assets, but we want to replace nginx entirely
        // with the gateway.)
        kj::String ownUrl;
        if (parsedUrl.path.size() == 1 && !parsedUrl.hasTrailingSlash) {
          // Extra special hack: Fake a ".html" extension for MIME type sniffing.
          ownUrl = kj::str("/", parsedUrl.path[0], ".html");
          url = ownUrl;
        }
        auto promise = getStaticPublished(method, *tpi, url, headers, response);
        return promise.attach(kj::mv(ownUrl));
      }
    }

    // TODO(perf): Serve Meteor static assets directly, *unless* the server is in dev mode.

    if (rustShellOnly) return KJ_ASSERT_NONNULL(rustShellHttp).request(method, url, headers, requestBody, response);

    // Fall back to shell.
    return shellHttp->request(method, url, headers, requestBody, response);
  } else KJ_IF_MAYBE(hostId, wildcardHost.match(host)) {
    if (*hostId == "static") {
      KJ_IF_MAYBE(native, rustShellHttp) {
        return native->request(method, url, headers, requestBody, response);
      }
    }
    if (*hostId == "ddp" || *hostId == "static" || *hostId == "payments") {
      if (rustShellOnly) return response.sendError(404, "Not Found", tables.headerTable);
      // Specific hosts handled by shell.
      return shellHttp->request(method, url, headers, requestBody, response);
    } else if (*hostId == "api") {
      bool allowBasicAuth =
          isAllowedBasicAuthUserAgent(headers.get(tables.hUserAgent).orDefault(""));
      KJ_IF_MAYBE(token, getAuthToken(headers, url, allowBasicAuth)) {
        return handleApiRequest(*token, method, url, headers, requestBody, response);
      } else if (method == kj::HttpMethod::OPTIONS) {
        kj::HttpHeaders respHeaders(tables.headerTable);
        WebSessionBridge::addStandardApiOptions(tables.bridgeTables, headers, respHeaders);
        response.send(200, "OK", respHeaders, uint64_t(0));
        return kj::READY_NOW;
      } else if (allowBasicAuth) {
        return send401Unauthorized(response);
      } else {
        return sendError(403, "Forbidden", response, MISSING_AUTHORIZATION_MESSAGE);
      }
    } else if (hostId->startsWith("api-")) {
      KJ_IF_MAYBE(token, getAuthToken(headers, url, true)) {
        if (!matchesApiHost(*hostId, *token)) {
          return sendError(403, "Forbidden", response, "Invalid API endpoint.", true);
        }
        return handleApiRequest(*token, method, url, headers, requestBody, response);
      } else {
        // The Rust HTTP service and app router are configured together.
        auto& discoveryRouter = rustShellHttp != nullptr ? appRouter : router;
        auto discoveryError = [this, &response](kj::Exception&& e) -> kj::Promise<void> {
          if (response.hasStarted()) return kj::mv(e);
          if (e.getType() == kj::Exception::Type::DISCONNECTED ||
              e.getType() == kj::Exception::Type::OVERLOADED) {
            return sendError(503, "Service Unavailable", response, "Discovery temporarily unavailable.");
          }
          return sendError(500, "Internal Server Error", response, "Discovery lookup failed.");
        };
        if (method == kj::HttpMethod::GET || method == kj::HttpMethod::HEAD) {
          auto req = discoveryRouter.getApiHostResourceRequest();
          req.setHostId(hostId->slice(4));
          req.setPath(url);
          return req.send().then(
              [this,&response,method](capnp::Response<GatewayRouter::GetApiHostResourceResults> result) {
            if (result.hasResource()) {
              kj::HttpHeaders respHeaders(tables.headerTable);
              respHeaders.set(tables.bridgeTables.hVary, "Authorization");
              auto resource = result.getResource();
              if (resource.hasType()) {
                respHeaders.set(tables.hContentType, resource.getType());
              }
              if (resource.hasLanguage()) {
                respHeaders.set(tables.hContentLanguage, resource.getLanguage());
              }
              if (resource.hasEncoding()) {
                respHeaders.set(tables.hContentEncoding, resource.getEncoding());
              }
              respHeaders.set(tables.hAccessControlAllowOrigin, "*");

              auto body = resource.getBody();
              auto stream = response.send(200, "OK", respHeaders, body.size());
              if (method == kj::HttpMethod::HEAD) return kj::Promise<void>(kj::READY_NOW);
              auto promise = stream->write(body.begin(), body.size());
              return promise.attach(kj::mv(stream), kj::mv(result));
            } else {
              return send401Unauthorized(response);
            }
          }).catch_(kj::mv(discoveryError));
        } else if (method == kj::HttpMethod::OPTIONS) {
          auto req = discoveryRouter.getApiHostOptionsRequest();
          req.setHostId(hostId->slice(4));
          return req.send().then([this,&headers,&response]
                (capnp::Response<GatewayRouter::GetApiHostOptionsResults> result) {
            kj::HttpHeaders respHeaders(tables.headerTable);
            WebSessionBridge::addStandardApiOptions(tables.bridgeTables, headers, respHeaders);
            if (result.hasDav()) {
              respHeaders.set(tables.hDav, kj::strArray(result.getDav(), ", "));
              respHeaders.set(tables.hAccessControlExposeHeaders, "DAV");
            }
            response.send(200, "OK", respHeaders, uint64_t(0));
          }).catch_(kj::mv(discoveryError));
        } else {
          // Anything else requires authentication.
          return send401Unauthorized(response);
        }
      }
    } else if (hostId->startsWith("selftest-")) {
      if (method == kj::HttpMethod::GET && url == "/") {
        kj::HttpHeaders responseHeaders(tables.headerTable);
        responseHeaders.set(kj::HttpHeaderId::CONTENT_TYPE, "text/plain");
        responseHeaders.set(tables.hAccessControlAllowOrigin, "*");
        kj::StringPtr content = "Self-test OK.";
        auto stream = response.send(200, "OK", responseHeaders, content.size());
        auto promise = stream->write(content.begin(), content.size());
        return promise.attach(kj::mv(stream));
      } else {
        return response.sendError(400, "Bad Request", tables.headerTable);
      }
    } else if (hostId->startsWith("ui-")) {
      if (url.startsWith("/_sandstorm-init?")) {
        if (method != kj::HttpMethod::GET) {
          kj::HttpHeaders out(tables.headerTable);
          out.add("Allow", "GET");
          response.send(405, "Method Not Allowed", out, uint64_t(0));
          return kj::READY_NOW;
        }
        auto parsedUrl = kj::Url::tryParse(url, kj::Url::HTTP_REQUEST);
        KJ_IF_MAYBE(parsed, parsedUrl) {
          if (parsed->query.size() != 2 || parsed->query[0].name != "sessionid" ||
              parsed->query[1].name != "path" || !validSessionCookie(parsed->query[0].value) ||
              (parsed->query[1].value.size() != 0 && !gatewayHttp::localRedirectPath(parsed->query[1].value))) {
            return sendError(400, "Bad Request", response, "invalid grain initialization");
          }
        } else {
          return sendError(400, "Bad Request", response, "invalid grain initialization");
        }
        auto& parsed = KJ_ASSERT_NONNULL(parsedUrl);
        // Classic Powerbox provider views use an empty path for the root.
        auto path = parsed.query[1].value.size() == 0 ? kj::str("/") : kj::mv(parsed.query[1].value);

        // Restart reloads the init URL with the existing lease. The old
        // WebSession can still be cached after its supervisor has exited.
        auto cookie = parsed.query[0].value.asPtr();
        if (rustShellOnly && !isNativeUiSession(cookie)) {
          return response.sendError(410, "Grain session ended", tables.headerTable);
        }
        if (isNativeUiSession(cookie)) {
          auto cached = uiHosts.find(cookie);
          if (cached != uiHosts.end() && cached->second.host == host) uiHosts.erase(cached);
        }
        kj::HttpHeaders responseHeaders(tables.headerTable);
        // We avoid registering a header ID for Set-Cookie. See comments in web-session-bridge.c++.
        responseHeaders.add("Set-Cookie", kj::str(
            "sandstorm-sid=", parsed.query[0].value, "; HttpOnly",
            baseUrl.scheme == "https" ? "; Secure" : "",
            baseUrl.scheme == "https" && cookie.startsWith("rs-standalone-")
                ? "; SameSite=None; Partitioned" : ""));
        responseHeaders.set(tables.hLocation, kj::mv(path));

        response.send(303, "See Other", responseHeaders, uint64_t(0));
        return kj::READY_NOW;
      }

      // Chrome and Safari (and hopefully others at some point) always send an Origin header on
      // cross-origin non-GET requests. Such requests directed to a UI host could only be CSRF
      // attacks. So, block them.
      KJ_IF_MAYBE(o, headers.get(tables.hOrigin)) {
        auto expected = kj::str(baseUrl.scheme, "://", host);
        if (*o != expected) {
          // Looks like an attack!
          if (*o == "null") {
            // TODO(security): Alas, it turns out we have apps that have:
            //   <meta name="referrer" content="no-referrer">
            // and Chrome sends "Origin: null" in these cases. :( These apps need to switch to:
            //   <meta name="referrer" content="same-origin">
            // It's important that we don't break apps, so we will accept null origins for now,
            // which of course completely defeats any CSRF protection.
            //
            // The affected apps appear to be limited to Etherpad and Gogs.
          } else {
            return sendError(403, "Unauthorized", response, "CSRF not allowed");
          }
        }
      }

      auto headersCopy = kj::heap(headers.cloneShallow());
      auto sessionId = takeUiSessionCookie(*headersCopy, tables.hCookie);
      auto nativeSession = isNativeUiSession(sessionId);
      if (rustShellOnly && sessionId != nullptr && !nativeSession) {
        return response.sendError(410, "Grain session ended", tables.headerTable);
      }
      KJ_IF_MAYBE(bridge, getUiBridge(*headersCopy, kj::mv(sessionId), nativeSession)) {
        auto promise = bridge->get()->request(method, url, *headersCopy, requestBody, response);
        if (nativeSession) {
          promise = promise.catch_([this, &response](kj::Exception&& e) -> kj::Promise<void> {
            if (response.hasStarted()) return kj::mv(e);
            if (e.getType() == kj::Exception::Type::DISCONNECTED) {
              return response.sendError(410, "Grain session ended", tables.headerTable);
            }
            return response.sendError(502, "Grain unavailable", tables.headerTable);
          });
        }
        return promise.attach(kj::mv(*bridge), kj::mv(headersCopy));
      } else {
        return sendError(403, "Unauthorized", response,
            "Unauthorized due to missing cookie. Please make sure cookies\n"
            "are enabled, and that no settings or extensions are blocking\n"
            "cookies in iframes.\n"_kj);
      }
    } else if (hostId->size() == 20) {
      // Handle "public ID"
      auto promise = getStaticPublished(method, *hostId, url, headers, response);
      return promise.attach(kj::mv(*hostId));
    } else {
      return handleForeignHostname(host, method, url, headers, requestBody, response);
    }
  } else {
    // Neither our base URL nor our wildcard URL. It's a foreign hostname.
    return handleForeignHostname(host, method, url, headers, requestBody, response);
  }
}

kj::Promise<void> GatewayService::send401Unauthorized(Response& response) {
  kj::HttpHeaders respHeaders(tables.headerTable);
  respHeaders.set(tables.hContentType, "text/plain");
  respHeaders.set(tables.bridgeTables.hVary, "Authorization");
  respHeaders.set(tables.hWwwAuthenticate, "Basic realm='Sandstorm API'");

  auto stream = response.send(
      401, "Unauthorized", respHeaders, MISSING_AUTHORIZATION_MESSAGE.size());
  auto promise = stream->write(MISSING_AUTHORIZATION_MESSAGE.begin(),
                               MISSING_AUTHORIZATION_MESSAGE.size());
  return promise.attach(kj::mv(stream));
}

kj::Promise<void> GatewayService::sendError(
    uint statusCode, kj::StringPtr statusText, Response& response, kj::StringPtr message,
    bool allowCrossOrigin) {
  kj::HttpHeaders respHeaders(tables.headerTable);
  if (allowCrossOrigin) {
    respHeaders.set(tables.hAccessControlAllowOrigin, "*");
    respHeaders.add("Vary", "Authorization");
    respHeaders.add("Cache-Control", "no-store");
  }
  respHeaders.set(kj::HttpHeaderId::CONTENT_TYPE, "text/plain; charset=UTF-8");
  auto stream = response.send(statusCode, statusText, respHeaders, message.size());
  auto promise = stream->write(message.begin(), message.size());
  return promise.attach(kj::mv(stream));
}

WildcardMatcher::WildcardMatcher(kj::StringPtr pattern, kj::StringPtr scheme) {
  auto pos = KJ_REQUIRE_NONNULL(pattern.findFirst('*'), "WILDCARD_HOST needs a wildcard");
  auto example = kj::str(pattern.slice(0, pos), 'x', pattern.slice(pos + 1));
  auto normalized = KJ_REQUIRE_NONNULL(gatewayHttp::canonicalAuthority(example, scheme),
      "invalid WILDCARD_HOST");
  KJ_REQUIRE(pos < normalized.size() && normalized[pos] == 'x', "invalid wildcard position");
  prefix = kj::str(normalized.slice(0, pos));
  suffix = kj::str(normalized.slice(pos + 1));
}

kj::Maybe<kj::String> WildcardMatcher::match(const kj::HttpHeaders& headers) {
  KJ_IF_MAYBE(host, headers.get(kj::HttpHeaderId::HOST)) {
    return match(*host);
  } else {
    return nullptr;
  }
}

kj::Maybe<kj::String> WildcardMatcher::match(kj::StringPtr host) {
  if (host.size() > prefix.size() + suffix.size() &&
      host.startsWith(prefix) && host.endsWith(suffix)) {
    auto id = host.slice(prefix.size(), host.size() - suffix.size());
    for (char c: id) {
      if (!gatewayHttp::asciiAlnum(c) && c != '-') return nullptr;
    }
    return kj::str(id);
  } else {
    return nullptr;
  }
}

kj::String WildcardMatcher::makeHost(kj::StringPtr hostId) {
  return kj::str(prefix, hostId, suffix);
}

void GatewayService::setRustShellService(kj::HttpService& service, bool primary) {
  rustShellHttp = service;
  rustShellOnly = primary;
  waitForAppRouter();
  appRouter = uiRouter;
}

void GatewayService::waitForAppRouter() {
  // At startup and after a Rust restart, HTTP can serve the shell before the
  // TLS subscription connects the app router. Keep the same queue and deadline
  // across failed connection attempts.
  if (pendingAppRouter.get() != nullptr) return;
  auto pending = kj::newPromiseAndFulfiller<GatewayRouter::Client>();
  // During an outage, discovery and API calls must still report 503 promptly.
  // Only new UI sessions should wait for the replacement connection.
  appRouter = GatewayRouter::Client(KJ_EXCEPTION(DISCONNECTED, "Rust app router unavailable"));
  uiRouter = GatewayRouter::Client(timer.timeoutAfter(30 * kj::SECONDS, kj::mv(pending.promise)));
  pendingAppRouter = kj::mv(pending.fulfiller);
}

void GatewayService::connectAppRouter(TlsKeySource::Client source) {
  auto req = source.appRouterRequest();
  req.setLegacy(router);
  appRouter = req.send().getRouter();
  uiRouter = appRouter;
  if (pendingAppRouter.get() != nullptr) {
    pendingAppRouter->fulfill(kj::cp(appRouter));
    pendingAppRouter = nullptr;
  }
}

kj::Maybe<kj::Own<kj::HttpService>> GatewayService::getUiBridge(
    const kj::HttpHeaders& headers, kj::String sessionId, bool nativeSession) {
  if (sessionId == nullptr) return nullptr;
  kj::StringPtr host = KJ_ASSERT_NONNULL(headers.get(kj::HttpHeaderId::HOST));
  auto iter = uiHosts.find(sessionId);
  if (iter == uiHosts.end()) {
    capnp::MallocMessageBuilder requestMessage(128);
    auto params = requestMessage.getRoot<WebSession::Params>();

    auto basePath = kj::str(baseUrl.scheme, "://", host);
    params.setBasePath(basePath);
    params.setUserAgent(headers.get(tables.hUserAgent).orDefault("UnknownAgent/0.0"));

    KJ_IF_MAYBE(languages, headers.get(tables.hAcceptLanguage)) {
      auto langs = KJ_MAP(lang, split(*languages, ',')) { return trim(lang); };
      params.setAcceptableLanguages(KJ_MAP(l, langs) -> capnp::Text::Reader { return l; });
    } else {
      params.setAcceptableLanguages({"en-US", "en"});
    }

    auto ownParams = newOwnCapnp(params.asReader());

    WebSessionBridge::Options options;
    options.allowCookies = true;
    options.isHttps = baseUrl.scheme == "https";

    kj::StringPtr key = sessionId;

    auto generation = ++nextSessionGeneration;
    auto loadingPaf = kj::newPromiseAndFulfiller<Handle::Client>();

    // Use a CapRedirector to re-establish the session on disconenct.
    //
    // TODO(perf): This forces excessive copying of RPC requests and responses. We should add a
    //   ClientHook-based library to Cap'n Proto implementing the CapRedirector pattern more
    //   efficiently.
    capnp::Capability::Client sessionRedirector = kj::heap<CapRedirector>(
        [this,generation,router = nativeSession ? uiRouter : this->router,KJ_MVCAP(ownParams),KJ_MVCAP(sessionId),KJ_MVCAP(basePath),
         loadingFulfiller = kj::mv(loadingPaf.fulfiller)]() mutable
        -> capnp::Capability::Client {
      auto req = router.openUiSessionRequest();
      req.setSessionCookie(sessionId);
      req.setParams(ownParams);
      auto sent = req.send();
      if (loadingFulfiller->isWaiting()) {
        loadingFulfiller->fulfill(sent.getLoadingIndicator());
      }
      auto result = sent.getSession();
      return sent.then([this,generation,&sessionId,&basePath]
                       (capnp::Response<GatewayRouter::OpenUiSessionResults>&& response)
                       -> capnp::Capability::Client {
        auto iter = uiHosts.find(sessionId);
        if (iter == uiHosts.end() || iter->second.generation != generation) {
          return KJ_EXCEPTION(DISCONNECTED, "Grain frame was replaced");
        }
        iter->second.bridge->restrictParentFrame(response.getParentOrigin(), basePath);
        return response.getSession();
      }, [this,generation,&sessionId](kj::Exception&& e) -> capnp::Capability::Client {
        // On error, invalidate the cached session immediately.
        // Catch: We can't actually do uiHosts.erase(sessionId) here because it might delete the
        //   current promise, leading to a crash. Add it to tasks instead.
        tasks.add(kj::evalLater([this, generation, sessionId = kj::str(sessionId)]() {
          auto iter = uiHosts.find(sessionId);
          if (iter != uiHosts.end() && iter->second.generation == generation) uiHosts.erase(iter);
        }));
        kj::throwFatalException(kj::mv(e));
      });
    });

    UiHostEntry entry {
      generation, kj::str(host), timer.now(),
      kj::refcounted<WebSessionBridge>(timer, sessionRedirector.castAs<WebSession>(),
                                       Handle::Client(kj::mv(loadingPaf.promise)),
                                       tables.bridgeTables, options,
                                       kj::str(host), kj::str(baseUrl.host),
                                       allowLegacyRelaxedCSP)
    };
    auto insertResult = uiHosts.insert(std::make_pair(key, kj::mv(entry)));
    KJ_ASSERT(insertResult.second);
    iter = insertResult.first;
  } else {
    if (iter->second.host != host) return nullptr;
    iter->second.lastUsed = timer.now();
  }

  return kj::addRef(*iter->second.bridge);
}

kj::Maybe<kj::String> GatewayService::getAuthToken(
    const kj::HttpHeaders& headers, kj::StringPtr path, bool allowLegacyCredentials) {
  KJ_IF_MAYBE(auth, headers.get(tables.hAuthorization)) {
    if (strncasecmp(auth->cStr(), "bearer ", 7) == 0) {
      return kj::str(auth->slice(7));
    } else if (allowLegacyCredentials && strncasecmp(auth->cStr(), "basic ", 6) == 0) {
      auto decoded = kj::str(kj::decodeBase64(auth->slice(6)).asChars());
      KJ_IF_MAYBE(colonPos, decoded.findFirst(':')) {
        auto result = trim(decoded.slice(*colonPos + 1));
        // git likes to send a username with an empty password on the first try. We have to treat
        // this as a missing token and return 401 to convince it to send the password.
        if (result != nullptr) {
          return kj::mv(result);
        }
      }
    }
  }

  if (allowLegacyCredentials) {
    KJ_IF_MAYBE(credential, pathCredential(path)) {
      return kj::str(credential->token);
    }
  }

  return nullptr;
}

kj::Promise<void> GatewayService::handleApiRequest(kj::StringPtr token,
    kj::HttpMethod method, kj::StringPtr url, const kj::HttpHeaders& headers,
    kj::AsyncInputStream& requestBody, util::http::ExtraHeadersResponse& response) {
  auto source = pathCredential(url);
  KJ_IF_MAYBE(credential, source) {
    if (credential->token != token) return sendError(400, "Bad Request", response, "Conflicting API credentials.");
    url = credential->path;
  }
  KJ_IF_MAYBE(ka, headers.get(tables.hXSandstormTokenKeepalive)) {
    // Oh, it's a keepalive request.
    auto duration = ka->tryParseAs<uint32_t>();
    if (duration == nullptr) {
      return sendError(400, "Bad Request", response, "Invalid keepalive duration.", true);
    }
    auto req = (rustShellHttp != nullptr ? appRouter : router).keepaliveApiTokenRequest();
    req.setApiToken(token);
    req.setDurationMs(KJ_ASSERT_NONNULL(duration));
    return req.send().then([this,&response](auto result) -> kj::Promise<void> {
      if (!result.getValid()) {
        return sendError(403, "Forbidden", response, "Invalid API token.", true);
      }
      kj::HttpHeaders respHeaders(tables.headerTable);
      respHeaders.set(tables.hAccessControlAllowOrigin, "*");
      // TODO(cleanup): Should be 204 no content, but offer-template.html expects a 200.
      response.send(200, "OK", respHeaders, uint64_t(0));
      return kj::READY_NOW;
    }, [this,&response](kj::Exception&&) {
      return sendError(503, "Service Unavailable", response, "Token keepalive unavailable.", true);
    });
  } else {
    if (method == kj::HttpMethod::COPY || method == kj::HttpMethod::MOVE) {
      auto dest = gatewayHttp::davPath(headers.get(tables.bridgeTables.hDestination).orDefault(""),
          KJ_ASSERT_NONNULL(headers.get(kj::HttpHeaderId::HOST)), baseUrl.scheme);
      KJ_IF_MAYBE(path, dest) {
        auto copy = kj::heap(headers.cloneShallow());
        KJ_IF_MAYBE(credential, pathCredential(*path)) {
          if (credential->token != token) {
            return sendError(400, "Bad Request", response, "Conflicting DAV destination.");
          }
          *path = kj::mv(credential->path);
        }
        copy->set(tables.bridgeTables.hDestination, kj::mv(*path));
        auto promise = requestApiSession(token, method, url, *copy, requestBody, response);
        return promise.attach(kj::mv(copy), kj::mv(source));
      }
      return sendError(400, "Bad Request", response, "Invalid DAV destination.");
    }
    return requestApiSession(token, method, url, headers, requestBody, response).attach(kj::mv(source));
  }
}

kj::Promise<void> GatewayService::requestApiSession(kj::StringPtr token,
    kj::HttpMethod method, kj::StringPtr url, const kj::HttpHeaders& headers,
    kj::AsyncInputStream& requestBody, util::http::ExtraHeadersResponse& response) {
  // The RPC uses IPv4-mapped IPv6 for IPv4. Key on those same bytes, including
  // the distinction between absent and the IPv6 unspecified address.
  kj::Maybe<struct in6_addr> remoteAddress;
  KJ_IF_MAYBE(passthrough, headers.get(tables.hXSandstormPassthrough)) {
    for (auto part: split(*passthrough, ',')) {
      if (trim(part) != "address") continue;
      auto ip = headers.get(tables.hXRealIp).orDefault("");
      struct in6_addr addr = {};
      if (inet_pton(AF_INET6, ip.cStr(), &addr) == 1) {
        remoteAddress = addr;
      } else if (inet_pton(AF_INET, ip.cStr(), &addr.s6_addr[12]) == 1) {
        addr.s6_addr[10] = addr.s6_addr[11] = 0xff;
        remoteAddress = addr;
      }
      break;
    }
  }
  auto addressKey = remoteAddress.map([](struct in6_addr& a) { return kj::encodeHex(a.s6_addr); });
  auto ownKey = kj::str(addressKey.orDefault(nullptr), '/', token);

  auto iter = apiHosts.find(ownKey);
  if (iter == apiHosts.end()) {
    auto req = (rustShellHttp != nullptr ? appRouter : router).openApiSessionRequest();
    req.setApiToken(token);
    auto params = req.initParams();

    KJ_IF_MAYBE(address, remoteAddress) {
      uint64_t upper = 0, lower = 0;
      for (uint i = 0; i < 8; ++i) {
        upper = (upper << 8) | address->s6_addr[i];
        lower = (lower << 8) | address->s6_addr[i + 8];
      }
      auto remote = params.initRemoteAddress();
      remote.setUpper64(upper);
      remote.setLower64(lower);
    }

    WebSessionBridge::Options options;
    options.isHttps = baseUrl.scheme == "https";
    options.isApi = true;

    auto sent = req.send();
    auto bridge = kj::refcounted<WebSessionBridge>(timer, sent.getSession().castAs<WebSession>(),
        nullptr, tables.bridgeTables, options);
    auto status = sent.then([](auto result) -> uint { return result.getDenialStatus(); }).fork();
    iter = apiHosts.emplace(kj::str(ownKey), ApiHostEntry {
      ++nextSessionGeneration, timer.now(), kj::mv(bridge), kj::mv(status)
    }).first;
  } else {
    iter->second.lastUsed = timer.now();
  }

  auto evict = [this, generation = iter->second.generation, key = ownKey.asPtr()]() {
    auto entry = apiHosts.find(key);
    if (entry != apiHosts.end() && entry->second.generation == generation) apiHosts.erase(entry);
  };
  // All requests sharing this open must observe its authorization decision, including upgrades.
  return iter->second.status.addBranch().then(
      [this, method, url, &headers, &requestBody, &response, evict,
       bridge = kj::addRef(*iter->second.bridge)](uint status) mutable -> kj::Promise<void> {
    if (status != 0) {
      evict();
      return sendError(status, "Session denied", response, "Cannot open this grain API session.", true);
    }
    return bridge->request(method, url, headers, requestBody, response).attach(kj::mv(bridge));
  }).catch_([this, &response, evict](kj::Exception&& e) -> kj::Promise<void> {
    evict();
    if (response.hasStarted()) return kj::mv(e);
    return sendError(502, "Bad Gateway", response, "Grain API unavailable.", true);
  }).attach(kj::mv(ownKey));
}

kj::Promise<void> GatewayService::getStaticPublished(
    kj::HttpMethod method, kj::StringPtr publicId, kj::StringPtr path, const kj::HttpHeaders& headers,
    util::http::ExtraHeadersResponse& response, uint retryCount) {
  if (method != kj::HttpMethod::GET && method != kj::HttpMethod::HEAD) {
    kj::HttpHeaders allowed(tables.headerTable);
    allowed.add("Allow", "GET, HEAD");
    response.send(405, "Method Not Allowed", allowed, uint64_t(0));
    return kj::READY_NOW;
  }

  static uint generationCounter = 0;

  auto iter = staticPublishers.find(publicId);

  if (iter == staticPublishers.end()) {
    auto req = (rustShellHttp != nullptr ? appRouter : router).getStaticPublishingHostRequest();
    req.setPublicId(publicId);

    StaticPublisherEntry entry {
      kj::str(publicId),
      generationCounter++,
      timer.now(),
      req.send().then([](auto result) -> kj::Maybe<Supervisor::Client> {
        if (!result.hasSupervisor()) return nullptr;
        return result.getSupervisor();
      }).fork()
    };

    kj::StringPtr key = entry.id;

    auto result = staticPublishers.insert(std::make_pair(key, kj::mv(entry)));
    KJ_ASSERT(result.second);
    iter = result.first;
  } else {
    iter->second.lastUsed = timer.now();
  }

  auto evict = [this, publicId, generation = iter->second.generation]() {
    auto entry = staticPublishers.find(publicId);
    if (entry != staticPublishers.end() && entry->second.generation == generation) {
      staticPublishers.erase(entry);
    }
  };
  return iter->second.lookup.addBranch().then(
      [this, method, path, &response, evict](kj::Maybe<Supervisor::Client> publisher) -> kj::Promise<void> {
    KJ_IF_MAYBE(supervisor, publisher) {
      return readPublishedFile(method, *supervisor, path, response);
    }
    evict();
    return response.sendError(404, "Not Found", tables.headerTable);
  }, [evict](kj::Exception&& error) -> kj::Promise<void> {
    evict();
    return kj::mv(error);
  }).catch_([this, method, publicId, path, &headers, &response, retryCount, evict]
            (kj::Exception&& error) -> kj::Promise<void> {
    if (error.getType() == kj::Exception::Type::DISCONNECTED) {
      evict();
      if (!response.hasStarted() && retryCount < 2) {
        return getStaticPublished(method, publicId, path, headers, response, retryCount + 1);
      }
    }
    return kj::mv(error);
  });
}

kj::Promise<void> GatewayService::readPublishedFile(kj::HttpMethod method, Supervisor::Client& supervisor,
    kj::StringPtr path, util::http::ExtraHeadersResponse& response) {
  kj::StringPtr originalPath = path;
  kj::String ownPath;

  // Strip query.
  KJ_IF_MAYBE(pos, path.findFirst('?')) {
    ownPath = kj::str(path.slice(0, *pos));
    path = ownPath;
  }

  // If a directory, open "index.html".
  if (path.endsWith("/")) {
    ownPath = kj::str(path, "index.html");
    path = ownPath;
  }

  // Strip leading "/".
  KJ_ASSERT(path.startsWith("/"), path);
  path = path.slice(1);

  // URI-decode the rest. Note that this allows filenames to contain spaces and question marks.
  ownPath = kj::decodeUriComponent(path);
  path = ownPath;

  kj::HttpHeaders responseHeaders(tables.headerTable);

  // Infer MIME type from content.
  KJ_IF_MAYBE(dotpos, path.findLast('.')) {
    auto& exts = extensionMap();
    auto iter = exts.find(path.slice(*dotpos + 1));
    if (iter != exts.end()) {
      kj::StringPtr type = iter->second;
      if (type.startsWith("text/") ||
          type == "application/json" ||
          type == "application/xml" ||
          type.endsWith("+json") ||
          type.endsWith("+xml")) {
        // Probably text.
        responseHeaders.set(kj::HttpHeaderId::CONTENT_TYPE, kj::str(type, "; charset=UTF-8"));
      } else {
        responseHeaders.set(kj::HttpHeaderId::CONTENT_TYPE, type);
      }
    } else {
      responseHeaders.set(kj::HttpHeaderId::CONTENT_TYPE, "application/octet-stream");
    }
  }

  responseHeaders.set(tables.hCacheControl, "public, max-age=30");

  if (path == "apps/index.json" ||
      (path.size() == 62 && path.startsWith("apps/") && path.endsWith(".json")) ||
      path == "experimental/index.json" ||
      (path.size() == 70 && path.startsWith("experimental/") && path.endsWith(".json"))) {
    // TODO(cleanup): Extra special terrible hack: The app index needs to serve these JSON files
    //   cross-origin. We could almost just make all web sites allow cross-origin since generally
    //   web publishing is meant to publish public content. There is one case where this is
    //   problematic, though: sites behind a firewall. Those sites could potentially be read
    //   by outside sites if CORS is enabled on them. Some day we should make it so apps can
    //   explicitly opt-in to allowing cross-origin queries but that day is not today.
    responseHeaders.set(tables.hAccessControlAllowOrigin, "*");
  }

  // TODO(perf): Automatically gzip text content? (Check Accept-Encoding header first.)

  auto req = supervisor.getWwwFileHackRequest();
  req.setPath(path);
  req.setMetadataOnly(method == kj::HttpMethod::HEAD);
  auto streamAndAborter = WebSessionBridge::makeHttpResponseStream(
      200, "OK", kj::mv(responseHeaders), response);
  req.setStream(kj::mv(streamAndAborter.stream));

  return req.send()
      .then([this,&response,originalPath](capnp::Response<Supervisor::GetWwwFileHackResults>&& result)
          -> kj::Promise<void> {
    switch (result.getStatus()) {
      case Supervisor::WwwFileStatus::FILE:
        // Done already.
        return kj::READY_NOW;
      case Supervisor::WwwFileStatus::DIRECTORY: {
        kj::HttpHeaders headers(tables.headerTable);
        auto query = originalPath.findFirst('?').orDefault(originalPath.size());
        auto encodedPath = originalPath.slice(0, query);
        auto lastSlash = KJ_ASSERT_NONNULL(encodedPath.findLast('/'));
        auto newPath = kj::str("./", encodedPath.slice(lastSlash + 1, encodedPath.size()), '/', originalPath.slice(query));
        headers.set(kj::HttpHeaderId::CONTENT_TYPE, "text/plain; charset=UTF-8");
        headers.set(kj::HttpHeaderId::LOCATION, kj::mv(newPath));
        headers.set(tables.hCacheControl, "public, max-age=30");
        response.send(303, "See Other", headers, uint64_t(0));
        return kj::READY_NOW;
      }
      case Supervisor::WwwFileStatus::NOT_FOUND:
        return response.sendError(404, "Not Found", tables.headerTable);
    }

    KJ_UNREACHABLE;
  }).attach(kj::mv(ownPath), kj::mv(streamAndAborter.aborter));
}

kj::Promise<void> GatewayService::handleForeignHostname(kj::StringPtr host,
    kj::HttpMethod method, kj::StringPtr url, const kj::HttpHeaders& headers,
    kj::AsyncInputStream& requestBody, util::http::ExtraHeadersResponse& response, bool fromHttpAlternate) {
  auto hostname = stripPort(host);

  auto handleEntry = [this,method,url,&headers,&requestBody,&response,fromHttpAlternate,alreadyDone=false]
                     (ForeignHostnameEntry& entry) mutable -> kj::Promise<void> {
    if (alreadyDone) return kj::READY_NOW;
    alreadyDone = true;

    switch (entry.info.which()) {
      case GatewayRouter::ForeignHostnameInfo::UNKNOWN: {
        auto message = unknownForeignHostnameError(entry.id);
        kj::HttpHeaders headers(tables.headerTable);
        headers.set(kj::HttpHeaderId::CONTENT_TYPE, "text/html; charset=UTF-8");
        auto stream = response.send(404, "Not Found", headers, message.size());
        auto promise = stream->write(message.begin(), message.size());
        return promise.attach(kj::mv(stream), kj::mv(message));
      }

      case GatewayRouter::ForeignHostnameInfo::STATIC_PUBLISHING: {
        // A background refresh may replace entry while the file is streaming.
        auto publicId = kj::str(entry.info.getStaticPublishing());
        auto published = getStaticPublished(method, publicId, url, headers, response);
        return published.attach(kj::mv(publicId));
      }

      case GatewayRouter::ForeignHostnameInfo::STANDALONE:
        if (fromHttpAlternate && baseUrl.scheme == "https") {
          // The viewer authenticates at the primary HTTPS port on its registered hostname.
          auto portSuffix = baseUrl.host.slice(stripPort(baseUrl.host).size());
          kj::HttpHeaders out(tables.headerTable);
          out.set(kj::HttpHeaderId::LOCATION, kj::str("https://", entry.id, portSuffix, url));
          response.send(307, "Temporary Redirect", out, uint64_t(0));
          return kj::READY_NOW;
        }
        if (rustShellOnly) return KJ_ASSERT_NONNULL(rustShellHttp).request(method, url, headers, requestBody, response);
        // Serve Meteor shell app on standalone host.
        return shellHttp->request(method, url, headers, requestBody, response);
    }
    KJ_UNREACHABLE;
  };

  kj::Maybe<kj::Promise<void>> alreadyHandled;

  auto iter = foreignHostnames.find(hostname);
  auto now = timer.now();
  if (iter != foreignHostnames.end()) {
    if (iter->second.expires > now) {
      // We can use this entry.
      if (iter->second.refreshAfter > now || iter->second.currentlyRefreshing) {
        // Refresh not needed yet.
        return handleEntry(iter->second);
      } else {
        // We can use this entry but we need to initiate a refresh, too.
        alreadyHandled = handleEntry(iter->second);
        iter->second.currentlyRefreshing = true;
      }
    }
  }

  auto req = (rustShellHttp != nullptr ? appRouter : router).routeForeignHostnameRequest();
  req.setHostname(hostname);
  auto promise = req.send()
      .then([this,id=kj::str(hostname),now,handleEntry]
            (capnp::Response<GatewayRouter::RouteForeignHostnameResults>&& response) mutable {
    auto info = response.getInfo();
    ForeignHostnameEntry entry(kj::mv(id), info, now, info.getTtlSeconds() * kj::SECONDS);
    kj::StringPtr key = entry.id;
    auto insertResult = foreignHostnames.try_emplace(key, kj::mv(entry));
    if (!insertResult.second) {
      entry.id = kj::mv(insertResult.first->second.id);
      insertResult.first->second = kj::mv(entry);
    }
    return handleEntry(insertResult.first->second);
  });

  KJ_IF_MAYBE(ah, alreadyHandled) {
    tasks.add(kj::mv(promise));
    return kj::mv(*ah);
  } else {
    return kj::mv(promise);
  }
}

kj::String GatewayService::unknownForeignHostnameError(kj::StringPtr host) {
  auto displayHost = kj::encodeUriComponent(host);
  return kj::str(
      "<style type=\"text/css\">h1, h2, h3, p { max-width: 600px; }</style>"

      "<h1>Sandstorm doesn't recognize this host name</h1>"

      "<h2>If you we're trying to visit Sandstorm's main interface</h2>"

      "<p>To visit this Sandstorm server's main interface, go to: <a href='", baseUrl, "'>",
      baseUrl, "</a></p>\n"

      "<p>If you are the server admin and want to use this address as the main interface, "
      "edit /opt/sandstorm/sandstorm.conf, modify the BASE_URL setting, and restart "
      "Sandstorm.</p>\n"

      "<h2>If you got here after trying to log in via OAuth (e.g. through GitHub or Google)</h2>"

      "<p>If you got here after trying to log in via OAuth (e.g. through GitHub or Google), "
      "the problem is probably that the OAuth callback URL was set wrong. You need to "
      "update it through the respective login provider's management console. The "
      "easiest way to do that is to run <code>sudo sandstorm admin-token</code>, then "
      "reconfigure the OAuth provider.</p>\n"

      "<h2>If you were trying to configure static publishing</h2>"

      "<p>If you were trying to configure static publishing for a blog or website, powered "
      "by a Sandstorm app hosted at this server, you either have not added DNS TXT records "
      "correctly, or the DNS cache has not updated yet (may take a while, like 5 minutes to one "
      "hour).</p>\n"

      "<h3>DNS details</h3>\n"

      "<p>No TXT records were found for the host: <code>sandstorm-www.", displayHost, "</code></p>\n"
      "<p>If you have the <tt>dig</tt> tool, you can run this command to learn more:</p>\n"
      "<p><code>dig -t TXT sandstorm-www.", displayHost, "</code></p>\n"
      );
}

void GatewayService::taskFailed(kj::Exception&& exception) {
  KJ_LOG(ERROR, exception);
}

// =======================================================================================

GatewayTlsManager::GatewayTlsManager(
    kj::HttpServer& server, kj::NetworkAddress& smtpServer,
    kj::Maybe<kj::StringPtr> privateKeyPassword, kj::PromiseFulfillerPair<void> readyPaf)
    : server(server),
      smtpServer(smtpServer),
      privateKeyPassword(privateKeyPassword),
      ready(readyPaf.promise.fork()),
      readyFulfiller(kj::mv(readyPaf.fulfiller)),
      tasks(*this) {}

kj::Promise<void> GatewayTlsManager::listenHttps(kj::ConnectionReceiver& port) {
  return listenHttps(port, server);
}

kj::Promise<void> GatewayTlsManager::listenHttps(kj::ConnectionReceiver& port, kj::HttpServer& target) {
  return ready.addBranch().then([this, &port, &target]() {
    return listenLoop(port, target);
  });
}

kj::Promise<void> GatewayTlsManager::listenSmtp(kj::ConnectionReceiver& port) {
  return ready.addBranch().then([this, &port]() {
    return listenSmtpLoop(port);
  });
}

kj::Promise<void> GatewayTlsManager::listenSmtps(kj::ConnectionReceiver& port) {
  return ready.addBranch().then([this, &port]() {
    return listenSmtpsLoop(port);
  });
}

void GatewayTlsManager::setKeys(kj::StringPtr key, kj::StringPtr certChain) {
  KJ_LOG(INFO, "Loading TLS key into Gateway");

  kj::TlsKeypair keypair {
    kj::TlsPrivateKey(key, privateKeyPassword),
    kj::TlsCertificate(certChain)
  };

  kj::TlsContext::Options options;
  options.useSystemTrustStore = false;
  options.defaultKeypair = keypair;

  currentTls = kj::refcounted<RefcountedTlsContext>(kj::mv(options));
  readyFulfiller->fulfill();
}

void GatewayTlsManager::unsetKeys() {
  currentTls = nullptr;
  readyFulfiller->fulfill();
}

class GatewayTlsManager::TlsKeyCallbackImpl final: public GatewayRouter::TlsKeyCallback::Server {
public:
  TlsKeyCallbackImpl(GatewayTlsManager& parent): parent(parent) {}

protected:
  kj::Promise<void> setKeys(SetKeysContext context) override {
    auto params = context.getParams();
    if (params.hasKey()) {
      parent.setKeys(params.getKey(), params.getCertChain());
    } else {
      parent.unsetKeys();
    }
    return kj::READY_NOW;
  }

private:
  GatewayTlsManager& parent;
};

kj::Promise<void> GatewayTlsManager::subscribeKeys(GatewayRouter::Client gatewayRouter) {
  auto req = gatewayRouter.subscribeTlsKeysRequest();
  req.setCallback(kj::heap<TlsKeyCallbackImpl>(*this));
  return req.send().then([](auto) -> kj::Promise<void> {
    KJ_FAIL_REQUIRE("subscribeTlsKeys() shouldn't return");
  }, [this, gatewayRouter = kj::mv(gatewayRouter)]
      (kj::Exception&& exception) mutable -> kj::Promise<void> {
    if (exception.getType() == kj::Exception::Type::DISCONNECTED) {
      return subscribeKeys(kj::mv(gatewayRouter));
    } else {
      return kj::mv(exception);
    }
  });
}

kj::Promise<void> GatewayTlsManager::watchKeys(TlsKeySource::Client source, kj::String version) {
  auto request = source.watchRequest();
  request.setAfter(version);
  return request.send().then([this, source = kj::mv(source)](auto response) mutable {
    // An invalid replacement must not discard a working context. Skip that version
    // until the setting changes; do not log key material in parser exceptions.
    auto error = kj::runCatchingExceptions([&]() {
      if (response.getKey().size() == 0) {
        unsetKeys();
      } else {
        setKeys(response.getKey(), response.getCertChain());
      }
    });
    if (error != nullptr) KJ_LOG(ERROR, "Invalid TLS settings; retaining previous keys");
    return watchKeys(kj::mv(source), kj::str(response.getVersion()));
  });
}

kj::Promise<void> GatewayTlsManager::subscribeKeys(
    kj::NetworkAddress& source, kj::Timer& timer, GatewayService& gateway, kj::Duration retryDelay) {
  return source.connect().then([this, &gateway](kj::Own<kj::AsyncIoStream> stream) {
    auto client = kj::heap<capnp::TwoPartyClient>(*stream);
    auto keys = client->bootstrap().castAs<TlsKeySource>();
    gateway.connectAppRouter(kj::cp(keys));
    return watchKeys(kj::mv(keys), kj::str(""))
        .attach(kj::mv(stream), kj::mv(client));
  }).catch_([this, &source, &timer, &gateway, retryDelay](kj::Exception&&) {
    // Startup ordering, database outages and Rust restarts are all recoverable.
    // Retain the last context while disconnected; only an explicit removal clears it.
    gateway.waitForAppRouter();
    return timer.afterDelay(retryDelay).then([this, &source, &timer, &gateway, retryDelay]() {
      return subscribeKeys(source, timer, gateway, kj::min(retryDelay * 2, kj::SECONDS));
    });
  });
}

kj::Promise<void> GatewayTlsManager::listenLoop(kj::ConnectionReceiver& port, kj::HttpServer& target) {
  return port.accept().then([this, &port, &target](kj::Own<kj::AsyncIoStream>&& stream) {
    KJ_IF_MAYBE(t, currentTls) {
      auto tls = kj::addRef(**t);
      tasks.add(tls->tls.wrapServer(kj::mv(stream))
          .then([&target](kj::Own<kj::AsyncIoStream>&& encrypted) {
        return target.listenHttp(kj::mv(encrypted));
      }).attach(kj::mv(tls)));
    } else {
      KJ_LOG(ERROR, "refused HTTPS connection because no TLS keys are configured");
    }
    return listenLoop(port, target);
  });
}

kj::Promise<void> GatewayTlsManager::listenSmtpLoop(kj::ConnectionReceiver& port) {
  return port.accept().then([this, &port](kj::Own<kj::AsyncIoStream>&& stream) {
    KJ_IF_MAYBE(t, currentTls) {
      auto tls = kj::addRef(**t);
      tasks.add(proxySmtp(tls->tls, kj::mv(stream), smtpServer).attach(kj::mv(tls)));
    } else {
      // No keys configured. Accept SMTP without STARTTLS support.
      tasks.add(smtpServer.connect()
          .then([stream=kj::mv(stream)](kj::Own<kj::AsyncIoStream>&& server) mutable {
        return pumpDuplex(kj::mv(stream), kj::mv(server));
      }));
    }
    return listenSmtpLoop(port);
  });
}

kj::Promise<void> GatewayTlsManager::listenSmtpsLoop(kj::ConnectionReceiver& port) {
  return port.accept().then([this, &port](kj::Own<kj::AsyncIoStream>&& stream) {
    KJ_IF_MAYBE(t, currentTls) {
      auto tls = kj::addRef(**t);
      tasks.add(tls->tls.wrapServer(kj::mv(stream))
          .then([this](kj::Own<kj::AsyncIoStream>&& encrypted) {
        return smtpServer.connect()
            .then([encrypted=kj::mv(encrypted)]
                  (kj::Own<kj::AsyncIoStream>&& server) mutable {
          return pumpDuplex(kj::mv(encrypted), kj::mv(server));
        });
      }).attach(kj::mv(tls)));
    } else {
      KJ_LOG(ERROR, "refused SMTPS connection because no TLS keys are configured");
    }
    return listenSmtpsLoop(port);
  });
}

void GatewayTlsManager::taskFailed(kj::Exception&& exception) {
  if (exception.getType() != kj::Exception::Type::DISCONNECTED) {
    KJ_LOG(ERROR, exception);
  }
}

// =======================================================================================

RealIpService::RealIpService(kj::HttpService& inner,
                             kj::HttpHeaderId hXRealIp,
                             kj::AsyncIoStream& connection, const kj::HttpHeaderTable& table,
                             kj::StringPtr scheme, kj::Maybe<kj::StringPtr> requiredHost)
    : inner(inner), hXRealIp(hXRealIp), table(table), scheme(scheme), requiredHost(requiredHost) {
  struct sockaddr_storage addr;
  memset(&addr, 0, sizeof(addr));
  uint len = sizeof(addr);
  connection.getpeername(reinterpret_cast<struct sockaddr*>(&addr), &len);

  if (addr.ss_family == AF_INET || addr.ss_family == AF_INET6) {
    // We trust the client to provide their own X-Real-IP if the client's address is a private
    // network address, since this likely means the client is a reverse proxy like nginx. Also,
    // client IP addresses are only really used for analytics, so there's not much damage that can
    // be done by spoofing, and a private network address is not useful for analytics anyhow.
    void* innerAddr = nullptr;
    if (addr.ss_family == AF_INET) {
      uint8_t addr4[4];
      auto sinAddr = &reinterpret_cast<struct sockaddr_in*>(&addr)->sin_addr;
      innerAddr = sinAddr;
      memcpy(addr4, &sinAddr->s_addr, 4);
      trustClient = addr4[0] == 127 || addr4[0] == 10
                 || (addr4[0] == 192 && addr4[1] == 168)
                 || (addr4[0] == 169 && addr4[1] == 254)
                 || (addr4[0] == 172 && addr4[1] >= 16 && addr4[1] < 32);
    } else if (addr.ss_family == AF_INET6) {
      auto sin6Addr = &reinterpret_cast<struct sockaddr_in6*>(&addr)->sin6_addr;
      innerAddr = sin6Addr;
      uint8_t* addr6 = sin6Addr->s6_addr;
      static constexpr uint8_t LOCAL6[16] = {0,0,0,0, 0,0,0,0, 0,0,0,0, 0,0,0,1};
      trustClient = addr6[0] == 0xfc || addr6[0] == 0xfd
                 || (addr6[0] == 0xfe && (addr6[1] & 0xc0) == 0x80)
                 || memcmp(addr6, LOCAL6, 16) == 0;
    }

    KJ_ASSERT(innerAddr != nullptr);

    char buffer[INET6_ADDRSTRLEN];
    inet_ntop(addr.ss_family, innerAddr, buffer, sizeof(buffer));
    address = kj::str(buffer);
  } else {
    trustClient = addr.ss_family == AF_UNIX;
  }
}

kj::Promise<void> RealIpService::request(
    kj::HttpMethod method, kj::StringPtr url, const kj::HttpHeaders& headers,
    kj::AsyncInputStream& requestBody, Response& response) {
  auto rawHost = headers.get(kj::HttpHeaderId::HOST).orDefault("");
  auto parsedHost = gatewayHttp::canonicalAuthority(rawHost, scheme);
  KJ_IF_MAYBE(host, parsedHost) {
    KJ_IF_MAYBE(required, requiredHost) {
      if (*host != *required) return response.sendError(421, "Misdirected Request", table);
    }
    if (method == kj::HttpMethod::OPTIONS && url == "*") {
      response.send(204, "No Content", kj::HttpHeaders(table), uint64_t(0));
      return kj::READY_NOW;
    }
    if (!url.startsWith("/")) return response.sendError(400, "Bad Request", table);
    const bool preserveIp = trustClient && (address == nullptr || headers.get(hXRealIp) != nullptr);
    if (rawHost == *host && preserveIp) return inner.request(method, url, headers, requestBody, response);

    auto copy = kj::heap(headers.cloneShallow());
    if (rawHost != *host) copy->set(kj::HttpHeaderId::HOST, kj::mv(*host));
    if (!preserveIp) {
      KJ_IF_MAYBE(a, address) {
        copy->set(hXRealIp, *a);
      } else {
        copy->unset(hXRealIp);
      }
    }
    auto promise = inner.request(method, url, *copy, requestBody, response);
    return promise.attach(kj::mv(copy));
  }
  return response.sendError(400, "Bad Request", table);
}

// =======================================================================================

AltPortService::AltPortService(GatewayService& inner, kj::HttpHeaderTable& headerTable,
                               kj::StringPtr baseUrlParam, kj::StringPtr wildcardHost, kj::Maybe<uint> bookmarkPort)
    : inner(inner), headerTable(headerTable),
      baseUrl(kj::Url::parse(baseUrlParam)),
      wildcardHost(wildcardHost, baseUrl.scheme),
      wildcardHostWithoutPort(stripPort(wildcardHost), baseUrl.scheme), bookmarkPort(bookmarkPort) {
  baseUrl.host = KJ_REQUIRE_NONNULL(gatewayHttp::canonicalAuthority(baseUrl.host, baseUrl.scheme));
  baseHostWithoutPort = stripPort(baseUrl.host);
}

kj::Promise<void> AltPortService::request(
    kj::HttpMethod method, kj::StringPtr url, const kj::HttpHeaders& headers,
    kj::AsyncInputStream& requestBody, Response& response) {
  if (maybeRedirect(method, url, headers, response)) {
    return kj::READY_NOW;
  } else if (bookmarkPort != nullptr) {
    // The retired Rust shell port serves bookmark redirects only.
    return response.sendError(421, "Misdirected Request", headerTable);
  } else {
    auto out = kj::heap<util::http::ExtraHeadersResponse>(response, inner.defaultHeaders);
    auto promise = inner.handleForeignHostname(KJ_ASSERT_NONNULL(headers.get(kj::HttpHeaderId::HOST)),
        method, url, headers, requestBody, *out, true);
    return promise.attach(kj::mv(out));
  }
}

bool AltPortService::maybeRedirect(kj::HttpMethod method, kj::StringPtr url,
                                   const kj::HttpHeaders& headers, Response& response) {
  KJ_IF_MAYBE(host, headers.get(kj::HttpHeaderId::HOST)) {
    auto stripped = stripPort(*host);
    KJ_IF_MAYBE(port, bookmarkPort) {
      auto expected = *port == 443 ? kj::str(stripped) : kj::str(stripped, ':', *port);
      if (expected != *host) return false;
    }
    kj::String target;
    if (stripped == baseHostWithoutPort) {
      target = kj::str(baseUrl.host);
    } else KJ_IF_MAYBE(hostId, wildcardHostWithoutPort.match(stripped)) {
      target = wildcardHost.makeHost(*hostId);
    } else {
      return false;
    }
    kj::HttpHeaders out(headerTable);
    out.set(kj::HttpHeaderId::LOCATION, kj::str(baseUrl.scheme, "://", target, url));
    if (bookmarkPort != nullptr) {
      response.send(307, "Temporary Redirect", out, uint64_t(0));
    } else if (method == kj::HttpMethod::GET || method == kj::HttpMethod::HEAD) {
      response.send(301, "Moved Permanently", out, uint64_t(0));
    } else {
      response.send(308, "Permanent Redirect", out, uint64_t(0));
    }
    return true;
  }

  return false;
}

}  // namespace sandstorm
