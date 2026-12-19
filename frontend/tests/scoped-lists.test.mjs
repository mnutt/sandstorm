import assert from 'node:assert/strict';
import {test} from 'node:test';
import {mkdtemp,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {chromium,expect} from '@playwright/test';
import {createServer} from 'vite';
import {availablePort} from './harness.mjs';

test('scoped list failure clears stale rows and retries only the current query', async t => {
  const root = fileURLToPath(new URL('..', import.meta.url));
  const cacheDir = await mkdtemp(join(tmpdir(),'sandstorm-scoped-lists-'));
  const port = await availablePort();
  const vite = await createServer({root, cacheDir, logLevel:'error', server:{port, hmr:false, fs:{allow:[root, cacheDir]}}});
  t.after(async () => { await vite.close(); await rm(cacheDir,{recursive:true,force:true}); });
  await vite.listen();
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM || '/usr/bin/chromium'});
  t.after(() => browser.close());
  const page = await browser.newPage();
  await page.route('**/fixture/*', route => route.fulfill({contentType:'text/html',
    body:'<!doctype html><body><script type="module" src="/tests/scoped-lists-fixture.js"></script></body>'}));
  for (const list of ['grains', 'notifications']) {
    await page.goto('http://127.0.0.1:'+port+'/fixture/'+list);
    await page.waitForFunction(() => window.watches?.length === 1);
    await expect(page.getByText('Unscoped notification')).toHaveCount(0);
    const grains = list === 'grains';
    const row = grains ? {key:'one',title:'Scoped row',owned:true,lastUsed:'',appTitle:''}
                       : {id:'one',title:'Scoped row',body:'body'};
    await page.evaluate(row => {
      window.watches[0].establish();
      window.watches[0].changed([row], 101);
    },row);
    if (grains) await page.getByLabel('Filter shown grains').fill('row');
    else await page.getByRole('button',{name:'Next'}).click();
    await expect(page.getByText('Scoped row',{exact:true})).toHaveCount(0);
    await page.waitForFunction(() => window.watches.length === 2);
    await page.evaluate(({row, grains}) => {
      const watch = window.watches[1];
      if (grains) watch.establish();
      watch.changed([row], grains ? true : 101);
    }, {row, grains});
    await expect(page.getByText('Scoped row',{exact:true})).toBeVisible();
    if (grains) {
      await page.getByLabel('Select Scoped row').check();
      await page.getByRole('button',{name:'Delete permanently'}).click();
      await expect(page.getByRole('dialog')).toBeVisible();
    }
    await page.evaluate(grains => {
      const watch = window.watches[1];
      if (grains) watch.end();
      else {
        watch.fail(new Error('Notification access revoked.'));
        watch.establish(); // Subscription arrives after the observer reported failure.
      }
    }, grains);
    const retry = page.getByRole('button',{name:grains?'Retry grain list':'Retry notifications'});
    await expect(retry).toBeVisible();
    await expect(page.getByText('Scoped row',{exact:true})).toHaveCount(0);
    await expect(page.getByRole('dialog')).toHaveCount(0);
    await expect(page.getByRole('button',{name:'Next'})).toHaveCount(0);
    if (grains) await expect(page.getByRole('button',{name:'Delete permanently'})).toBeDisabled();
    assert.deepEqual(await page.evaluate(() => {
      const w = window.watches[1];
      return [window.watches.length,w.observersReleased,w.cancels,w.subscriptionsReleased];
    }),[2,1,1,1]);
    await retry.click();
    await page.waitForFunction(() => window.watches.length === 3);
    const query = await page.evaluate(() => window.watches[2].query);
    if (grains) assert.equal(query.search,'row');
    else assert.deepEqual(query, {page:1, unreadOnly:false});
    await page.evaluate(({row, grains}) => {
      window.watches[1].changed([row], 101); // A queued callback from the old query.
      window.watches[2].establish();
      window.watches[2].changed([{...row,title:'Fresh row'}], grains ? false : 101);
    },{row, grains});
    await expect(page.getByText('Fresh row',{exact:true})).toBeVisible();
    await expect(page.getByText('Scoped row',{exact:true})).toHaveCount(0);
    await expect(retry).toHaveCount(0);
  }
});
