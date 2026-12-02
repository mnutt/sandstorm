import assert from 'node:assert/strict';
import {test} from 'node:test';
import {mkdtemp,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {chromium, expect} from '@playwright/test';
import {createServer} from 'vite';
import {availablePort} from './harness.mjs';

test('a loaded grain acknowledges unread activity only on its visible foreground tab', async t => {
  const root = fileURLToPath(new URL('..', import.meta.url));
  const cacheDir = await mkdtemp(join(tmpdir(),'sandstorm-foreground-'));
  const port = await availablePort();
  const vite = await createServer({root, cacheDir, logLevel:'error',server:{port,hmr:false}});
  t.after(async () => { await vite.close(); await rm(cacheDir,{recursive:true,force:true}); });
  await vite.listen();
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM || '/usr/bin/chromium'});
  t.after(() => browser.close());
  const page = await browser.newPage();
  await page.route('**/fixture', route => route.fulfill({contentType:'text/html',
    body:'<!doctype html><header></header><script type="module" src="/tests/grain-foreground-fixture.svelte.js"></script>'}));
  await page.route('**/document', route => route.fulfill({contentType:'text/html',body:'Grain'}));
  await page.goto('http://127.0.0.1:'+port+'/fixture');
  await page.frameLocator('iframe').getByText('Grain').waitFor({state:'attached'});
  await page.evaluate(async () => { await window.changeFrame({active:true}); });
  await page.frameLocator('iframe').getByText('Grain').click();
  assert.equal(await page.evaluate(() => window.reads),0);
  await page.evaluate(() => window.changeFrame({activityReady:true}));
  await page.evaluate(async () => {
    await window.changeFrame({unread:false});
    await window.changeFrame({unread:true});
  });
  assert.equal(await page.evaluate(() => window.reads),2,'Reading inside the grain keeps the foreground view active');
  await page.evaluate(async () => { await window.changeFrame({active:false}); window.reads=0; });
  const counts = await page.evaluate(async () => {
    const counts = [window.reads];
    let visible = false;
    Object.defineProperty(document, 'visibilityState', {get:()=>visible?'visible':'hidden'});
    document.dispatchEvent(new Event('visibilitychange'));
    await window.changeFrame({active:true});
    counts.push(window.reads);
    visible = true;
    document.dispatchEvent(new Event('visibilitychange'));
    await window.changeFrame({});
    counts.push(window.reads);
    await window.changeFrame({unread:false});
    await window.changeFrame({unread:true});
    counts.push(window.reads);
    await window.changeFrame({active:false});
    await window.changeFrame({unread:false});
    await window.changeFrame({unread:true});
    counts.push(window.reads);
    await window.changeFrame({active:true});
    counts.push(window.reads);
    Object.defineProperty(document, 'hasFocus', {value:()=>false});
    window.dispatchEvent(new Event('blur'));
    await window.changeFrame({unread:false});
    await window.changeFrame({unread:true});
    counts.push(window.reads);
    window.dispatchEvent(new Event('focus'));
    await window.changeFrame({});
    counts.push(window.reads);
    return counts;
  });
  assert.deepEqual(counts,[0,0,1,2,2,3,3,4]);
  const frame = page.frames().find(f => f.parentFrame());
  await frame.evaluate(() => {
    parent.postMessage({renderTemplate:{rpcId:'old',template:'app'}},location.origin);
    parent.postMessage({getGrainTitle:{},rpcId:'old-title',subscribe:true},location.origin);
  });
  await page.waitForFunction(() => typeof window.finishTemplate === 'function');
  // Navigation reuses the iframe WindowProxy.
  await frame.goto(frame.url());
  await frame.evaluate(() => { window.replies=[]; onmessage=e=>window.replies.push(e.data.rpcId); });
  await page.evaluate(async () => {
    window.finishTemplate('old-uri');
    await window.changeFrame({grain:{grainId:'sample',title:'New',ownerTitle:'New',url:'/document',path:'/',origin:location.origin}});
  });
  await frame.evaluate(() => parent.postMessage({getGrainTitle:{},rpcId:'current'},location.origin));
  await expect.poll(() => frame.evaluate(() => window.replies)).toEqual(['current']);
});
