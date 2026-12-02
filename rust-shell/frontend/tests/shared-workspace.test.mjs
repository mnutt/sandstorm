import assert from 'node:assert/strict';
import {test} from 'node:test';
import {mkdtemp, rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {chromium, expect} from '@playwright/test';
import {Conn, DeferredTransport, Message} from 'capnp-es';
import {createServer} from 'vite';
import {availablePort} from './harness.mjs';

test('shared workspace restores on selection and follows explicit paths without replacing the lease', {timeout:60000}, async t => {
  const root = fileURLToPath(new URL('..',import.meta.url));
  const cacheDir = await mkdtemp(join(tmpdir(),'shared-workspace-'));
  const port = await availablePort();
  const vite = await createServer({root,cacheDir,logLevel:'error',server:{host:'127.0.0.1',port,hmr:false}});
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM || '/usr/bin/chromium'});
  t.after(async () => { await browser.close(); await vite.close(); await rm(cacheDir,{recursive:true,force:true}); });
  await vite.listen();
  const {SharedShell,SharedSession} = await vite.ssrLoadModule('/src/generated/shell.ts');
  const page = await browser.newPage();
  const origin = 'http://127.0.0.1:'+port;
  const app = 'https://app.example.test';
  const inspections = [], opens = [], loads = [];
  let finishInspection;
  const secondInspection = new Promise(resolve => { finishInspection = resolve; });
  await page.route(origin+'/auth/session', route => route.fulfill({status:401,body:''}));
  await page.route(origin+'/api/shell-configuration', route => route.fulfill({json:{}}));
  await page.route(app+'/**', route => {
    loads.push(new URL(route.request().url()).searchParams.get('path'));
    return route.fulfill({contentType:'text/html',body:'<input aria-label="Document">'});
  });
  await page.routeWebSocket('**/shared-rpc', socket => {
    const transport = new DeferredTransport();
    transport.sendMessage = rpc => {
      const message = new Message();
      message.setRoot(rpc);
      socket.send(Buffer.from(message.toArrayBuffer()));
    };
    socket.onMessage(bytes => transport.resolve(Uint8Array.from(bytes).buffer));
    const conn = new Conn(transport);
    socket.onClose(() => conn.shutdown());
    conn.initMain(SharedShell,{
      async inspect(params, results) {
        inspections.push(params.webkey);
        if (params.webkey === 'second') await secondInspection;
        const info = results._initResult()._initValue();
        info.title = params.webkey;
        info.guestsAllowed = true;
      },
      async open(params, results) {
        opens.push(params.webkey);
        const opened = results._initResult()._initValue();
        opened.session = new SharedSession.Server({
          async close() {}, async whenReady(_,r) { r._initResult()._initValue(); },
          async waitForViewOffer() { await new Promise(()=>{}); },
        }).client();
        Object.assign(opened._initView(),{grainId:'grain',title:'Document',origin:app,
          url:app+'/_sandstorm-init?sessionid=fixture',mainHref:origin});
      },
    });
  });
  await page.goto(origin+'/grains');
  await page.evaluate(() => sessionStorage.setItem('sandstorm.workspace.shared.guest',
    JSON.stringify([{id:'first',path:'/saved'},{id:'second',path:'/hidden'}])));
  await page.reload();
  await expect(page.getByRole('link',{name:'Switch to Shared grain'})).toHaveCount(2);
  assert.deepEqual(inspections,[]);
  assert.deepEqual(opens,[]);

  await page.goto(origin+'/shared/first/requested?mode=edit#part');
  const input = page.frameLocator('.shared-view iframe').getByRole('textbox');
  await expect(input).toBeVisible();
  assert.deepEqual(loads,['/requested?mode=edit#part']);
  await input.focus();
  await input.evaluate(() => parent.postMessage({setPath:'/app-path'},'*'));
  await expect(page).toHaveURL(origin+'/shared/first/app-path');
  await page.keyboard.type('typing');
  await expect(input).toHaveValue('typing');
  assert.equal(loads.length,1);

  // Create a second history entry for the same bearer, pointing back at the original iframe src.
  await page.evaluate(() => {
    history.pushState(null,'','/shared/first/requested?mode=edit#part');
    dispatchEvent(new PopStateEvent('popstate'));
  });
  await expect.poll(()=>loads.length).toBe(2);
  await page.goBack();
  await expect.poll(()=>loads.at(-1)).toBe('/app-path');
  await page.goForward();
  await expect.poll(()=>loads.at(-1)).toBe('/requested?mode=edit#part');
  await page.getByRole('link',{name:'Grains',exact:true}).click();
  await expect(page.locator('.shared-view iframe')).toBeHidden();
  await page.locator('a[href^="/shared/first"]').click();
  await expect(input).toBeVisible();
  assert.deepEqual(opens,['first']);
  assert.deepEqual(inspections,['first']);

  // Leaving while inspection is pending must also defer the anonymous open.
  await page.locator('a[href^="/shared/second"]').click();
  await expect.poll(()=>inspections).toEqual(['first','second']);
  await page.getByRole('link',{name:'Grains',exact:true}).click();
  finishInspection();
  await expect(page.locator('a[href^="/shared/second"]')).toHaveAttribute('aria-label','Switch to second');
  assert.deepEqual(opens,['first']);
  await page.locator('a[href^="/shared/second"]').click();
  await expect.poll(()=>opens).toEqual(['first','second']);
});
