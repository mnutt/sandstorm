import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire, registerHooks, stripTypeScriptTypes } from "node:module";
import { Readable, PassThrough } from "node:stream";
import { fileURLToPath } from "node:url";
import { test } from "node:test";

const root = new URL("../", import.meta.url);
const paths = {
  "/imports/server/capnp":"node_modules/capnp.js",
  "/imports/server/web-session":"shell/imports/server/web-session.ts",
  "/imports/server/header-whitelist":"shell/imports/server/header-whitelist.js",
};
process.env.NODE_PATH = ["src", "deps/capnproto/c++/src"].map(p => fileURLToPath(new URL(p, root))).join(":");
createRequire(import.meta.url)("../node_modules/capnp.js");
const hooks = registerHooks({resolve(name, context, next) {
  return next(Object.hasOwn(paths, name) ? new URL(paths[name], root).href : name, context);
}, load(url, context, next) {
  if (url.endsWith("/web-session.ts")) {
    return {format:"module", shortCircuit:true, source:stripTypeScriptTypes(readFileSync(new URL(url), "utf8"))};
  }
  return next(url, context);
}});
const {readHttpResponse} = await import("../shell/imports/server/drivers/external-http-response.js");
hooks.deregister();

function incoming(statusCode, headers = {}, chunks = []) {
  return Object.assign(Readable.from(chunks), {statusCode, headers});
}

test("response conversion preserves metadata and returns header-only replies immediately", async () => {
  for (const [code, expected] of [[205, {noContent:{shouldResetForm:true, eTag:{weak:true,value:"id"}}}],
    [307, {redirect:{isPermanent:false,switchToGet:false,location:"/next"}}],
    [412, {preconditionFailed:{matchingETag:{weak:true,value:"id"}}}]]) {
    const stream = Object.assign(new PassThrough(), {statusCode:code,headers:{location:"/next",etag:'W/"id"',"content-length":"999999999"}});
    assert.deepEqual(await readHttpResponse(stream, false), {...expected,additionalHeaders:[]});
    assert.equal(stream.destroyed, true);
  }
  const head = incoming(200, {"content-type":"application/json","content-length":"999999999"});
  const response = await readHttpResponse(head, true);
  assert.equal(head.readableFlowing, true);
  assert.equal(response.content.mimeType, "application/json");
  assert.equal(response.content.body.bytes.length, 0);
});

test("response bodies handle fragmented data, HTML and premature stream termination", async () => {
  const bytes = Buffer.from("héllo");
  for (const [code, mime] of [[200,"application/octet-stream"], [400,"text/html; charset=UTF-8"]]) {
    const r = await readHttpResponse(incoming(code, {"content-type":mime}, [bytes.subarray(0,2), bytes.subarray(2)]));
    if (code === 400) assert.equal(r.clientError.descriptionHtml, bytes.toString());
    else assert.deepEqual(r.content.body.bytes, bytes);
  }
  const broken = Object.assign(new PassThrough(), {statusCode:200,headers:{}});
  const pending = readHttpResponse(broken, false);
  broken.write(bytes);
  broken.destroy(new Error("connection closed"));
  await assert.rejects(pending, /connection closed/);
});

test("body allowance includes the RPC metadata and decoded HTML byte size", async () => {
  const max = (8 * 1024 * 1024 - 256) * 8;
  const declared = incoming(200, {"content-length":String(max - 8),"content-type":"metadata occupies space"});
  await assert.rejects(readHttpResponse(declared), /RPC message size/);
  assert.equal(declared.destroyed, true);
  const block = Buffer.alloc(512 * 1024, 0xff);
  const html = incoming(500, {"content-type":"text/html"}, Array(44).fill(block));
  await assert.rejects(readHttpResponse(html), /RPC message size/);
});
