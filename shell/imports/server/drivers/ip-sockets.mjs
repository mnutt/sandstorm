// Socket resources belonging to one restored network grant share one permission proof.
import net from "node:net";
import tls from "node:tls";
import dgram from "node:dgram";
import { lookup } from "node:dns/promises";
import { once, setMaxListeners } from "node:events";
import { awaitRpc } from "../abortable-rpc.mjs";

const idleMs = 120000;
const unavailable = () => new Error("Network capability is no longer available.");

function interrupted(promise, signal, releaseLate) {
  return new Promise((resolve, reject) => {
    const stop = () => reject(unavailable());
    if (signal.aborted) stop();
    else signal.addEventListener("abort", stop, { once: true });
    Promise.resolve(promise).then(value => {
      if (signal.aborted) releaseLate?.(value);
      else resolve(value);
    }, reject).finally(() => signal.removeEventListener("abort", stop));
  });
}

function socketRpc(request, signal, releaseLate) {
  // The wire binding cancels native RPC work and releases late capabilities.
  // Local implementations can also complete synchronously or return an ordinary promise.
  if (request?.cancel) return awaitRpc(request, signal);
  return interrupted(request, signal, releaseLate);
}

export class NetworkGrant {
  constructor(observe, deadline, sameCapability) {
    this.observe = observe;
    this.deadline = deadline;
    this.sameCapability = sameCapability;
    this.bindings = new Set();
    this.controller = new AbortController();
    setMaxListeners(0, this.controller.signal);
    this.users = 0;
  }

  bindingFor(family, target) {
    const matches = b => b && !b.signal.aborted && b.family === family &&
        (target && b.target ? this.sameCapability(target, b.target) : !target && !b.target);
    if (matches(this.lastBinding)) return this.lastBinding;
    for (const b of this.bindings) {
      if (matches(b)) {
        this.lastBinding = b;
        return b;
      }
    }
  }

  retain() {
    const { signal } = this.controller;
    signal.throwIfAborted();
    if (!this.ready) {
      const revoke = () => {
        this.controller.abort(unavailable());
        this.stop?.();
        this.stop = null;
        this.cancelTimer?.();
      };
      this.cancelTimer = this.deadline(revoke);
      this.ready = Promise.resolve().then(() => {
        signal.throwIfAborted();
        return this.observe(revoke);
      }).then(stop => {
        if (signal.aborted) stop();
        else this.stop = stop;
      }).catch(revoke);
      this.revoke = revoke;
    }
    ++this.users;
    let released = false;
    return () => {
      if (released) return;
      released = true;
      if (--this.users === 0) this.revoke();
    };
  }

  async acquire() {
    const release = this.retain();
    const signal = this.controller.signal;
    try {
      await interrupted(this.ready, signal);
      signal.throwIfAborted();
      return { signal, release };
    } catch (error) {
      release();
      throw error;
    }
  }
}

export function addressToString({ upper64, lower64 }) {
  const bits = (BigInt(upper64) << 64n) | BigInt(lower64);
  if ((bits >> 32n) === 65535n) {
    return [24n, 16n, 8n, 0n].map(shift => Number((bits >> shift) & 255n)).join(".");
  }
  const words = bits.toString(16).padStart(32, "0").match(/.{4}/g);
  return new URL("http://[" + words.join(":") + "]").hostname.slice(1, -1);
}

function own(resource, lease, close) {
  const stop = () => close(resource);
  lease.signal.addEventListener("abort", stop, { once: true });
  resource.once("close", () => {
    lease.signal.removeEventListener("abort", stop);
    lease.release();
  });
  resource.on("error", stop);
  return stop;
}

function writer(socket) {
  return {
    write(data) {
      return new Promise((resolve, reject) =>
        socket.write(data, error => error ? reject(error) : resolve()));
    },
    done() { socket.end(); },
    close() { if (!socket.writableEnded) socket.destroy(); },
  };
}

function readStream(socket, downstream) {
  // One outstanding RPC per connection. Node retains the remaining bytes up to
  // the readable high-water mark while the receiving grain is busy.
  const controller = new AbortController();
  socket.once("close", () => { controller.abort(); downstream.close?.(); });
  (async () => {
    for await (const data of socket) {
      controller.signal.throwIfAborted();
      await socketRpc(downstream.write(data), controller.signal);
    }
    if (!controller.signal.aborted) await socketRpc(downstream.done(), controller.signal);
  })().catch(() => socket.destroy());
}

export async function connectTcp(grant, host, port, encrypted, downstream) {
  const lease = await grant.acquire();
  let socket;
  try {
    lease.signal.throwIfAborted();
    const options = { host, port, allowHalfOpen: true };
    if (encrypted && !net.isIP(host)) options.servername = host;
    socket = encrypted ? tls.connect(options) : net.connect(options);
    own(socket, lease, s => s.destroy());
    await once(socket, encrypted ? "secureConnect" : "connect", { signal: lease.signal });
    lease.signal.throwIfAborted();
    readStream(socket, downstream);
    return { upstream: writer(socket) };
  } catch (error) {
    socket?.destroy();
    lease.release();
    downstream.close?.();
    throw error;
  }
}

export async function listenTcp(grant, portNum, port) {
  const lease = await grant.acquire();
  let server;
  try {
    lease.signal.throwIfAborted();
    server = net.createServer({ allowHalfOpen: true, pauseOnConnect: true }, async socket => {
      socket.on("error", () => socket.destroy());
      let accepted;
      try {
        accepted = await grant.acquire();
        accepted.signal.throwIfAborted();
        if (socket.destroyed) throw unavailable();
        own(socket, accepted, s => s.destroy());
        // Supply the writer before waiting for the application's connect reply.
        const disconnected = new AbortController();
        socket.once("close", () => disconnected.abort());
        const alive = AbortSignal.any([accepted.signal, disconnected.signal]);
        const connected = await socketRpc(port.connect(writer(socket)), alive,
            late => late.upstream.close());
        if (socket.destroyed) { connected.upstream.close?.(); return; }
        readStream(socket, connected.upstream);
      } catch (_) {
        socket.destroy();
        accepted?.release();
      }
    });
    const close = own(server, lease, s => s.close());
    server.once("close", () => port.close?.());
    const ready = once(server, "listening", { signal: lease.signal });
    server.listen(portNum);
    await ready;
    return { handle: { close } };
  } catch (error) {
    server?.close();
    lease.release();
    throw error;
  }
}

function sendDatagram(socket, message, peer) {
  return new Promise((resolve, reject) => socket.send(message, peer.port, peer.address,
      err => err ? reject(err) : resolve()));
}

function peerKey(peer) {
  const [address, zone] = peer.address.split("%");
  if (net.isIPv6(address)) {
    return new URL("http://[" + address + "]").hostname + (zone || "") + "/" + peer.port;
  }
  return address + "/" + peer.port;
}

function receive(grant, socket, receiver, signal, peers) {
  if (!receiver) return;
  let pending = 0;
  socket.on("message", (data, peer) => {
    if (signal.aborted || pending >= 32) return;
    const key = peerKey(peer);
    if (peers && !(peers.get(key) > Date.now())) return;
    if (peers) peers.set(key, Date.now() + idleMs);
    let replyUntil = Date.now() + idleMs;
    const reply = {
      async send(message, target) {
        if (signal.aborted || Date.now() >= replyUntil) throw unavailable();
        if (target && !grant.sameCapability(receiver, target)) {
          return sendUdp(grant, peer.address, peer.port, message, target, signal, replyUntil);
        }
        await interrupted(sendDatagram(socket, message, peer), signal);
        if (signal.aborted || Date.now() >= replyUntil) throw unavailable();
        replyUntil = Date.now() + idleMs;
        if (peers) peers.set(key, replyUntil);
      },
    };
    ++pending;
    Promise.resolve().then(() => {
      signal.throwIfAborted();
      return socketRpc(receiver.send(data, reply), signal);
    }).catch(() => {}).finally(() => --pending);
  });
}

function datagramSocket(lease, family) {
  const socket = dgram.createSocket(family === 6 ? "udp6" : "udp4");
  const controller = new AbortController();
  setMaxListeners(0, controller.signal);
  const close = () => {
    if (controller.signal.aborted) return;
    controller.abort();
    socket.close();
  };
  own(socket, lease, close);
  socket.once("close", () => controller.abort());
  return { socket, close, signal: controller.signal };
}

export async function listenUdp(grant, portNum, receiver) {
  const lease = await grant.acquire();
  let binding;
  try {
    lease.signal.throwIfAborted();
    binding = datagramSocket(lease, 4);
    const { socket, signal, close } = binding;
    socket.once("close", () => receiver.close?.());
    receive(grant, socket, receiver, signal);
    const ready = once(socket, "listening", { signal });
    socket.bind(portNum);
    await ready;
    return { handle: { close } };
  } catch (error) {
    binding?.close();
    lease.release();
    throw error;
  }
}

export async function sendUdp(grant, host, port, message, target, source, until = Infinity) {
  const lease = await grant.acquire();
  const signal = source ? AbortSignal.any([lease.signal, source]) : lease.signal;
  let transferred = false;
  let binding;
  try {
    signal.throwIfAborted();
    const family = net.isIP(host);
    const peer = family ? { address: host, family } : await interrupted(lookup(host), signal);
    signal.throwIfAborted();
    peer.port = port;
    // node-capnp creates distinct JS wrappers for repeated occurrences of one
    // RPC capability. Compare their underlying references, including clones.
    binding = grant.bindingFor(peer.family, target);
    if (!binding) {
      binding = datagramSocket(lease, peer.family);
      transferred = true;
      Object.assign(binding, { family: peer.family, target, peers: new Map(), pending: 0 });
      grant.bindings.add(binding);
      grant.lastBinding = binding;
      const timer = setInterval(() => {
        const now = Date.now();
        for (const [key, until] of binding.peers) if (until <= now) binding.peers.delete(key);
        if (!binding.peers.size) binding.close();
      }, idleMs);
      timer.unref();
      binding.socket.once("close", () => {
        clearInterval(timer);
        grant.bindings.delete(binding);
        if (grant.lastBinding === binding) grant.lastBinding = null;
        target?.close?.();
      });
      receive(grant, binding.socket, target, binding.signal, binding.peers);
    }
    const sending = source ? AbortSignal.any([source, binding.signal]) : binding.signal;
    ++binding.pending;
    try {
      sending.throwIfAborted();
      if (Date.now() >= until) throw unavailable();
      await interrupted(sendDatagram(binding.socket, message, peer), sending);
      sending.throwIfAborted();
      if (Date.now() >= until) throw unavailable();
      binding.peers.set(peerKey(peer), Date.now() + idleMs);
    } finally {
      if (--binding.pending === 0 && !binding.peers.size) binding.close();
    }
  } finally {
    if (!transferred) {
      lease.release();
      if (binding?.target !== target) target?.close?.();
    }
  }
}
