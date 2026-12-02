import assert from "node:assert/strict";
import { test } from "node:test";
import net from "node:net";
import dgram from "node:dgram";
import { once } from "node:events";
import { setTimeout as delay } from "node:timers/promises";
import { NetworkGrant, addressToString, connectTcp, listenTcp, sendUdp, listenUdp } from "../shell/imports/server/drivers/ip-sockets.mjs";

function authority() {
  let revoke;
  let stopped = 0;
  const grant = new NetworkGrant(async stop => {
    revoke = stop;
    return () => { ++stopped; };
  }, () => {}, (a, b) => a.id === b.id);
  return { grant, revoke: () => revoke(), stopped: () => stopped };
}

test("IPv6 formatting covers full width, compression, IPv4 mapped and zero", () => {
  assert.equal(addressToString({ upper64: 0xfedcba9876543210n, lower64: 0x1122334455667788n }),
      "fedc:ba98:7654:3210:1122:3344:5566:7788");
  assert.equal(addressToString({ upper64: 0x20010db800000000n, lower64: 1 }), "2001:db8::1");
  assert.equal(addressToString({ upper64: 0, lower64: 0xffffc0000201n }), "192.0.2.1");
  assert.equal(addressToString({ upper64: 0, lower64: 0 }), "::");
});

test("deadline interrupts pending observation and disposes its late handle", async () => {
  let deadline, finish, stopped = 0;
  const grant = new NetworkGrant(() => new Promise(resolve => { finish = resolve; }),
      revoke => { deadline = revoke; });
  const pending = grant.acquire();
  await Promise.resolve();
  deadline();
  await assert.rejects(pending);
  finish(() => { ++stopped; });
  await delay(0);
  assert.equal(stopped, 1);
  await assert.rejects(grant.acquire());
});

test("TCP serializes downstream writes and closes the connection on withdrawal", { timeout: 5000 }, async t => {
  const server = net.createServer();
  t.after(() => server.close());
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const auth = authority();
  const connected = once(server, "connection");
  let finishWrite, started;
  let seen = new Promise(resolve => { started = resolve; });
  const writes = [];
  const { upstream } = await connectTcp(auth.grant, "127.0.0.1", server.address().port, false, {
    write(data) {
      writes.push(data.toString());
      started();
      return new Promise(resolve => { finishWrite = resolve; });
    },
    done() {},
  });
  const [peer] = await connected;
  t.after(() => peer.destroy());
  peer.write("first");
  await seen;
  peer.write("second");
  await delay(20);
  assert.deepEqual(writes, ["first"]);
  seen = new Promise(resolve => { started = resolve; });
  finishWrite();
  await seen;
  assert.deepEqual(writes, ["first", "second"]);
  const bytes = once(peer, "data");
  await upstream.write(Buffer.from("upstream"));
  assert.equal((await bytes)[0].toString(), "upstream");
  const closed = once(peer, "close");
  auth.revoke();
  await closed;
  finishWrite();
  await assert.rejects(upstream.write(Buffer.from("closed")));
  assert.equal(auth.stopped(), 1);
});

test("UDP reuses a source port per return capability and delivers interleaved replies", { timeout: 5000 }, async t => {
  const server = dgram.createSocket("udp4");
  t.after(() => server.close());
  server.bind(0, "127.0.0.1");
  await once(server, "listening");
  const received = [];
  server.on("message", (msg, peer) => {
    received.push([msg.toString(), peer.port]);
    server.send(msg, peer.port, peer.address);
  });
  const auth = authority();
  const replies = [];
  const target = id => ({ id, send: data => { replies.push([id, data.toString()]); } });
  const send = (text, id) => sendUdp(auth.grant, "127.0.0.1", server.address().port, Buffer.from(text), target(id));
  await Promise.all([send("a", 1), send("b", 2), send("c", 1)]);
  while (replies.length < 3) await delay(2);
  assert.deepEqual(replies.sort(), [[1,"a"],[1,"c"],[2,"b"]]);
  const ports = Object.fromEntries(received);
  assert.equal(ports.a, ports.c);
  assert.notEqual(ports.a, ports.b);
  auth.revoke();
  await assert.rejects(send("closed", 1));
});

test("releasing a UDP listener invalidates reply handles", { timeout: 5000 }, async t => {
  // Pick an ephemeral loopback port and release it before opening the capability listener.
  const client = dgram.createSocket("udp4");
  t.after(() => client.close());
  client.bind(0, "127.0.0.1");
  await once(client, "listening");
  const probe = dgram.createSocket("udp4");
  probe.bind(0, "127.0.0.1");
  await once(probe, "listening");
  const port = probe.address().port;
  const closed = once(probe, "close");
  probe.close();
  await closed;
  let gotReply;
  const reply = new Promise(resolve => { gotReply = resolve; });
  const { handle } = await listenUdp(authority().grant, port, {send(_, port) { gotReply(port); }});
  client.send("hi", port, "127.0.0.1");
  const returned = await reply;
  const alternate = returned.send(Buffer.from("reply"), {id: "other", send() {}});
  handle.close();
  await assert.rejects(alternate);
  await assert.rejects(returned.send(Buffer.from("closed")));
});

test("repeated RPC wrappers for one endpoint compare equal", { skip: !process.env.SANDSTORM_NATIVE_BUILD_DIR }, async () => {
  const { createRequire } = await import("node:module");
  const require = createRequire(import.meta.url);
  const dir = process.env.SANDSTORM_NATIVE_BUILD_DIR + "/node-capnp";
  const capnp = require(dir + "/capnp.js");
  const addon = require(dir + "/capnp.node");
  const schema = require(dir + "/test.capnp").TestInterface;
  const first = new capnp.Capability({}, schema);
  const clone = first.clone();
  const second = new capnp.Capability({}, schema);
  try {
    assert.equal(addon.sameCapability(first, clone), true);
    assert.equal(addon.sameCapability(first, second), false);
  } finally {
    [first, clone, second].forEach(cap => cap.close());
  }
});

test("a retained port observes withdrawal across an idle interval", async () => {
  const auth = authority();
  const root = auth.grant.retain();
  const port = auth.grant.retain();
  const lease = await auth.grant.acquire();
  lease.release();
  root();
  assert.equal(auth.stopped(), 0);
  auth.revoke();
  assert.equal(auth.stopped(), 1);
  await assert.rejects(auth.grant.acquire());
  port();
});

test("withdrawal cancels an accepted TCP handshake still waiting on the grain", { timeout: 5000 }, async t => {
  const probe = net.createServer();
  probe.listen(0, "127.0.0.1");
  await once(probe, "listening");
  const portNum = probe.address().port;
  const closed = once(probe, "close");
  probe.close();
  await closed;

  const auth = authority();
  let started;
  const handshake = new Promise(resolve => { started = resolve; });
  let canceled = 0;
  await listenTcp(auth.grant, portNum, {
    connect() {
      started();
      let fail;
      const pending = new Promise((resolve, reject) => { fail = reject; });
      pending.cancel = () => { ++canceled; fail(new Error("Canceled")); };
      return pending;
    },
  });
  const client = net.connect(portNum, "127.0.0.1");
  t.after(() => client.destroy());
  const ended = once(client, "close");
  await handshake;
  auth.revoke();
  await ended;
  assert.equal(canceled, 1);
});

test("a failed datagram leaves no approved peer or retained binding", async () => {
  const auth = authority();
  const keep = auth.grant.retain();
  try {
    await assert.rejects(sendUdp(auth.grant, "127.0.0.1", 0, Buffer.from("invalid port"), { id: 1 }));
    await delay(0);
    assert.equal(auth.grant.bindings.size, 0);
  } finally {
    keep();
  }
});

test("withdrawal interrupts a pending UDP send before the peer is admitted", async t => {
  const auth = authority();
  let finish, started;
  const sending = new Promise(resolve => { started = resolve; });
  const create = dgram.createSocket;
  t.mock.method(dgram, "createSocket", (...args) => {
    const socket = create(...args);
    socket.send = (_data, _port, _host, callback) => { finish = callback; started(); };
    return socket;
  });
  const pending = sendUdp(auth.grant, "127.0.0.1", 12345, Buffer.from("pending"), { id: 3 });
  await sending;
  const [binding] = auth.grant.bindings;
  auth.revoke();
  await assert.rejects(pending);
  finish(null);
  await delay(0);
  assert.equal(binding.peers.size, 0);
  assert.equal(auth.grant.bindings.size, 0);
});

test("TCP write RPC completes only after Node flushes the write", async t => {
  const server = net.createServer(socket => socket.resume());
  t.after(() => server.close());
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const connect = net.connect;
  let flushed;
  t.mock.method(net, "connect", (...args) => {
    const socket = connect(...args);
    socket.write = (_data, callback) => { flushed = callback; return false; };
    return socket;
  });
  const auth = authority();
  const { upstream } = await connectTcp(auth.grant, "127.0.0.1", server.address().port, false, { done() {} });
  let finished = false;
  const write = upstream.write(Buffer.from("waiting")).then(() => { finished = true; });
  await Promise.resolve();
  assert.equal(finished, false);
  flushed(null);
  await write;
  assert.equal(finished, true);
  auth.revoke();
});

test("idle UDP bindings retire and late send completions cannot extend a reply", async t => {
  t.mock.timers.enable({ apis: ["Date", "setInterval"], now: 1700000000000 });
  const auth = authority();
  const keep = auth.grant.retain();
  t.after(keep);
  let complete, submitted;
  let sent = new Promise(resolve => { submitted = resolve; });
  const create = dgram.createSocket;
  t.mock.method(dgram, "createSocket", (...args) => {
    const socket = create(...args);
    socket.send = (_message, _port, _address, callback) => { complete = callback; submitted(); };
    return socket;
  });

  const first = sendUdp(auth.grant, "127.0.0.1", 12345, Buffer.from("first"), {id: 1});
  await sent;
  complete(null);
  await first;
  t.mock.timers.tick(120001);
  await delay(0);
  assert.equal(auth.grant.bindings.size, 0);

  sent = new Promise(resolve => { submitted = resolve; });
  const send = sendUdp(auth.grant, "127.0.0.1", 12345, Buffer.from("late"), {id: 2},
      new AbortController().signal, Date.now() + 50);
  await sent;
  const [binding] = auth.grant.bindings;
  t.mock.timers.tick(51);
  complete(null);
  await assert.rejects(send);
  assert.equal(binding.peers.size, 0);
});
