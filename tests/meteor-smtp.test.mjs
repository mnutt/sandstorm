import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import tls from "node:tls";
import { createServer } from "node:net";
import { smtpConfigFromMailUrl, smtpDelivery, smtpSettings, smtpTransportOptions } from "../shell/imports/server/smtp-pool.mjs";

const nodemailer = createRequire(new URL("../shell/package.json", import.meta.url))("nodemailer");

test("URL mode survives custom ports and upgrades of matching legacy SMTP settings", () => {
  const url = "smtps://me:p%40ss@mail.example:2465";
  const legacy = {hostname:"mail.example", port:2465, auth:{user:"me",pass:"p@ss"}};
  assert.deepEqual(smtpConfigFromMailUrl(url), {...legacy, secure:true});
  assert.equal(smtpSettings(legacy, url).secure, true);
  assert.equal(smtpSettings({...legacy, secure:false}, url).secure, false);
  assert.equal(smtpSettings({...legacy, auth:{user:"me",pass:"new"}}, url).secure, undefined);
  assert.equal(smtpSettings({...legacy, port:25}, url).secure, undefined);
  assert.equal(smtpSettings({hostname:"localhost",port:"25"}, url).hostname, "mail.example");
  assert.equal(smtpTransportOptions(smtpConfigFromMailUrl("smtp://localhost:465")).secure, false);
  assert.equal(smtpTransportOptions({hostname:"localhost",port:"465"}).secure, true);
  assert.equal(smtpConfigFromMailUrl("https://mail.example"), undefined);
  assert.equal(smtpConfigFromMailUrl("smtp://mail.example:0"), undefined);
  assert.equal(smtpSettings({hostname:"",caPem:"fixture"}, url).caPem, "fixture");
  assert.equal(smtpSettings({hostname:"localhost",port:25}, "invalid"), undefined);
  assert.equal(smtpConfigFromMailUrl("smtp://%FF:password@mail.example"), undefined);
});

test("concurrent lookup, retirement, removal and one-shot cleanup", async () => {
  const reads = [], made = [], sent = [], closed = [];
  const transport = smtpDelivery(() => new Promise(resolve => reads.push(resolve)), config => {
    made.push(config);
    return {
      sendMail: async mail => { sent.push([config, mail]); },
      close: () => closed.push(config),
    };
  });
  const nextRead = async () => {
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(reads.length, 1);
    return reads.shift();
  };
  const a = transport.send("a"), b = transport.send("b");
  const old = await nextRead();
  transport.invalidate();
  const c = transport.send("c");
  (await nextRead())("new");
  await c;
  old("stale");
  await Promise.all([a, b]);
  assert.deepEqual(made, ["new"]);
  assert.deepEqual(sent.map(s => s[0]), ["new","new","new"]);

  let release;
  const entered = Promise.withResolvers();
  const wait = transport.send("held", undefined, () => {
    entered.resolve();
    return new Promise(resolve => { release = resolve; });
  });
  await entered.promise;
  transport.invalidate();
  assert.deepEqual(closed, ["new"]);
  release();
  await assert.rejects(wait, /changed/);
  const noPool = transport.send("removed");
  (await nextRead())(undefined);
  await assert.rejects(noPool, /misconfigured/);
  await transport.send("test", "override");
  await assert.rejects(transport.send("rejected", "override", () => { throw Error("denied"); }), /denied/);
  assert.deepEqual(closed, ["new", "override", "override"]);
  assert.deepEqual(sent.at(-1), ["override", "test"]);
});

test("implicit TLS on a custom port verifies the CA and relay hostname", async t => {
  const dir = await mkdtemp(join(tmpdir(),"smtp-relay-test-"));
  t.after(() => rm(dir, {recursive:true,force:true}));
  async function certificate(name, san) {
    const key = join(dir, name + ".key"), cert = join(dir, name + ".pem");
    execFileSync("openssl", ["req","-newkey","rsa:2048","-nodes","-x509","-days","1",
      "-subj","/CN=" + name,"-addext","subjectAltName=" + san,"-keyout",key,"-out",cert], {stdio:"ignore"});
    return {key:await readFile(key),cert:await readFile(cert,"utf8")};
  }
  const trusted = await certificate("loopback","IP:127.0.0.1");
  const other = await certificate("other","DNS:other.example.test");
  let deliveries = 0;
  const server = tls.createServer(trusted, socket => {
    socket.on("error", () => {});
    socket.write("220 localhost SMTP\r\n");
    let buffer = "", data = false;
    socket.on("data", chunk => {
      buffer += chunk.toString();
      let end;
      while ((end = buffer.indexOf("\r\n")) !== -1) {
        const line = buffer.slice(0,end);
        buffer = buffer.slice(end+2);
        if (data) {
          if (line !== ".") continue;
          data = false; deliveries++;
        } else if (line === "DATA") {
          data = true; socket.write("354 Go ahead\r\n"); continue;
        } else if (line === "QUIT") {
          socket.end("221 Bye\r\n"); return;
        }
        socket.write("250 OK\r\n");
      }
    });
  });
  server.listen(0,"127.0.0.1");
  await once(server,"listening");
  t.after(() => new Promise(resolve => server.close(resolve)));
  const delivery = smtpDelivery(async () => undefined, config => nodemailer.createTransport(smtpTransportOptions(config)));
  const config = smtpConfigFromMailUrl("smtps://127.0.0.1:" + server.address().port);
  const mail = {from:"alice@example.test",to:"bob@example.test",subject:"test",text:"fixture"};
  await assert.rejects(delivery.send(mail,config), /certificate/i);
  await delivery.send(mail,{...config,caPem:trusted.cert});
  server.setSecureContext(other);
  await assert.rejects(delivery.send(mail,{...config,caPem:other.cert}), /alternative|altnames/i);
  assert.equal(deliveries,1);
});

test("authenticated and privately trusted relays require STARTTLS before delivery", async t => {
  const commands = [];
  const relay = createServer(socket => {
    socket.write("220 relay SMTP\r\n");
    let buffer = "", data = false;
    socket.on("data", chunk => {
      buffer += chunk.toString();
      let end;
      while ((end = buffer.indexOf("\r\n")) !== -1) {
        const line = buffer.slice(0,end);
        buffer = buffer.slice(end+2);
        if (data) {
          if (line === ".") { data = false; socket.write("250 OK\r\n"); }
          continue;
        }
        const command = line.split(" ")[0];
        commands.push(command);
        if (command === "EHLO") socket.write("250-localhost\r\n250 AUTH PLAIN\r\n");
        else if (command === "STARTTLS") socket.write("502 No TLS\r\n");
        else if (command === "DATA") { data = true; socket.write("354 Go ahead\r\n"); }
        else if (command === "QUIT") socket.end("221 Bye\r\n");
        else socket.write("250 OK\r\n");
      }
    });
  });
  relay.listen(0,"127.0.0.1"); await once(relay,"listening");
  t.after(() => new Promise(resolve => relay.close(resolve)));
  const config = {hostname:"127.0.0.1",port:relay.address().port,secure:false};
  const delivery = smtpDelivery(async () => undefined, config => nodemailer.createTransport(smtpTransportOptions(config)));
  const mail = {from:"alice@example.test",to:"bob@example.test",subject:"test",text:"fixture"};
  for (const extra of [{auth:{user:"alice",pass:"password"}},{caPem:tls.rootCertificates[0]}]) {
    commands.length = 0;
    await assert.rejects(delivery.send(mail,{...config,...extra}), /STARTTLS|502/i);
    assert.deepEqual(commands,["EHLO","STARTTLS"]);
  }
  commands.length = 0;
  await delivery.send(mail,config);
  assert.ok(commands.includes("DATA"));
});

test("pool caching starts only after the settings observer is ready", async () => {
  const closed = [], sent = [];
  let observed = false, relay = "first";
  const delivery = smtpDelivery(async () => relay, config => ({
    close: () => closed.push(config), sendMail: async () => sent.push(config),
  }), () => observed);
  await delivery.send({});
  relay = "second";
  await delivery.send({});
  observed = true;
  await delivery.send({});
  await delivery.send({});
  assert.deepEqual(sent, ["first", "second", "second", "second"]);
  assert.deepEqual(closed, ["first", "second"]);
});

test("startup invalidation prevents disposable sends during lookup and admission", async () => {
  const sent = [], closed = [];
  let admissions = 0, finishRead;
  const delivery = smtpDelivery(() => new Promise(resolve => { finishRead = resolve; }), config => ({
    sendMail: async () => sent.push(config), close: () => closed.push(config),
  }), () => false);

  const lookup = delivery.send({}, undefined, () => { admissions++; });
  delivery.invalidate();
  finishRead("retired");
  await assert.rejects(lookup, /configuration changed/);
  assert.equal(admissions, 0);

  const admit = () => { admissions++; delivery.invalidate(); };
  const pending = delivery.send({}, undefined, admit);
  finishRead("current");
  await assert.rejects(pending, /configuration changed/);
  assert.equal(admissions, 1);
  assert.deepEqual(closed, ["current"]);
  assert.deepEqual(sent, []);

  await delivery.send({}, "override", admit);
  assert.deepEqual(sent, ["override"]);
  assert.deepEqual(closed, ["current", "override"]);
});
