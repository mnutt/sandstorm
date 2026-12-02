import { fetchWithTimeout, withSsrfSafeFetch } from "/imports/server/networking";

async function limitedContent(response, limit, binary) {
  if (!Number.isSafeInteger(limit) || limit < 0) throw new TypeError("Invalid HTTP response byte limit");
  const tooLarge = () => new Error("HTTP response exceeds the configured byte limit");
  if (!response.ok || Number(response.headers.get("content-length")) > limit) {
    await response.body?.cancel();
    if (!response.ok) throw new Error("HTTP request failed with status " + response.status);
    throw tooLarge();
  }

  // Coalesce fragments as they arrive, so a small chunk size cannot grow a
  // separate array of per-chunk objects far beyond the byte allowance.
  let bytes = Buffer.alloc(0);
  let length = 0;
  if (response.body) {
    for await (const chunk of response.body) {
      const end = length + chunk.byteLength;
      if (end > limit) throw tooLarge();
      if (end > bytes.length) {
        const next = Buffer.allocUnsafe(Math.min(limit, Math.max(end, 4096, bytes.length * 2)));
        bytes.copy(next, 0, 0, length);
        bytes = next;
      }
      bytes.set(chunk, length);
      length = end;
    }
  }

  const content = bytes.subarray(0, length);
  return binary ? content : new TextDecoder().decode(content);
}

async function toLegacyResponse(response, binary, maxResponseBytes) {
  const headers = Object.fromEntries(response.headers.entries());
  const content = maxResponseBytes === undefined
    ? (binary ? Buffer.from(await response.arrayBuffer()) : await response.text())
    : await limitedContent(response, maxResponseBytes, binary);
  let data;

  if (!binary && content) {
    try {
      data = JSON.parse(content);
    } catch (err) {
      // Meteor's HTTP package left data undefined when a response was not JSON.
    }
  }

  const result = {
    content,
    data,
    headers,
    statusCode: response.status,
  };

  if (!response.ok) {
    const error = new Error("HTTP request failed with status " + response.status);
    error.response = result;
    throw error;
  }

  return result;
}

async function httpCallAsync(method, url, options = {}) {
  const headers = new Headers(options.headers);
  let body = options.content;
  if (options.data !== undefined) {
    body = JSON.stringify(options.data);
    if (!headers.has("content-type")) headers.set("content-type", "application/json");
  }

  const init = {
    body,
    headers,
    method,
    redirect: options.redirect,
    timeoutMs: options.timeout,
  };
  const binary = options.binary || options.npmRequestOptions?.encoding === null;
  const consume = response => toLegacyResponse(response, binary, options.maxResponseBytes);

  if (options.ssrfSafeDb) {
    return await withSsrfSafeFetch(options.ssrfSafeDb, url, init, consume);
  }

  const response = await fetchWithTimeout(url, init, options.timeout);
  return await consume(response);
}

export { httpCallAsync };
