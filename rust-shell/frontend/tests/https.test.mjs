import assert from 'node:assert/strict';
import { test } from 'node:test';
import { cp, mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { execFileSync } from 'node:child_process';
import { createHash, X509Certificate } from 'node:crypto';
import { createServer, get } from 'node:https';
import { request } from 'node:http';
import { createConnection } from 'node:net';
import { once } from 'node:events';
import { chromium } from '@playwright/test';
import { shellBinary, start, stop } from './harness.mjs';

// Exercises the installed transport arrangement (HTTPS -> private Unix HTTP ->
// Axum, including WSS). The actual Sandstorm TLS manager is checked on deployment.
test('HTTPS origin and WSS through a private Unix socket', { timeout: 60000 }, async () => {
  const directory = await mkdtemp(join(tmpdir(), 'rust-shell-https-'));
  const socketPath = join(directory, 'http.sock');
  let proxy, browser, rust;
  let blockRpc = false;
  let upgradeCount = 0;
  let releaseHandshake;
  const handshakeGate = new Promise(resolve => { releaseHandshake = resolve; });
  const connections = new Set();
  try {
    execFileSync('openssl', ['req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
      '-subj', '/CN=localhost', '-addext', 'subjectAltName=DNS:localhost,IP:127.0.0.1',
      '-keyout', join(directory, 'key.pem'), '-out', join(directory, 'cert.pem')], { stdio: 'ignore' });
    const cert = await readFile(join(directory, 'cert.pem'));
    proxy = createServer({ cert, key: await readFile(join(directory, 'key.pem')) }, (req, res) => {
      const upstream = request({ socketPath, method: req.method, path: req.url, headers: req.headers }, (response) => {
        res.writeHead(response.statusCode, response.headers); response.pipe(res);
      });
      upstream.on('error', () => { res.writeHead(502); res.end(); });
      req.pipe(upstream);
    });
    proxy.on('connection', (socket) => { connections.add(socket); socket.on('close', () => connections.delete(socket)); });
    proxy.on('upgrade', async (req, downstream, head) => {
      if (++upgradeCount === 1) await handshakeGate;
      if (blockRpc) { downstream.destroy(); return; }
      const upstream = createConnection(socketPath, () => {
        upstream.write(`${req.method} ${req.url} HTTP/${req.httpVersion}\r\n`);
        for (let i = 0; i < req.rawHeaders.length; i += 2) upstream.write(`${req.rawHeaders[i]}: ${req.rawHeaders[i + 1]}\r\n`);
        upstream.write('\r\n'); upstream.write(head);
        downstream.pipe(upstream); upstream.pipe(downstream);
      });
      upstream.on('error', () => downstream.destroy());
      downstream.on('error', () => upstream.destroy());
      downstream.on('close', () => upstream.destroy());
    });
    proxy.listen(0, '127.0.0.1'); await once(proxy, 'listening');
    const origin = `https://localhost:${proxy.address().port}`;
    const startShell = async assets => (await start(shellBinary, [], {
      ...(assets ? {RUST_SHELL_ASSETS:assets} : {}),
      RUST_SHELL_SOCKET: socketPath, RUST_SHELL_ORIGIN: origin,
      RUST_SHELL_MAIN_URL: 'https://main.example.test', RUST_SHELL_FIXTURE_SOCKET: '',
    }, /Rust shell: (https:\/\/\S+)/)).child;
    rust = await startShell();
    assert.equal((await stat(socketPath)).mode & 0o777, 0o600);
    // Verify TLS with an explicit test CA; do not disable certificate validation.
    const status = await new Promise((resolve, reject) => {
      get(`${origin}/healthz`, { ca: cert }, (response) => { response.resume(); resolve(response.statusCode); }).on('error', reject);
    });
    assert.equal(status, 200);
    const spki = new X509Certificate(cert).publicKey.export({ type: 'spki', format: 'der' });
    const pin = createHash('sha256').update(spki).digest('base64');
    browser = await chromium.launch({ executablePath: process.env.CHROMIUM || '/usr/bin/chromium',
      headless: true, args: [`--ignore-certificate-errors-spki-list=${pin}`] });
    const page = await browser.newPage();
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    let websocket;
    page.on('websocket', (ws) => { websocket = ws.url(); });
    await page.clock.install();
    const handshake = once(proxy, 'upgrade');
    await page.goto(origin);
    await handshake;
    // A slow HTTPS upgrade must survive the entire snapshot deadline.
    await page.clock.fastForward(15000);
    releaseHandshake();
    await page.getByRole('status').filter({ hasText: /^ready$/ }).waitFor();
    assert.equal(upgradeCount, 1, 'the workspace should use the original handshake');
    assert.equal(websocket, origin.replace('https:', 'wss:') + '/rpc');
    await page.getByRole('button', { name: 'Add test notification' }).click();
    await page.getByRole('heading', { name: 'Test notification 2' }).waitFor();
    const rejected = await page.evaluate(() => new Promise((resolve) => {
      const ws = new WebSocket(location.origin.replace('https:', 'wss:').replace('localhost', '127.0.0.1') + '/rpc');
      ws.onopen = () => { ws.close(); resolve(false); }; ws.onerror = () => resolve(true);
    }));
    assert.equal(rejected, true, 'wrong Host must be rejected even over TLS');
    const wrongHost = await page.request.get(`${origin}/auth/start`, { headers: {Host:'foreign.example'}, ignoreHTTPSErrors:true });
    assert.equal(wrongHost.status(),403,'ordinary auth endpoints reject a foreign Host too');
    const redirect = await page.request.get(`${origin}/main-shell`, { maxRedirects: 0, ignoreHTTPSErrors: true });
    assert.equal(redirect.headers().location, 'https://main.example.test');
    const build = await page.locator('meta[name="sandstorm-ui-build"]').getAttribute('content');
    assert.match(build, /^[a-f0-9]{64}$/);
    assert.equal(await page.evaluate(() => performance.getEntriesByName(location.origin + '/auth/session').length), 0);
    assert.equal(await page.evaluate(() => performance.getEntriesByName(location.origin + '/api/shell-configuration').length), 0);
    const reload = page.getByRole('button', {name:'Reload page',exact:true});
    const restart = async (assets, whileOffline) => {
      await stop(rust);
      await whileOffline?.();
      await rm(socketPath, {force:true});
      rust = await startShell(assets);
    };
    await page.evaluate(() => { window.originalShellDocument = true; });
    const originalNotice = await page.getByRole('heading', {name:'Test notification 2'}).elementHandle();
    await restart(undefined, async () => {
      await page.getByRole('status').filter({hasText:'Reconnecting to Sandstorm…'}).waitFor();
      assert.equal(await originalNotice.isVisible(), true);
      assert.equal(await page.locator('main').evaluate(el => el.inert), true);
    });
    // The fixture counter resets in the replacement process. A new snapshot
    // proves this document completed the reconnect to the same bundle.
    await page.getByRole('heading', {name:'Test notification 2'}).waitFor({state:'detached'});
    await page.getByRole('status').filter({hasText:/^ready$/}).waitFor();
    assert.equal(await reload.count(), 0);
    assert.equal(await page.evaluate(() => window.originalShellDocument), true);

    const assets = join(directory, 'updated-dist');
    await cp(new URL('../dist/', import.meta.url), assets, {recursive:true});
    const next = createHash('sha256').update(build + '-fixture-update').digest('hex');
    const index = await readFile(join(assets,'index.html'), 'utf8');
    await writeFile(join(assets,'index.html'), index.replace(build,next));
    await writeFile(join(assets,'shell-build-id.txt'), next);
    blockRpc = true;
    await restart(assets);
    await page.getByRole('status').filter({hasText:'Reconnecting to Sandstorm…'}).waitFor();
    blockRpc = false;
    await reload.waitFor();
    const notice = page.locator('.update-notice');
    const geometry = await notice.evaluate(el => {
      const style = getComputedStyle(el);
      const main = document.querySelector('main');
      const before = main.getBoundingClientRect().toJSON();
      const width = el.getBoundingClientRect().width;
      el.style.display = 'none';
      const after = main.getBoundingClientRect().toJSON();
      el.style.removeProperty('display');
      return {position:style.position, duration:style.animationDuration, compact:width < innerWidth, before, after};
    });
    assert.equal(geometry.position,'fixed');
    assert.equal(geometry.duration,'0.1s');
    assert.ok(geometry.compact);
    assert.deepEqual(geometry.after,geometry.before);
    await page.emulateMedia({reducedMotion:'reduce'});
    assert.equal(await notice.evaluate(el => getComputedStyle(el).animationName), 'none');
    assert.equal(await page.evaluate(() => window.originalShellDocument), true);
    await Promise.all([page.waitForEvent('domcontentloaded'), reload.click()]);
    await page.getByRole('status').filter({hasText:/^ready$/}).waitFor();
    assert.equal(await page.locator('meta[name="sandstorm-ui-build"]').getAttribute('content'), next);
    assert.equal(await reload.count(), 0);
    assert.deepEqual(errors, []);
  } finally {
    await browser?.close();
    await stop(rust);
    for (const socket of connections) socket.destroy();
    if (proxy) await new Promise((resolve) => proxy.close(resolve));
    await rm(directory, { recursive: true, force: true });
  }
});
