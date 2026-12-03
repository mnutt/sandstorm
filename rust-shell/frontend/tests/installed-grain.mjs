// Use the real Meteor bridge, grain gateway and provider. Injected frames represent
// the Rust opener on the configured main-shell origin for this compatibility test.
import assert from 'node:assert/strict';
import {expect} from '@playwright/test';

async function call(page, method, ...args) {
  return page.evaluate(async ([method, args]) => {
    try { return await Meteor.callAsync(method, ...args); }
    catch (error) { throw new Error(method + ': ' + (error.reason || error.message || error)); }
  }, [method, args]);
}

async function mountFrame(page, id, url) {
  await page.evaluate(({id, url}) => {
    document.getElementById(id)?.remove();
    const frame = document.createElement('iframe');
    frame.id = id;
    frame.src = url;
    frame.style = 'position:fixed;inset:0;width:100%;height:100%;z-index:99999;background:white';
    document.body.appendChild(frame);
  }, {id, url});
  return page.frameLocator('#' + id);
}

async function popupRoute(page, variable, route) {
  const pending = page.waitForEvent('popup');
  await page.evaluate(variable => { window[variable] = window.open('/apps', '_blank'); }, variable);
  const popup = await pending;
  await popup.locator('.main-content').waitFor();
  await popup.evaluate(route => {
    Meteor.settings.public.rustShellOrigin = location.origin;
    Router.go(route);
  }, route);
  return popup;
}

async function legacyChoosers(page, frame) {
  await page.evaluate(() => {
    const frame = document.getElementById('rust-session-test');
    const sessionId = new URL(frame.src).searchParams.get('sessionid');
    window.legacyChooserListener = event => {
      if (event.source === frame.contentWindow && event.origin === new URL(frame.src).origin && event.data.powerboxRequest) {
        window.appRequest = event.data.powerboxRequest;
      }
      if (event.origin !== location.origin) return;
      if (event.source === window.powerboxPopup && event.data.type === 'rust-powerbox-ready') {
        event.source.postMessage({type:'rust-powerbox-request', nonce:'test-nonce', sessionId, request:window.appRequest}, event.origin);
      } else if (event.source === window.powerboxPopup && event.data.type === 'rust-powerbox-result') {
        frame.contentWindow.postMessage(event.data.result, new URL(frame.src).origin);
      } else if (event.source === window.sharingPopup && event.data.type === 'rust-sharing-ready') {
        event.source.postMessage({type:'rust-sharing-request', nonce:'share-test', sessionId, mode:'share',
          shareData:{pathname:'/folder', hash:'#document'}}, event.origin);
      } else if (event.source === window.sharingPopup && event.data.type === 'rust-sharing-result') {
        window.sharingResult = event.data;
      }
    };
    addEventListener('message', window.legacyChooserListener);
  });
  await frame.locator('#do-powerbox-request').click();
  await page.waitForFunction(() => !!window.appRequest);
  const chooser = await popupRoute(page, 'powerboxPopup', '/rust-shell-powerbox');
  await chooser.getByRole('button', {name:'Installed Powerbox provider'}).click();
  const provider = chooser.frameLocator('.powerbox-iframe-mount iframe');
  await provider.locator('#cap-text').fill('Rust shell capability round trip');
  await provider.locator('#do-fulfill').click();
  await expect(frame.locator('#result-text, #pb-error')).toContainText('Rust shell capability round trip', {timeout:20000});
  await chooser.close();

  const sessionId = await page.locator('#rust-session-test').evaluate(el => new URL(el.src).searchParams.get('sessionid'));
  for (const args of [['not-a-session','share',{}], [sessionId,'unknown',{}],
    [sessionId,'share',{pathname:'/%2e%2e/escape'}], [sessionId,'share',{hash:42}]]) {
    await assert.rejects(call(page, 'rustShellSharingContext', ...args));
  }
  const sharing = await popupRoute(page, 'sharingPopup', '/rust-shell-sharing');
  await sharing.locator('#shareable-link-tab-header').click();
  await sharing.locator('.new-share-token').evaluate(form => form.requestSubmit());
  await expect(sharing.locator('.topbar-popup.share .copy-me')).toContainText('/folder#document');
  await sharing.locator('button.who-has-access').click();
  await expect(sharing.locator('.topbar-popup.who-has-access')).toBeVisible();
  await page.waitForFunction(() => window.sharingResult?.opened);
  const result = await page.evaluate(() => window.sharingResult);
  assert.deepEqual(Object.keys(result).sort(), ['nonce','opened','type']);
  return sharing;
}

async function nativePowerbox(page, grain, providerGrain) {
  const action = (op, input = {}) => call(page, 'testRustNativePowerbox', op, grain, input);
  const requester = await mountFrame(page, 'native-requester', (await action('open')).url);
  try {
    await page.evaluate(() => {
      const frame = document.getElementById('native-requester');
      addEventListener('message', function request(event) {
        if (event.source === frame.contentWindow && event.origin === new URL(frame.src).origin && event.data.powerboxRequest) {
          window.nativeRequest = event.data.powerboxRequest;
          removeEventListener('message', request);
        }
      });
    });
    await requester.locator('#do-powerbox-request').click();
    await page.waitForFunction(() => !!window.nativeRequest);
    const {query, rpcId} = await page.evaluate(() => window.nativeRequest);
    const state = await action('begin', {query});
    const candidate = state.candidates.find(row => row.hostedObject && row.matchedGrain === providerGrain);
    assert.ok(candidate, 'hosted provider advertised');
    const selected = await action('select', {key:candidate.key, mode:'hosted'});
    assert.equal(selected.status, 'provider');
    await action('checkNested');
    const provider = await mountFrame(page, 'native-provider', selected.url);
    await provider.locator('#cap-text').fill('Native Powerbox capability round trip');
    await provider.locator('#do-fulfill').click();
    let result;
    await expect.poll(async () => (result = await action('poll')).status, {timeout:20000}).toBe('complete');
    await action('acknowledge', {deliveredToken:result.token});
    await page.locator('#native-requester').evaluate((el, data) => el.contentWindow.postMessage(data, new URL(el.src).origin),
      {rpcId, token:result.token, descriptor:result.descriptor});
    await action('cancel');
    await action('verifyProviderClosed');
    await page.locator('#native-provider').evaluate(el => el.remove());
    await expect(requester.locator('#result-text, #pb-error')).toContainText('Native Powerbox capability round trip');
    await action('checkBuiltins');
    await action('checkOAuth');
  } finally {
    await action('close');
  }
}

export async function verifyGrainSessions(page, grain, providerGrain) {
  const operation = async name => {
    const result = await call(page, 'testRustGrainSession', name, grain);
    assert.ok(result, name);
    return result;
  };
  const open = async (name, path = '/') => {
    const url = new URL((await operation(name)).url);
    url.searchParams.set('path', path);
    return mountFrame(page, 'rust-session-test', url.href);
  };
  const frame = await open('open', '/?restored=1#section');
  const body = frame.locator('body');
  await expect.poll(() => body.evaluate(() => location.search + location.hash)).toBe('?restored=1#section');
  await body.evaluate(() => location.replace('/'));
  await frame.locator('#do-test-system-api').waitFor();
  await operation('restart');
  const restarted = new URL(await page.locator('#rust-session-test').getAttribute('src'));
  restarted.searchParams.set('path', '/');
  await mountFrame(page, 'rust-session-test', restarted.href);
  await frame.locator('#do-test-system-api').waitFor();
  await operation('enablePowerbox');
  let sharing;
  try {
    sharing = await legacyChoosers(page, frame);
    await operation('template');
    await operation('keep');
  } finally {
    await operation('close');
  }
  await expect.poll(() => sharing.isClosed(), {timeout:15000}).toBe(true);
  await page.evaluate(() => removeEventListener('message', window.legacyChooserListener));

  await open('shared');
  await frame.locator('#do-test-system-api').waitFor();
  await operation('revoke');
  const status = await body.evaluate(() => new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open('GET', '/publicId');
    xhr.onload = () => resolve(xhr.status);
    xhr.onerror = () => reject(new Error('Could not reach the grain gateway'));
    xhr.send();
  }));
  assert.ok(status >= 400, 'revoked frame lost gateway access');
  await operation('close');
  for (const mode of ['open','webkey-anonymous','webkey-identity']) {
    await open(mode);
    await frame.locator('#do-test-system-api').waitFor();
    await operation('close');
  }
  assert.equal(await call(page, 'testRustNativeSharing', grain), true);
  await nativePowerbox(page, grain, providerGrain);
  assert.equal(await call(page, 'testRustGrainManagement'), true);
  assert.equal(await call(page, 'testRustInstall', grain), true);
  const created = await call(page, 'testRustCreateGrain', grain);
  assert.ok(created);
  await page.goto(new URL('/grain/' + created, page.url()).href);
  await expect(page.frameLocator('#grain-frame-' + created).locator('#do-test-system-api')).toBeVisible({timeout:45000});
}
