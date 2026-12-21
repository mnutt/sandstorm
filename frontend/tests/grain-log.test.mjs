import assert from 'node:assert/strict';
import {test} from 'node:test';
import {chromium, expect} from '@playwright/test';
import {shellBinary, start, stop} from './harness.mjs';

test('grain debug log streams safe text, follows the tail and cancels obsolete requests', {timeout:60000}, async t => {
  const fixture = await start(shellBinary, [], {
    RUST_SHELL_ADDR:'127.0.0.1:0', RUST_SHELL_FIXTURE_SOCKET:'',
  }, /Rust shell: (http:\/\/\S+)/);
  t.after(() => stop(fixture.child));
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM || '/usr/bin/chromium'});
  t.after(() => browser.close());
  const page = await browser.newPage();
  await page.addInitScript(() => {
    const fetchOriginal = window.fetch.bind(window);
    window.streams = [];
    window.WebSocket = class extends WebSocket {
      constructor(...args) {
        super(...args);
        if (new URL(this.url).pathname === '/rpc') window.shellSocket = this;
      }
    };
    window.fetch = (url, options) => {
      if (typeof url !== 'string' || !url.startsWith('/api/grains/')) return fetchOriginal(url, options);
      const response = new ReadableStream({
        start(controller) {
          window.streams.push({url, method:options.method ?? 'GET', signal:options.signal, controller});
          options.signal.addEventListener('abort', () => controller.error(new DOMException('Aborted','AbortError')));
        },
      });
      return Promise.resolve(new Response(response, {status:window.logStatus ?? 200, headers:{
        'Content-Type':'text/plain; charset=utf-8',
        ...(url.endsWith('/first/log') && {'Sandstorm-Grain-Title':encodeURIComponent('Notes 📝')}),
      }}));
    };
  });
  const navigate = path => page.evaluate(path => {
    history.pushState(null,'',path);
    dispatchEvent(new PopStateEvent('popstate'));
  },path);
  const pane = page.getByRole('region',{name:'Grain debug log'});
  const append = text => page.evaluate(text => {
    window.streams.at(-1).controller.enqueue(new TextEncoder().encode(text));
  },text);
  const bottomGap = () => pane.evaluate(el => el.scrollHeight - el.scrollTop - el.clientHeight);

  await page.goto(fixture.match[1] + '/notifications');
  await expect(page.getByRole('status').filter({hasText:/^ready$/})).toBeVisible();
  await navigate('/grainlog/first');
  await expect(pane).toBeVisible();
  await expect(page.getByRole('heading',{name:'Debug log for Notes 📝'})).toBeVisible();
  await expect(page).toHaveTitle(/^Notes 📝 · Grain debug log/);
  assert.deepEqual(await page.evaluate(() => window.streams.map(s => [s.method,s.url])), [['GET','/api/grains/first/log']]);

  await append('<img src=x onerror=alert(1)>\n');
  await page.evaluate(() => window.streams[0].controller.enqueue(Uint8Array.of(0xf0,0x9f)));
  await expect(pane).toContainText('<img src=x onerror=alert(1)>');
  await page.evaluate(() => window.streams[0].controller.enqueue(Uint8Array.of(0x98,0x80)));
  await expect(pane).toContainText('😀');
  assert.equal(await pane.locator('img').count(),0);
  assert.ok(!(await pane.textContent()).includes('�'));

  await append('\x1b');
  await append('[38;');
  await append('5;42mcolored');
  await append('\x1b[0');
  await append('m / \u009b38:2:10:20:30mRGB\u009b0m\n');
  await expect(pane).toContainText('colored / RGB');
  assert.equal(await pane.textContent(), '<img src=x onerror=alert(1)>\n😀colored / RGB\n');
  const nodesBeforeBurst = await pane.evaluate(el => {
    window.firstLogNode = el.firstChild;
    const chunk = new TextEncoder().encode('x');
    for (let i = 0; i < 200; i++) window.streams[0].controller.enqueue(chunk);
    return el.childNodes.length;
  });
  await expect.poll(() => pane.evaluate(el => el.lastChild.textContent.endsWith('x'.repeat(200)))).toBe(true);
  assert.equal(await pane.evaluate(el => el.childNodes.length), nodesBeforeBurst + 1, 'a burst appends one text node');
  await append('log line\n'.repeat(150));
  await expect.poll(() => pane.evaluate(el => el.scrollTop)).toBeGreaterThan(100);
  await expect.poll(bottomGap).toBeLessThanOrEqual(5);
  await pane.evaluate(el => { el.scrollTop = 0; });
  // The HTTP reader and scroll position survive an independent shell RPC reconnect.
  const reconnect = page.waitForEvent('websocket', socket => new URL(socket.url()).pathname === '/rpc');
  await page.evaluate(() => window.shellSocket.close());
  const replacement = await reconnect;
  await replacement.waitForEvent('framereceived');
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  assert.equal(await page.evaluate(() => window.streams.length), 1);
  await expect(pane).toContainText('colored / RGB');
  await append('while reading earlier lines\n');
  await expect(pane).toContainText('while reading earlier lines');
  assert.equal(await pane.evaluate(el => el.scrollTop),0);
  await pane.evaluate(el => { el.scrollTop = el.scrollHeight; });
  await append('new tail\n');
  await expect(pane).toContainText('new tail');
  await expect.poll(bottomGap).toBeLessThanOrEqual(5);
  const bulk = 'additional output\n'.repeat(22000);
  const prefix = await pane.textContent();
  await append(bulk);
  await append('still streaming');
  await expect.poll(() => pane.evaluate(el => el.lastChild.textContent.endsWith('still streaming'))).toBe(true);
  assert.equal(await pane.textContent(), (prefix + bulk + 'still streaming').slice(-256 * 1024));
  await expect(page.getByText('Earlier log output has been trimmed.')).toBeVisible();
  await expect.poll(bottomGap).toBeLessThanOrEqual(5);

  await navigate('/grainlog/second');
  await expect(page.getByRole('heading',{name:'Debug log for second'})).toBeVisible();
  await expect(pane).toBeEmpty();
  assert.ok(await page.evaluate(() => window.streams[0].signal.aborted));
  await append('second grain');
  await page.evaluate(() => window.streams.at(-1).controller.error(new Error('network interruption')));
  await expect(page.getByRole('alert')).toHaveText('Lost the connection to the grain log.');
  await expect(pane).toHaveText('second grain');
  await page.evaluate(() => {window.logStatus = 403;});
  await page.getByRole('button',{name:'Reconnect to log'}).click();
  await expect(page.getByRole('alert')).toHaveText('Only the grain owner can view this log.');
  await expect(pane).toBeEmpty();
  await page.evaluate(() => {window.logStatus = 200;});
  await page.getByRole('button',{name:'Reconnect to log'}).click();
  await expect(page.getByRole('status').filter({hasText:'Following live output.'})).toBeVisible();
  await append('finished\x1b[31');
  await page.evaluate(() => window.streams.at(-1).controller.close());
  await expect(page.getByRole('status').filter({hasText:'Log stream ended.'})).toBeVisible();
  assert.equal(await pane.textContent(), 'finished\x1b[31', 'EOF preserves an incomplete escape literally');
  await page.getByRole('button',{name:'Reconnect to log'}).click();
  await expect(page.getByRole('status').filter({hasText:'Following live output.'})).toBeVisible();
  await expect(page.getByRole('link',{name:'Grains',exact:true})).toHaveCount(0);
  await navigate('/grains');
  await expect(pane).toHaveCount(0);
  assert.ok(await page.evaluate(() => window.streams.at(-1).signal.aborted));
  await navigate('/grainlog/invalid/id');
  await expect(page.getByRole('heading',{name:'Page not found'})).toBeVisible();
  assert.equal(await page.evaluate(() => window.streams.length),5);
});
