// Sandhost v1 protocol client, adapted from sandhost/client for CommonJS.
// Shared by the Meteor server and bundled setup helper; keep wire compatibility with Sandhost.
"use strict";

const fs = require("node:fs");
const { isIP } = require("node:net");
const https = require('node:https');
const http = require('node:http');
const { createPrivateKey, createPublicKey, createHash, randomBytes, sign } = require('node:crypto');

function parseWebkey(value) {
  if (typeof value !== "string" || !URL.canParse(value.trim())) {
    throw new Error("Invalid Sandcats API webkey URL");
  }
  const url = new URL(value.trim());
  if (url.protocol !== "https:" || url.username || url.password ||
      url.pathname !== "/" || url.search || !/^#[A-Za-z0-9_-]+$/.test(url.hash)) {
    throw new Error("Sandcats API webkey must be https://API-HOST/#TOKEN");
  }
  return { origin: url.origin, apiToken: url.hash.slice(1) };
}

function readWebkey(path) {
  const fd = fs.openSync(path, fs.constants.O_RDONLY | fs.constants.O_NOFOLLOW);
  try {
    const stat = fs.fstatSync(fd);
    if (!stat.isFile() || stat.size > 8192) {
      throw new Error("Sandcats API webkey must be a regular file");
    }
    return parseWebkey(fs.readFileSync(fd, "utf8"));
  } finally {
    fs.closeSync(fd);
  }
}

function explicitAddress(value) {
  if (isIP(value) !== 4 || !value.startsWith("100.") ||
      Number(value.split(".")[1]) < 64 || Number(value.split(".")[1]) > 127) {
    throw new Error("Explicit Sandcats address must be a Tailscale IPv4 in 100.64.0.0/10");
  }
  return value;
}

function addressConfig(mode = "observed", ipAddress = "") {
  if (mode === "explicit") return { addressMode: mode, ipAddress: explicitAddress(ipAddress) };
  if (mode !== "observed" || ipAddress) throw new Error("Invalid Sandcats address mode/configuration");
  return { addressMode: mode };
}

function localAddress(bindIp) {
  return !bindIp || bindIp.startsWith("127.") || bindIp === "::1" || bindIp === "0.0.0.0"
    ? undefined : bindIp;
}

// Strict IPv4 parsing shared by IP discovery and client-side validation.
function observedAddress(value) {
  if (typeof value !== 'string' || !/^(0|[1-9]\d{0,2})(\.(0|[1-9]\d{0,2})){3}$/.test(value)) throw new Error('invalid_ipv4');
  const [a, b, c, d] = value.split('.').map(Number);
  if ([a,b,c,d].some(n => n > 255) || a === 0 || a === 10 || a === 127 || a >= 224 ||
      (a === 100 && b >= 64 && b <= 127) || (a === 169 && b === 254) ||
      (a === 172 && b >= 16 && b <= 31) || (a === 192 && b === 168) ||
      (a === 192 && b === 0 && c === 2) || (a === 198 && b === 51 && c === 100) ||
      (a === 203 && b === 0 && c === 113) || (a === 198 && (b === 18 || b === 19))) throw new Error('observed_address_not_public_ipv4');
  return value;
}

// HTTP is an explicit development exception for loopback destinations only.
function apiUrl(value, allowLocalHttp = false) {
  const url = new URL(value);
  if (url.username || url.password || url.hash) throw new Error('API URL cannot contain credentials or a fragment');
  const local = url.hostname === 'localhost' || url.hostname.endsWith('.localhost') || url.hostname === '127.0.0.1';
  if (url.protocol !== 'https:' && !(allowLocalHttp && url.protocol === 'http:' && local)) {
    throw new Error('HTTPS required (local HTTP requires --allow-local-http and a localhost URL)');
  }
  return url;
}

const httpAgent = new http.Agent({ keepAlive: true, maxSockets: 4 });
const agent = new https.Agent({ keepAlive: true, maxSockets: 4 });

// Force IPv4 for BOTH discovery and authenticated updates. Otherwise the two calls could
// take different address families. Use the same localAddress for multi-homed installations.
async function transport(request, { localAddress, allowLocalHttp = false } = {}) {
  const url = apiUrl(request.url, allowLocalHttp);
  const localHttp = url.protocol === 'http:';
  const body = request.body ? Buffer.from(await request.arrayBuffer()) : undefined;
  return new Promise((resolve, reject) => {
    const req = (localHttp ? http : https).request(url, {
      method: request.method, headers: Object.fromEntries(request.headers),
      family: 4, localAddress, agent: localHttp ? httpAgent : agent,
      // Pin local development hostnames to loopback rather than trusting DNS.
      ...(localHttp ? { lookup: (_name, options, cb) => options.all
        ? cb(null, [{address: '127.0.0.1', family: 4}]) : cb(null, '127.0.0.1', 4) } : {}),
      signal: AbortSignal.timeout(20000),
    }, res => {
      const chunks = []; let size = 0;
      res.on('data', chunk => {
        size += chunk.length;
        if (size > 65536) res.destroy(new Error('Response too large'));
        else chunks.push(chunk);
      });
      res.on('error', reject);
      res.on('end', () => resolve(new Response(Buffer.concat(chunks), {
        status: res.statusCode, headers: Object.fromEntries(Object.entries(res.headers)
          .filter(([, value]) => value !== undefined).map(([name, value]) => [name, Array.isArray(value) ? value.join(', ') : value])),
      })));
    });
    req.on('error', reject);
    req.end(body);
  });
}

function apiHeaders({ apiToken } = {}) {
  return { 'X-Sandstorm-Passthrough': 'address', ...(apiToken ? { Authorization: `Bearer ${apiToken}` } : {}) };
}

// Reuses Sandstorm's existing PEM id_rsa key. No certificate upload or TLS mTLS required.
function signedRequest(origin, path, fields, privateKey, options = {}) {
  if (apiUrl(origin, options.allowLocalHttp).origin !== origin || !/^\/[a-z/-]+$/.test(path)) {
    throw new Error('Invalid Sandcats API origin or path');
  }
  const body = new URLSearchParams(fields).toString();
  const timestamp = String(options.timestamp ?? Date.now());
  const nonce = options.nonce ?? randomBytes(24).toString('base64url');
  const bodyHash = createHash('sha256').update(body).digest('base64url');
  const message = ['sandhost-v1', origin, 'POST', path, timestamp, nonce, bodyHash].join('\n');
  const signature = sign('RSA-SHA256', Buffer.from(message), createPrivateKey(privateKey)).toString('base64url');
  return new Request(origin + path, { method: 'POST', body, headers: {
    ...apiHeaders(options), 'Content-Type': 'application/x-www-form-urlencoded', 'X-Sandstorm-App-Sandhost': 'cats',
    'X-Sandstorm-App-Sandhost-Timestamp': timestamp, 'X-Sandstorm-App-Sandhost-Nonce': nonce, 'X-Sandstorm-App-Sandhost-Signature': signature,
  } });
}
function publicKey(privateKey) {
  return createPublicKey(privateKey).export({ format: 'der', type: 'spki' }).toString('base64url');
}
async function call(origin, path, fields, privateKey, options = {}) {
  const response = await (options.transport || transport)(signedRequest(origin, path, fields, privateKey, options), options);
  let result;
  try { result = await response.json(); } catch {
    // A parser's error can quote the response body. Never expose provider-controlled text.
    throw new Error('Sandcats API returned invalid JSON');
  }
  if (!response.ok) {
    const error = new Error(`Sandcats API request failed (HTTP ${response.status})`);
    error.status = response.status; error.code = result.error; throw error;
  }
  return result; // publication=pending is accepted desired state, not confirmed DNS publication.
}

module.exports = {
  parseWebkey, readWebkey, addressConfig, localAddress, observedAddress, apiUrl,
  transport, apiHeaders, signedRequest, publicKey, call,
};
