import assert from 'node:assert/strict';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { chromium, expect } from '@playwright/test';
import { createServer } from 'vite';
import { availablePort } from './harness.mjs';

test('pinned bell prompts only on click and preserves private previews through opt-out', async t => {
  const port = await availablePort();
  const vite = await createServer({root:fileURLToPath(new URL('..',import.meta.url)),
    server:{port,host:'127.0.0.1',hmr:false}, logLevel:'error'});
  t.after(() => vite.close());
  await vite.listen();
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM || '/usr/bin/chromium'});
  t.after(() => browser.close());
  const page = await browser.newPage();
  const calls = [];
  const status = {registered:false, revision:null, preview:'full', enabled:false, scope:'remaining', publicKey:'AA'};
  await page.route('**/api/push', route => {
    const request = route.request().postDataJSON();
    calls.push(request);
    if (request.action === 'disable') Object.assign(status,{registered:false,matches:false,revision:null});
    if (request.action === 'enable') Object.assign(status,{registered:true,matches:true,revision:'one'});
    if (request.action === 'renew') Object.assign(status,{matches:true,revision:'renewed'});
    if (request.action === 'update') Object.assign(status,{enabled:request.enabled,preview:request.preview,revision:'two'});
    return route.fulfill({json:status});
  });
  await page.addInitScript(() => {
    Object.defineProperty(navigator,'standalone',{value:true});
    let sub;
    window.prompts = 0;
    window.Notification = { permission:'default', async requestPermission(){
      window.prompts++;
      return this.permission='granted';
    }};
    const pushManager = {
      async getSubscription(){return sub;},
      async subscribe(options){
        return sub={endpoint:'https://push.invalid/abc',options,toJSON(){return {keys:{auth:'auth',p256dh:'key'}};}};
      },
    };
    Object.defineProperty(navigator,'serviceWorker',{value:{ready:Promise.resolve({pushManager})}});
  });
  await page.route('**/grain/pad/**', route => route.fulfill({contentType:'text/html',body:`
    <!doctype html><body><script type="module" src="/tests/push-fixture.js"></script></body>`}));
  await page.goto('http://127.0.0.1:'+port+'/grain/pad/?sandstorm-pwa=grain');
  await expect(page.getByText('Get push alerts for Team notes only.')).toBeVisible();
  assert.equal(await page.evaluate(()=>window.prompts),0);
  await page.getByRole('combobox').selectOption('private');
  await page.getByRole('button',{name:'Enable Push'}).click();
  await expect(page.getByText('Push is on for Team notes only.')).toBeVisible();
  assert.equal(await page.evaluate(()=>window.prompts),1);
  assert.equal(status.preview,'private');
  assert.ok(calls.every(call=>call.account==='alice' && call.grain==='pad'));
  await page.getByRole('button',{name:'Turn off alerts'}).click();
  await page.locator('summary').click();
  await expect(page.getByRole('combobox')).toHaveValue('private');
  await page.getByRole('button',{name:'Enable Push'}).click();
  await expect(page.getByText('Push is on for Team notes only.')).toBeVisible();
  assert.equal(await page.evaluate(()=>window.prompts),1);
  status.matches=false;
  await page.evaluate(()=>document.dispatchEvent(new Event('visibilitychange')));
  await expect.poll(()=>calls.filter(c=>c.action==='renew').length).toBe(1);
  assert.equal(calls.find(c=>c.action==='renew').revision,'two');
  assert.equal(calls.filter(c=>c.action==='enable').length,1);
  await page.evaluate(()=>{
    Notification.permission='denied';
    document.dispatchEvent(new Event('visibilitychange'));
  });
  await expect(page.getByText(/Notifications are blocked/)).toBeVisible();
  assert.equal(status.registered,false);
  assert.equal(calls.filter(c=>c.action==='disable').length,1);
});
