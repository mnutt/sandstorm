// Sandstorm - Personal Cloud Sandbox
// Copyright (c) 2014 Sandstorm Development Group, Inc. and contributors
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

import { Meteor } from "meteor/meteor";
import { Match, check } from "meteor/check";

import { externalHttpMethods } from "../../shared/external-http-methods.js";
import { httpAuthorization } from "./http-authorization.mjs";
import { RPC_BYTES } from "./http-limits.mjs";
import { httpCallAsync } from "/imports/server/http-helpers";
import { PersistentImpl } from "/imports/server/persistent";
import { makePinnedLookup, ssrfSafeLookup } from "/imports/server/networking";
import { REQUEST_HEADER_WHITELIST } from "/imports/server/header-whitelist";
import { globalDb } from "/imports/db-deprecated";

import { readHttpResponse } from "/imports/server/drivers/external-http-response";

import Url from "url";
import Http from "http";
import Https from "https";
import Capnp from "/imports/server/capnp";
const ApiSession = Capnp.importSystem("sandstorm/api-session.capnp").ApiSession;
const PersistentApiSession =
    Capnp.importSystem("sandstorm/api-session-impl.capnp").PersistentApiSession;

function getOAuthServiceInfo(url) {
  // TODO(soon): Define a table somewhere (probably in a .capnp file) mapping API hosts to OAuth
  //   metadata.
  const matchesBase = (base) => {
    return url === base || url.startsWith(base + '/');
  }
  if (matchesBase("https://apidata.googleusercontent.com") ||
      matchesBase("https://www.googleapis.com")) {
    return {
      service: "google",
      endpoint: "https://www.googleapis.com/oauth2/v4/token",
    };
  } else if (matchesBase("https://api.github.com")) {
    return {
      service: "github",
      endpoint: "https://github.com/login/oauth/access_token",
    };
  } else {
    return null;
  }
}

async function refreshOAuth(url, refreshToken) {
  const serviceInfo = getOAuthServiceInfo(url);
  if (!serviceInfo) {
    throw new Error("Don't know how to OAuth for: " + url);
  }

  const config = await ServiceConfiguration.configurations
      .findOneAsync({ service: serviceInfo.service });
  if (!config) {
    throw new Error("can't refresh OAuth token for service that isn't configured: " +
                    serviceInfo.service);
  }

  const response = await httpCallAsync("POST", serviceInfo.endpoint, {
    ssrfSafeDb: globalDb,
    redirect: "error",
    maxResponseBytes: RPC_BYTES,
    headers: {
      "Content-Type": "application/x-www-form-urlencoded",
      "Accept": "application/json",
    },
    content: "client_id=" + encodeURIComponent(config.clientId)
          + "&client_secret=" + encodeURIComponent(config.secret)
          + "&refresh_token=" + encodeURIComponent(refreshToken)
          + "&grant_type=refresh_token",
  });

  return response.data;
}

function newExternalHttpSession(url, auth, db, saveTemplate) {
  // `url` and `auth` are the corresponding members of `ApiToken.frontendRef.http`.

  const createCap = () => {
    return new Capnp.Capability(new ExternalWebSession(url,
        auth,
        db, saveTemplate), PersistentApiSession);
  };

  return createCap();
}

function registerHttpApiFrontendRef(registry) {
  registry.register({
    frontendRefField: "http",
    typeId: ApiSession.typeId,

    restore(db, saveTemplate, value) {
      return newExternalHttpSession(value.url, value.auth, db, saveTemplate);
    },

    async validate(db, session, request) {
      check(request, {
        url: String,
        auth: Match.OneOf(
            { none: null },
            { bearer: String },
            { basic: { username: String, password: String } },
            { oauth: { credentialToken: String, credentialSecret: String } }),
      });

      if (!request.url.startsWith("https://") &&
          !request.url.startsWith("http://")) {
        throw new Meteor.Error(400, "URL must be HTTP or HTTPS.");
      }

      // Check for URL patterns.
      const parsedUrl = Url.parse(request.url);

      if (parsedUrl.auth) {
        const parts = parsedUrl.auth.split(":");
        if (parts.length === 2) {
          if ("none" in request.auth) {
            request.auth = { basic: { username: parts[0], password: parts[1] } };
          } else {
            throw new Meteor.Error(400, "Can't support multiple authentication mechanisms at once");
          }
        }

        parsedUrl.auth = null;
        request.url = Url.format(parsedUrl);
      }

      if (parsedUrl.hash) {
        if ("none" in request.auth) {
          request.auth = { bearer: parsedUrl.hash.slice(1) };
        } else {
          throw new Meteor.Error(400, "Can't support multiple authentication mechanisms at once");
        }

        parsedUrl.hash = null;
        request.url = Url.format(parsedUrl);
      }

      if (request.auth.oauth) {
        // We did an OAuth handshake client-side.
        const oauthResult = await OAuth.retrieveCredential(request.auth.oauth.credentialToken,
                                                     request.auth.oauth.credentialSecret);

        if (oauthResult instanceof Error) {
          throw oauthResult;
        }

        if (!oauthResult || oauthResult.serviceName !== getOAuthServiceInfo(request.url)?.service) {
          throw new Meteor.Error(403, "OAuth credential does not match this API service.");
        }
        const serviceData = oauthResult.serviceData;
        if (serviceData.refreshToken) {
          request.auth = { refresh: OAuth.openSecret(serviceData.refreshToken) };
        } else {
          request.auth = { bearer: OAuth.openSecret(serviceData.accessToken) };
        }

        // TODO(security): We could maybe add a MembraneRequirement that this user account
        //   possesses credentials for this OAuth service. Conversely, perhaps if an authCode was
        //   specified, we should automatically add the associated credential to the user's
        //   account? (As a non-login credential.)
      }

      const descriptor = { tags: [{ id: ApiSession.typeId }] };
      return { descriptor, requirements: [], frontendRef: request };
    },

    query(db, userAccountId, tagValue) {
      const tag = tagValue ? Capnp.parse(ApiSession.PowerboxTag, tagValue) : {};

      const options = [];

      if (tag.canonicalUrl &&
          (tag.canonicalUrl.startsWith("https://") ||
           tag.canonicalUrl.startsWith("http://"))) {
        const serviceInfo = getOAuthServiceInfo(tag.canonicalUrl);
        if (serviceInfo && tag.oauthScopes) {
          // Note: We don't check if the service is configured, because it's useful to show the
          //   user that the option exists but inform them that it will only work if the admin
          //   configures this service.
          options.push({
            _id: "http-oauth-" + tag.canonicalUrl,
            cardTemplate: "httpOAuthPowerboxCard",
            configureTemplate: "httpOAuthPowerboxConfiguration",
            httpUrl: tag.canonicalUrl,
            oauthServiceInfo: serviceInfo,
            oauthScopes: tag.oauthScopes,
          });
        } else {
          // TODO(soon): Support tag.authentication.

          options.push({
            _id: "http-url-" + tag.canonicalUrl,
            frontendRef: { http: { url: tag.canonicalUrl, auth: { none: null } } },
            cardTemplate: "httpUrlPowerboxCard",
          });
        }
      }

      // Always offer the user the option to connect to an arbitrary URL of their choosing, even
      // if canonicalUrl exists.
      options.push({
        _id: "http-arbitrary",
        cardTemplate: "httpArbitraryPowerboxCard",
        configureTemplate: "httpArbitraryPowerboxConfiguration",
      });

      return options;
    },
  });
}

Meteor.startup(() => { registerHttpApiFrontendRef(globalThis.globalFrontendRefRegistry); });

// =======================================================================================

function requestUrl(base, path) {
  const url = new URL(base);
  if (!["http:", "https:"].includes(url.protocol) || url.username || url.password ||
      url.href.includes("#") || path.includes("#")) {
    throw new Error("Invalid HTTP capability URL or request path.");
  }

  const queryAt = path.indexOf("?");
  const child = queryAt < 0 ? path : path.slice(0, queryAt);
  if (child) {
    const original = url.pathname;
    const prefix = original.replace(/\/$/, "");
    url.pathname = prefix + "/" + child;
    if (url.pathname !== original && !url.pathname.startsWith(prefix + "/")) {
      throw new Error("Request path leaves the granted URL.");
    }
  }

  const query = queryAt < 0 ? "" : path.slice(queryAt + 1);
  if (query) {
    const fixed = url.search;
    const fixedKeys = new Set(url.searchParams.keys());
    url.search = "?" + query;
    if (fixed) {
      for (const key of url.searchParams.keys()) {
        if (fixedKeys.has(key)) throw new Error("Request query conflicts with the granted URL.");
      }

      url.search = fixed + "&" + url.search.slice(1);
    }
  }

  return url;
}

function requestHeaders(context, authorization, content) {
  const headers = Object.create(null);
  headers["user-agent"] = "sandstorm app";
  if (authorization.header) headers.authorization = authorization.header;
  if (content?.mimeType) headers["content-type"] = content.mimeType;
  if (content?.encoding) headers["content-encoding"] = content.encoding;
  headers.accept = context.accept
    ? context.accept.map(t => t.mimeType + "; q=" + t.qValue).join(", ") : "*/*";
  if (context.cookies?.length) {
    headers.cookie = context.cookies.map(c => c.key + "=" + c.val).join("; ");
  }

  const condition = context.eTagPrecondition || {};
  const compose = tags => tags.map(tag =>
    (tag.weak ? "W/" : "") + JSON.stringify(tag.value)).join(", ");
  if ("exists" in condition) headers["if-match"] = "*";
  else if ("doesntExist" in condition) headers["if-none-match"] = "*";
  else if (condition.matchesOneOf) headers["if-match"] = compose(condition.matchesOneOf);
  else if (condition.matchesNoneOf) headers["if-none-match"] = compose(condition.matchesNoneOf);

  for (const header of context.additionalHeaders || []) {
    if (REQUEST_HEADER_WHITELIST.matches(header.name)) {
      const key = header.name.toLowerCase();
      (headers[key] ||= []).push(header.value);
    }
  }

  return headers;
}

// Node keys pooled sockets by origin (and TLS options). Include the approved
// address too, so a DNS change cannot select a socket for the previous peer.
function pinnedAgent(transport) {
  class Agent extends transport.Agent {
    getName(options) {
      return JSON.stringify([super.getName(options), options.approvedAddress]);
    }
  }

  return new Agent({ ...transport.globalAgent.options, keepAlive: true });
}

const httpAgent = pinnedAgent(Http);
const httpsAgent = pinnedAgent(Https);

class ExternalWebSession extends PersistentImpl {
  constructor(url, auth, db, saveTemplate) {
    super(db, saveTemplate);

    this._authorization = httpAuthorization(auth || {}, token => refreshOAuth(url, token));
    this._url = url;
    this._db = db;
  }

  _ensureAuthorization() {
    return this._authorization.get();
  }

  _rejectAuthorization(authorization) {
    this._authorization.reject(authorization);
  }

  get(path, context, ignoreBody) {
    return this._requestHelper(ignoreBody ? "HEAD" : externalHttpMethods.get, path, context);
  }

  post(path, content, context) {
    return this._requestHelper(externalHttpMethods.post, path, context, content);
  }

  put(path, content, context) {
    return this._requestHelper(externalHttpMethods.put, path, context, content);
  }

  delete(path, context) {
    return this._requestHelper(externalHttpMethods.delete, path, context);
  }

  async _requestHelper(method, path, context, content) {
    const url = requestUrl(this._url, path);
    const authorization = await this._ensureAuthorization();
    const headers = requestHeaders(context, authorization, content);
    const safe = await ssrfSafeLookup(this._db, url.href);
    const transport = url.protocol === "https:" ? Https : Http;
    return new Promise((resolve, reject) => {
      const req = transport.request(url, {
        method,
        headers,
        agent: transport === Https ? httpsAgent : httpAgent,
        approvedAddress: safe.address,
        lookup: makePinnedLookup(safe.address, safe.family),
      }, resp => {
        if (resp.statusCode === 401) this._rejectAuthorization(authorization);
        resolve(readHttpResponse(resp, method === "HEAD"));
      });

      req.on("error", reject);
      req.setTimeout(15000, () => {
        const err = new Error("Request timed out.");
        err.kjType = "overloaded";
        req.destroy(err);
      });
      req.end(content?.content);
    });
  }
}
