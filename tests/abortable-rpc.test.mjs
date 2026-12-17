// Run with the bundle's Node so the native addon and Node ABI match.
import test from "node:test";
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import path from "node:path";
import { awaitRpc } from "../shell/imports/server/abortable-rpc.mjs";

test("canceling an outstanding native RPC handles the cleanup continuation", async () => {
  const build = process.env.SANDSTORM_NATIVE_BUILD_DIR || fileURLToPath(new URL("../build/dev/", import.meta.url));
  const capnp = createRequire(import.meta.url)(path.join(build, "bundle/node_modules/capnp.js"));
  const { EmailSendPort } = capnp.import(path.join(build, "bundle/usr/include/sandstorm/email.capnp"));
  const { resolve: started, promise: entered } = Promise.withResolvers();
  const { resolve: release, promise: hold } = Promise.withResolvers();
  const port = new capnp.Capability({ send() { started(); return hold; } }, EmailSendPort);
  const controller = new AbortController();
  try {
    const pending = awaitRpc(port.send({ subject: "Waiting" }), controller.signal);
    await entered;
    controller.abort();
    await assert.rejects(pending, /cancel/i);
  } finally {
    release({});
    port.close();
  }
});
