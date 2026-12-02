import { finished } from "node:stream/promises";
import { StringDecoder } from "node:string_decoder";
import Capnp from "/imports/server/capnp";
import { RESPONSE_HEADER_WHITELIST } from "/imports/server/header-whitelist";
import { responseCodes } from "/imports/server/web-session";

const WebSession = Capnp.importSystem("sandstorm/web-session.capnp").WebSession;
// Match the C++ bridge: default Cap'n Proto message allowance, minus the RPC envelope.
const RPC_BYTES = (8 * 1024 * 1024 - 256) * 8;
const tooLarge = () => new Error("HTTP response exceeds the grain RPC message size.");

function parseETag(input) {
  if (!input) return;
  let value = input.trim();
  const weak = value.startsWith("W/");
  if (weak) value = value.slice(2);
  if (!value.startsWith('"') || !value.endsWith('"')) return;
  try {
    return {value: JSON.parse(value), weak};
  } catch {
    return;
  }
}

function metadata(headers) {
  const fields = {};
  if (headers["content-type"]) fields.mimeType = headers["content-type"];
  if (headers["content-encoding"]) fields.encoding = headers["content-encoding"];
  if (headers["content-language"]) fields.language = headers["content-language"];
  return fields;
}

async function readBody(resp, limit, html) {
  const declared = resp.headers["content-length"];
  if (declared !== undefined && Number(declared) > limit) throw tooLarge();
  let buffer = Buffer.alloc(0), length = 0;
  let text = "", textBytes = 0;
  const decoder = html && new StringDecoder("utf8");
  const appendText = part => {
    textBytes += Buffer.byteLength(part);
    if (textBytes > limit) throw tooLarge();
    text += part;
  };
  for await (const chunk of resp) {
    const end = length + chunk.length;
    if (end > limit) throw tooLarge();
    if (decoder) {
      appendText(decoder.write(chunk));
    } else {
      if (end > buffer.length) {
        const next = Buffer.allocUnsafe(Math.min(limit, Math.max(end, 4096, buffer.length * 2)));
        buffer.copy(next, 0, 0, length);
        buffer = next;
      }
      chunk.copy(buffer, length);
    }
    length = end;
  }
  if (resp.aborted || resp.complete === false) throw new Error("Incomplete HTTP response.");
  if (decoder) {
    appendText(decoder.end());
    return text;
  }
  return buffer.subarray(0, length);
}

export async function readHttpResponse(resp, ignoreBody) {
  try {
    const status = responseCodes[resp.statusCode];
    if (!status) throw new Error("Unsupported HTTP response status " + resp.statusCode);
    const headers = resp.headers;
    const additionalHeaders = [];
    for (const [name, values] of Object.entries(headers)) {
      if (RESPONSE_HEADER_WHITELIST.matches(name)) {
        for (const value of Array.isArray(values) ? values : [values]) {
          additionalHeaders.push({name, value});
        }
      }
    }
    const response = {additionalHeaders};
    const etag = parseETag(headers.etag);
    const body = Buffer.alloc(0);
    let target, field, html = false;
    switch (status.type) {
      case "content": {
        const content = {statusCode:status.code, ...metadata(headers), body:{bytes:body}};
        if (etag) content.eTag = etag;
        const parts = (headers["content-disposition"] || "").split(";");
        if (parts.shift().trim().toLowerCase() === "attachment") {
          const filename = parts.map(p => /^\s*filename\s*=\s*(.*)$/i.exec(p)).find(Boolean);
          if (filename) content.disposition = {download:filename[1].trim().replace(/^"(.*)"$/, "$1")};
        }
        response.content = content;
        target = content.body;
        field = "bytes";
        break;
      }
      case "noContent":
        response.noContent = {shouldResetForm:status.shouldResetForm};
        if (etag) response.noContent.eTag = etag;
        break;
      case "redirect":
        response.redirect = {isPermanent:status.isPermanent, switchToGet:status.switchToGet};
        if (headers.location) response.redirect.location = headers.location;
        break;
      case "preconditionFailed":
        response.preconditionFailed = etag ? {matchingETag:etag} : {};
        break;
      case "clientError":
      case "serverError": {
        const error = status.type === "clientError" ? {statusCode:status.clientErrorCode} : {};
        response[status.type] = error;
        html = (headers["content-type"] || "").split(";")[0].trim().toLowerCase() === "text/html";
        if (html) {
          error.descriptionHtml = "";
          target = error;
          field = "descriptionHtml";
        } else {
          error.nonHtmlBody = {...metadata(headers), data:body};
          target = error.nonHtmlBody;
          field = "data";
        }
        break;
      }
    }
    // Serialize only the metadata, including its pointer tables and text padding.
    // Empty Text already occupies one word, which also covers its NUL when populated.
    const remaining = RPC_BYTES - Capnp.serialize(WebSession.Response, response).length;
    if (remaining < 0) throw tooLarge();
    if (target && !ignoreBody) {
      target[field] = await readBody(resp, remaining, html);
    } else {
      // Node's HTTP parser defines these as bodyless; allow it to finish and
      // reuse the connection. Other discarded statuses can carry arbitrary data.
      if (ignoreBody || resp.statusCode === 204 || resp.statusCode === 304) {
        const ended = finished(resp, {readable:true, writable:false, cleanup:true});
        resp.resume();
        await ended;
      } else {
        resp.destroy();
      }
    }
    if (field === "data" && !headers["content-type"] && !target.data.length) {
      delete response[status.type].nonHtmlBody;
    }
    return response;
  } catch (error) {
    resp.destroy();
    throw error;
  }
}
