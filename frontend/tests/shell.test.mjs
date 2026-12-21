import assert from 'node:assert/strict';
import { test } from 'node:test';
import { chromium, expect } from '@playwright/test';
import { shellBinary, start, stop, serveProbe } from './harness.mjs';

test('browser ↔ Rust RPC, subscription lifecycle, isolation and admission', { timeout: 60000 }, async () => {
  let browser, server;
  try {
    const running = await start(shellBinary, [], {
      RUST_SHELL_ADDR: '127.0.0.1:0', RUST_SHELL_FIXTURE_SOCKET: '',
    }, /Rust shell: (http:\/\/\S+)/);
    server = running.child;
    const origin = running.match[1];
    assert.match(await (await fetch(`${origin}/healthz`)).text(), /fixture spike/);
    browser = await chromium.launch({ executablePath: process.env.CHROMIUM || '/usr/bin/chromium', headless: true });
    const page = await browser.newPage();
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    await page.goto(origin);
    await expect(page).toHaveURL(origin + '/grain');
    await expect(page.locator('header').getByRole('heading', {name:'Grains',exact:true})).toBeVisible();
    await page.goto(origin + '/grains?test=1#list');
    await expect(page).toHaveURL(origin + '/grain?test=1#list');
    await page.reload();
    await expect(page).toHaveTitle(/^Grains ·/);
    await page.goto(origin + '/notifications');
    await page.getByRole('status').filter({ hasText: /^ready$/ }).waitFor();
    await expect(page.locator('header').getByRole('heading', {name:'Notifications',exact:true})).toBeVisible();
    await expect(page.locator('main').getByRole('heading', {name:'Notifications',exact:true})).toHaveCount(0);
    const table = page.getByRole('table', {name:'Notifications'});
    await expect(table.getByRole('columnheader')).toHaveText(['','Notification','Received','']);
    await expect(table.locator('tbody tr')).toHaveCount(1);
    await page.screenshot({path:'/tmp/sandstorm-rust-ui-desktop.png',fullPage:true});
    const unstyled = await page.evaluate(() => {
      const section = document.createElement('section');
      const button = document.createElement('button');
      button.textContent = 'Unrelated control'; section.append(button); document.body.append(section);
      const result = {sectionBorder:getComputedStyle(section).borderTopWidth,buttonHeight:button.getBoundingClientRect().height};
      section.remove(); return result;
    });
    assert.equal(unstyled.sectionBorder,'0px');
    assert.ok(unstyled.buttonHeight < 44, 'Shared button styles must not reach unrelated native buttons');
    await page.getByRole('button', { name: 'Add test notification' }).click();
    await page.getByRole('heading', { name: 'Test notification 2' }).waitFor();
    const dismiss = page.getByRole('button', {name:'Dismiss', exact:true});
    await expect(dismiss).toBeDisabled();
    await table.getByRole('checkbox', {name:'Select Test notification 2'}).check();
    await expect(page.getByText('1 / 2 selected')).toBeVisible();
    await dismiss.click();
    await page.getByRole('heading', { name: 'Test notification 2' }).waitFor({ state: 'detached' });
    await expect(page.getByText('0 / 1 selected')).toBeVisible();
    await table.getByRole('checkbox', {name:'Select all shown notifications'}).check();
    await dismiss.click();
    await page.getByText('You have no notifications.').waitFor();
    const second = await browser.newPage();
    await second.goto(origin + '/notifications');
    await second.getByRole('heading', { name: 'Welcome to the Rust shell' }).waitFor();
    await second.close();
    await page.reload();
    await page.getByRole('heading', { name: 'Welcome to the Rust shell' }).waitFor();

    await serveProbe(page, './rpc-probe.ts', 'rpc-probe.js');
    const result = await page.evaluate(async () => (await import('/rpc-probe.js')).probe());
    assert.deepEqual(result, { fixtureDisabled: true, parallelAccepted: true, oldCancelSafe: true, cancelled: true, entries: 51 });

    // A browser on another port is a different origin, even on the same host.
    const foreign = await browser.newPage();
    await foreign.route('http://127.0.0.1:45678/**', (route) => route.fulfill({ contentType: 'text/html', body: '<p>Foreign origin</p>' }));
    await foreign.goto('http://127.0.0.1:45678/');
    const rejected = await foreign.evaluate((url) => new Promise((resolve) => {
      const ws = new WebSocket(url.replace('http', 'ws') + '/rpc');
      ws.onopen = () => { ws.close(); resolve(false); }; ws.onerror = () => resolve(true);
    }), origin);
    assert.equal(rejected, true);
    await foreign.close();

    for (const payload of ['text', new Array(8).fill(255), new Array(256 * 1024 + 1).fill(0)]) {
      const closed = await page.evaluate((payload) => new Promise((resolve) => {
        const ws = new WebSocket(location.origin.replace('http', 'ws') + '/rpc');
        ws.onopen = () => ws.send(typeof payload === 'string' ? payload : new Uint8Array(payload));
        ws.onclose = () => resolve(true);
        setTimeout(() => { ws.close(); resolve(false); }, 3000);
      }), payload);
      assert.equal(closed, true);
    }
    await page.setViewportSize({ width: 390, height: 844 });
    await expect(page.locator('#shell-sidebar')).toHaveCount(0);
    await expect(page.getByRole('button',{name:'Open tabs (0)'})).toBeVisible();
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
    await page.screenshot({path:'/tmp/sandstorm-rust-ui-mobile.png',fullPage:true});
    assert.ok((await table.boundingBox()).y < 200, 'Mobile content starts below the compact navigation');
    const account = page.getByRole('button', {name:'Account: Fixture mode',exact:true});
    await account.click();
    await expect(page.getByRole('link', {name:'Account',exact:true})).toBeFocused();
    await page.keyboard.press('Escape');
    await expect(page.getByRole('link', {name:'Account',exact:true})).toHaveCount(0);
    await expect(account).toBeFocused();

    assert.deepEqual(errors, []);
  } finally {
    await browser?.close();
    await stop(server);
  }
});

test('a long-lived RPC connection reclaims completed calls and capabilities', {timeout:150000}, async () => {
  let browser, server;
  try {
    const running = await start(shellBinary, [], {
      RUST_SHELL_ADDR:'127.0.0.1:0',RUST_SHELL_FIXTURE_SOCKET:'',
    }, /Rust shell: (http:\/\/\S+)/);
    server = running.child;
    browser = await chromium.launch({executablePath:process.env.CHROMIUM || '/usr/bin/chromium',headless:true});
    const page = await browser.newPage();
    await page.goto(running.match[1]);
    await serveProbe(page, './rpc-probe.ts', 'rpc-probe.js');
    const result = await page.evaluate(async () => (await import('/rpc-probe.js')).churn());
    assert.equal(result.connected, true);
    assert.ok(result.callbacks > 0);
  } finally {
    await browser?.close();
    await stop(server);
  }
});

test('setup and administration load independently of the grain workspace', async t => {
  const {child, match} = await start(shellBinary, [], {
    RUST_SHELL_ADDR:'127.0.0.1:0', RUST_SHELL_FIXTURE_SOCKET:'',
  }, /Rust shell: (http:\/\/\S+)/);
  t.after(() => stop(child));
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM || '/usr/bin/chromium'});
  t.after(() => browser.close());
  const page = await browser.newPage();
  const scripts = [];
  page.on('request', request => {
    const path = new URL(request.url()).pathname;
    if (path.endsWith('.js')) scripts.push(path.split('/').pop());
  });
  await page.goto(match[1] + '/setup/token/' + '1'.repeat(40));
  await expect(page.getByRole('button', {name:'Begin setup'})).toBeVisible();
  assert.ok(scripts.some(name => name.startsWith('setup-')));
  assert.ok(!scripts.some(name => /^(shell|SharedGrain|Admin)-/.test(name)));

  scripts.length = 0;
  await page.goto(match[1] + '/grains');
  await expect(page.getByRole('heading', {name:'Grains', exact:true}).first()).toBeVisible();
  assert.ok(!scripts.some(name => /^(setup|Admin|Users|InviteUsers|Account|Install|GrainLog)-/.test(name)));
  await page.goto(match[1] + '/admin');
  await expect(page.getByText('Administrator access is required.')).toBeVisible();
  assert.ok(scripts.some(name => name.startsWith('Admin-')));
});
