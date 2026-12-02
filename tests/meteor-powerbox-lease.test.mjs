import assert from "node:assert/strict";
import { test } from "node:test";
import { createGrainLeases } from "../shell/imports/server/rust-shell-grain-leases.mjs";

test("a held hosted wait permits nested selection and survives lost poll and acknowledgment replies", async () => {
  const scope = "1".repeat(64), request = "2".repeat(64), nested = "3".repeat(64);
  const signal = new AbortController().signal;
  const entered = Promise.withResolvers(), release = Promise.withResolvers();
  let polls = 0, acknowledgments = 0, closed = 0;
  const leases = createGrainLeases({
    open: async () => ({ handle: {}, view: {} }), keep: async () => {}, validate: async () => {},
    close: async () => {}, powerbox: {
      open: async () => ({ handle: {}, view: { status: "choices" } }),
      select: async () => ({ status: "nested", view: { status: "complete", token: "child" } }),
      async poll() {
        if (++polls === 1) {
          entered.resolve();
          await release.promise;
          throw new Error("reply lost");
        }
        return { status: "complete", token: "receipt" };
      },
      async acknowledge(_request, { deliveredToken }) {
        assert.equal(deliveredToken, "receipt");
        if (++acknowledgments === 1) throw new Error("reply lost");
        return {};
      },
      close: async () => { ++closed; },
    },
  });
  const { lease } = await leases.open("login", "account", { scope, grainId: "grain" }, signal);
  const invoke = (operation, more = {}) => leases.powerbox("login", { scope, lease, request, operation, ...more }, signal);
  await invoke("begin");
  const waiting = invoke("poll");
  await entered.promise;
  assert.equal((await invoke("select", { mode: "nested", nestedRequest: nested, nestedOperation: "select" })).view.token, "child");
  await assert.rejects(invoke("poll"), { status: 409 });
  release.resolve();
  await assert.rejects(waiting, /reply lost/);
  assert.equal((await invoke("poll")).token, "receipt");
  await assert.rejects(invoke("acknowledge", { deliveredToken: "receipt" }), /reply lost/);
  assert.equal((await invoke("poll")).token, "receipt");
  await invoke("acknowledge", { deliveredToken: "receipt" });
  assert.equal(closed, 0);
  await invoke("cancel");
  assert.equal(closed, 1);
});
