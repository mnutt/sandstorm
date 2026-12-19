import assert from 'node:assert/strict';
import {test} from 'node:test';
import {mkdtemp, readFile, rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {chromium, expect} from '@playwright/test';
import {Conn, DeferredTransport, Message} from 'capnp-es';
import {createServer} from 'vite';
import {availablePort} from './harness.mjs';

function signedOut(socket) {
  socket.send(JSON.stringify({fixture:false, account:null, configuration:{}}));
}

function shellConnection(socket) {
  socket.send(JSON.stringify({fixture:true,account:{key:'alice',name:'Alice'}}));
  return rpcConnection(socket);
}

function rpcConnection(socket) {
  const transport = new DeferredTransport();
  transport.sendMessage = rpc => {
    const message = new Message();
    message.setRoot(rpc);
    socket.send(Buffer.from(message.toArrayBuffer()));
  };
  socket.onMessage(bytes => transport.resolve(Uint8Array.from(bytes).buffer));
  const conn = new Conn(transport);
  socket.onClose(() => conn.shutdown());
  return conn;
}

async function browserFixture(t) {
  const root = fileURLToPath(new URL('..',import.meta.url));
  const cacheDir = await mkdtemp(join(tmpdir(),'shared-workspace-'));
  const port = await availablePort();
  const vite = await createServer({root,cacheDir,logLevel:'error',server:{host:'127.0.0.1',port,hmr:false}});
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM || '/usr/bin/chromium'});
  t.after(async () => { await browser.close(); await vite.close(); await rm(cacheDir,{recursive:true,force:true}); });
  await vite.listen();
  const page = await browser.newPage();
  const origin = 'http://127.0.0.1:'+port;
  return {vite,page,origin};
}

test('production standalone viewer opens a grain without loading the main Shell bindings', async t => {
  const {vite,page,origin} = await browserFixture(t);
  const {SharedShell,SharedSession} = await vite.ssrLoadModule('/src/generated/shell.ts');
  const dist = fileURLToPath(new URL('../dist/', import.meta.url));
  const app = 'https://app.example.test';
  const scripts = [];
  await page.route(origin+'/document', route => route.fulfill({path:join(dist,'standalone.html')}));
  await page.route(origin+'/_sandstorm/viewer/assets/*', async route => {
    const path = new URL(route.request().url()).pathname;
    const file = join(dist, path);
    if (path.endsWith('.js')) scripts.push(await readFile(file, 'utf8'));
    await route.fulfill({path:file});
  });
  await page.route(app+'/**', route => route.fulfill({
    contentType:'text/html', body:'<input aria-label="Document">',
  }));
  await page.routeWebSocket('**/_sandstorm/viewer/rpc', socket => {
    rpcConnection(socket).initMain(SharedShell, {
      async inspect(_, results) {
        results._initResult()._initValue().guestsAllowed = true;
      },
      async open(_, results) {
        const opened = results._initResult()._initValue();
        opened.session = new SharedSession.Server({
          async close() {},
          async whenReady(_, reply) { reply._initResult()._initValue(); },
          async waitForViewOffer() { await new Promise(() => {}); },
        }).client();
        Object.assign(opened._initView(), {grainId:'grain', title:'Document', origin:app,
          url:app+'/_sandstorm-init?sessionid=fixture', mainHref:origin});
      },
    });
  });
  await page.goto(origin+'/document');
  await expect(page.frameLocator('iframe').getByRole('textbox',{name:'Document'})).toBeVisible();
  // RPC method descriptors retain interface names even in minified assets.
  assert.ok(scripts.some(code => code.includes('shell.capnp:SharedShell')));
  assert.ok(!scripts.some(code => code.includes('shell.capnp:Shell')));
});

test('shared workspace restores on selection and follows explicit paths without replacing the lease', {timeout:60000}, async t => {
  const {vite,page,origin} = await browserFixture(t);
  const {SharedShell,SharedSession} = await vite.ssrLoadModule('/src/generated/shell.ts');
  const app = 'https://app.example.test';
  const inspections = [], opens = [], loads = [];
  let finishInspection;
  const secondInspection = new Promise(resolve => { finishInspection = resolve; });
  await page.routeWebSocket(url => url.pathname === '/rpc', signedOut);
  await page.route(app+'/**', route => {
    loads.push(new URL(route.request().url()).searchParams.get('path'));
    return route.fulfill({contentType:'text/html',body:'<input aria-label="Document">'});
  });
  let sharedSocket;
  const explicitCloses = [];
  const resumed = [];
  await page.routeWebSocket('**/shared-rpc', socket => {
    sharedSocket = socket;
    const conn = rpcConnection(socket);
    conn.initMain(SharedShell,{
      async inspect(params, results) {
        inspections.push(params.webkey);
        if (params.webkey === 'second') await secondInspection;
        const info = results._initResult()._initValue();
        info.title = params.webkey;
        info.guestsAllowed = true;
      },
      async open(params, results) {
        if (params.resume.lease) {
          resumed.push([params.webkey, params.resume.lease, params.resume.key, params.revealIdentity, params.resume.generation]);
          if (params.resume.generation === 1) {
            await socket.close();
            return new Promise(() => {});
          }
        }
        else opens.push(params.webkey);
        const opened = results._initResult()._initValue();
        opened.resumeKey = 'shared-key';
        opened.recoverySeconds = 86400;
        opened.session = new SharedSession.Server({
          async close() { explicitCloses.push(params.webkey); }, async whenReady(_,r) { r._initResult()._initValue(); },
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
  const unsupported = await input.evaluate(() => new Promise(resolve => {
    window.addEventListener('message', event => resolve(event.data), {once:true});
    parent.postMessage({powerboxRequest:{rpcId:'shared-unsupported',query:[]}}, '*');
  }));
  assert.equal(unsupported.rpcId, 'shared-unsupported');
  assert.match(unsupported.error, /unavailable in shared-link views/i);
  await expect(page.getByRole('dialog')).toHaveCount(0);
  await input.focus();
  await input.evaluate(() => parent.postMessage({setPath:'/app-path'},'*'));
  await expect(page).toHaveURL(origin+'/shared/first/app-path');
  await page.keyboard.type('typing');
  await expect(input).toHaveValue('typing');
  await page.context().setOffline(true);
  await sharedSocket.close();
  await expect(page.locator('.shared-view .grain-view')).toHaveAttribute('inert');
  await page.waitForTimeout(1300); // Beyond the first retry deadline.
  assert.deepEqual(resumed, []);
  await page.context().setOffline(false);
  await expect.poll(() => resumed, {timeout:10000}).toEqual([
    ['first','fixture','shared-key',false,1], ['first','fixture','shared-key',false,2],
  ]);
  await expect(page.locator('.shared-view .grain-view')).not.toHaveAttribute('inert');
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
  assert.deepEqual(explicitCloses, []);
  await page.locator('a[href^="/shared/first"]').locator('..').getByRole('button', {name:'Close Document'}).click();
  await expect.poll(() => explicitCloses).toEqual(['first']);
});

test('account deep link opens before the snapshot and saved tabs recover on demand', {timeout:60000}, async t => {
  const {vite,page,origin} = await browserFixture(t);
  const {Shell,Subscription,ViewReference,GrainSession,GrainHandle,FailureCode} = await vite.ssrLoadModule('/src/generated/shell.ts');
  const app = 'https://app.example.test';
  const opened = [], closed = [], loads = [];
  const firstReadiness = Promise.withResolvers();
  const clone = Promise.withResolvers();
  let cloneCalls = 0;
  const snapshot = Promise.withResolvers();
  const lifetime = () => new Promise(()=>{});
  await page.addInitScript(() => sessionStorage.setItem('sandstorm.workspace.grains.alice',
    JSON.stringify([{id:'background',path:'/saved'},{id:'foreground',path:'/old'}])));
  await page.route(app+'/**', route => {
    const url = new URL(route.request().url());
    loads.push([url.searchParams.get('sessionid'),url.searchParams.get('path')]);
    return route.fulfill({contentType:'text/html',body:'<input aria-label="Document">'});
  });
  let shellSocket;
  const finishRecovery = Promise.withResolvers();
  const resumed = [];
  await page.routeWebSocket(url => url.pathname === '/rpc', socket => {
    shellSocket = socket;
    shellConnection(socket).initMain(Shell,{
    async watch({observer},results) {
      results.subscription = new Subscription.Server({whenClosed:lifetime,async cancel(){}}).client();
      await snapshot.promise;
      await observer.replace(params => {
        const value = params._initSnapshot();
        value.revision = 1;
        value.configurationJson = JSON.stringify({serverTitle:'Private Lab'});
        for (const page of [value._initGrains(),value._initEntries()]) {
          Object.assign(page._initDelta(),{revision:1n,reset:true});
        }
      }).promise();
    },
    async grain(_,results) {
      results.handle = new GrainHandle.Server({
        async read(_,out) {out._initResult()._initValue();},
        async cloneGrain(_,out) {
          ++cloneCalls;
          await clone.promise;
          out._initResult()._initValue().grainId = 'copy';
        },
      }).client();
    },
    async grainView({grainId},results) {
      results.view = new ViewReference.Server({async open(params,out) {
        if (params.resume.lease) {
          resumed.push([params.resume.lease,params.resume.key,params.resume.generation]);
          await finishRecovery.promise;
        }
        else opened.push(grainId);
        const lease = params.resume.lease || grainId + opened.length;
        const result = out._initResult();
        if (grainId === 'background' && opened.filter(id=>id===grainId).length === 1) {
          Object.assign(result._initFailure(),{code:FailureCode.RATE_LIMITED,message:'Try again later.'});
          return;
        }
        const value = result._initValue();
        value.resumeKey = 'key-' + lease;
        Object.assign(value._initView(),{grainId,owned:true,origin:app,title:grainId,url:app+'/init?sessionid='+lease,mainHref:origin});
        value.session = new GrainSession.Server({
          async close() {closed.push(lease);}, whenClosed:lifetime, waitForViewOffer:lifetime,
          async whenReady(_,ready) {
            if (lease === 'foreground1') {
              await firstReadiness.promise;
              Object.assign(ready._initResult()._initFailure(),{code:FailureCode.NOT_FOUND,message:'The app could not start.'});
            } else ready._initResult()._initValue();
          },
        }).client();
      }}).client();
    },
    });
  });
  await page.goto(origin+'/grain/foreground/chapter?draft=1#section');
  const frame = page.frameLocator('iframe:visible').getByRole('textbox');
  await expect(frame).toBeVisible();
  assert.deepEqual(loads,[['foreground1','/chapter?draft=1#section']]);
  assert.deepEqual(opened,['foreground']);
  snapshot.resolve();
  await expect(page).toHaveTitle(/Private Lab/);
  await expect(page.getByRole('link',{name:'Reopen background'})).toHaveAttribute('href','/grain/background/saved');
  firstReadiness.resolve();
  await expect(page.getByRole('alert')).toContainText('The app could not start.');
  await expect(page.locator('iframe')).toHaveCount(0);
  await page.getByRole('button',{name:'Reopen grain'}).click();
  await expect(frame).toBeVisible();
  assert.deepEqual(closed,['foreground1']);
  const original = loads.at(-1);
  await frame.evaluate(input => {input.focus();parent.postMessage({setPath:'/edited'},'*');});
  await expect(page).toHaveURL(origin+'/grain/foreground/edited');
  await page.keyboard.type('draft');
  await expect(frame).toHaveValue('draft');
  await page.evaluate(() => {
    history.pushState(null,'','/grain/foreground/chapter?draft=1#section');
    dispatchEvent(new PopStateEvent('popstate'));
  });
  await expect.poll(()=>loads.length).toBe(3);
  assert.deepEqual(loads.at(-1),original);
  await page.goBack();
  await expect.poll(()=>loads.at(-1)).toEqual([original[0],'/edited']);
  await page.goForward();
  await expect.poll(()=>loads.at(-1)).toEqual(original);
  assert.deepEqual(opened,['foreground','background','foreground']);
  await page.getByRole('link',{name:'Reopen background'}).click();
  await expect.poll(()=>loads.at(-1)).toEqual(['background4','/saved']);
  await frame.fill('active draft');
  const hidden = page.frameLocator('.grain-view[hidden] iframe').locator('input');
  await hidden.evaluate(el => { el.value = 'hidden draft'; });
  const count = loads.length;
  await shellSocket.close();
  await expect.poll(() => resumed.slice().sort()).toEqual([
    ['background4','key-background4',1], ['foreground3','key-foreground3',1],
  ]);
  const replies = await frame.evaluate(() => new Promise(resolve => {
    const replies = {};
    window.addEventListener('message', ({data}) => {
      replies[data.rpcId] = data;
      if (Object.keys(replies).length === 3) resolve(replies);
    });
    parent.postMessage({setPath:'/offline', getGrainTitle:{},rpcId:'title'},'*');
    parent.postMessage({powerboxRequest:{rpcId:'box',query:[]}},'*');
    parent.postMessage({renderTemplate:{rpcId:'template',template:'test'}},'*');
  }));
  assert.equal(replies.title.grainTitle, '');
  assert.match(replies.box.error,/reconnecting/i);
  assert.match(replies.template.error,/reconnecting/i);
  finishRecovery.resolve();
  await expect(page).toHaveURL(origin+'/grain/background/offline');
  await expect(page.locator('.grain-view[inert]')).toHaveCount(0);
  await expect(frame).toHaveValue('active draft');
  assert.equal(await hidden.evaluate(el => el.value), 'hidden draft');
  assert.equal(loads.length, count);
  assert.ok(!await page.evaluate(() => JSON.stringify(sessionStorage).includes('key-foreground3')));

  await page.getByRole('button',{name:'Clone grain',exact:true}).click();
  await expect.poll(() => cloneCalls).toBe(1);
  await page.getByRole('link',{name:'Switch to foreground'}).click();
  await expect(page.getByRole('button',{name:'Clone grain',exact:true})).toBeEnabled();
  await page.getByRole('link',{name:'Switch to background'}).click();
  await expect(page.getByRole('button',{name:'Cloning grain…'})).toBeDisabled();
  clone.resolve();
  await expect(page).toHaveURL(origin+'/grain/copy');
  assert.equal(cloneCalls, 1);
});

test('account chooser pages matches, corrects rejected selections and reports interrupted sharing', {timeout:60000}, async t => {
  const {vite,page,origin} = await browserFixture(t);
  const {Shell,Subscription,ViewReference,GrainSession,PowerboxRequest,FailureCode} = await vite.ssrLoadModule('/src/generated/shell.ts');
  const app = 'https://app.example.test';
  const shareResponse = Promise.withResolvers();
  let selections = 0;
  const pages = [];
  let renamed = false;
  const slowPage = Promise.withResolvers();
  const forever = () => new Promise(()=>{});
  const choices = (out,cards,hasMore) => {
    const view = out._initResult()._initValue()._initChoices();
    view.hasMore = hasMore;
    const list = view._initCandidates(cards.length);
    cards.forEach((card,i)=>Object.assign(list.get(i),card));
  };
  await page.route(app+'/**', route => route.fulfill({contentType:'text/html',body:'<input aria-label="Document">'}));
  await page.routeWebSocket(url => url.pathname === '/rpc', socket => shellConnection(socket).initMain(Shell,{
    async watch({observer},out) {
      out.subscription = new Subscription.Server({whenClosed:forever,async cancel(){}}).client();
      await observer.replace(p=>{
        const snap = p._initSnapshot();
        for (const list of [snap._initEntries(),snap._initGrains()]) Object.assign(list._initDelta(),{revision:1n,reset:true});
      }).promise();
    },
    async grainView(_,out) {
      out.view = new ViewReference.Server({async open(_,opened) {
        const value = opened._initResult()._initValue();
        Object.assign(value._initView(),{grainId:'requester',origin:app,title:'Requester',url:app+'/init?sessionid=fixture',mainHref:origin});
        value.session = new GrainSession.Server({
          async close(){}, whenClosed:forever, waitForViewOffer:forever,
          async whenReady(_,ready) {ready._initResult()._initValue();},
          async beginPowerbox(_,begin) {
            choices(begin,[{key:'ordinary',title:'First option',appTitle:'Notebook'},{key:'person',identity:true,title:'Example recipient'},
              {key:'email-new',emailInput:true,title:'Verify address'},
              {key:'url',urlInput:true,title:'Connect to a URL'},
              {key:'grain',uiView:true,title:renamed ? 'Updated title' : 'Old title'},
              ...Array.from({length:30},(_,i)=>({key:'extra-'+i,title:'Entry '+i}))],true);
            begin.request = new PowerboxRequest.Server({
              async cancel(){},
              async more({search,page},out) {
                pages.push([search,page]);
                if (search === 'First') await slowPage.promise;
                if (page === 1) return choices(out,[],true);
                const card = {key:'later',title:'Another option',preferred:true};
                choices(out,'another option'.includes(search.toLowerCase()) ? [card] : [],false);
              },
              async select({selection},out) {
                ++selections;
                if (selection._isView && !renamed) {
                  renamed = true;
                  Object.assign(out._initResult()._initFailure(),{code:FailureCode.INVALID_INPUT,message:'Title changed.'});
                  return;
                }
                if (selection._isIdentity) {
                  await shareResponse.promise;
                } else if (selection._isSendEmail) {
                  out._initResult()._initValue().email=selection.sendEmail;
                  return;
                } else if (selection._isVerifyEmail) {
                  if (selection.verifyEmail !== 'correct') {
                    Object.assign(out._initResult()._initFailure(),{code:FailureCode.INVALID_INPUT,message:'Invalid verification code.'});
                    return;
                  }
                } else if (selection._isUrl && selection.url.endsWith('#typo')) {
                  Object.assign(out._initResult()._initFailure(),{code:FailureCode.INVALID_INPUT,message:'Invalid URL.'});
                  return;
                } else if (selection._isUrl && selection.url.endsWith('#unknown')) {
                  throw new Error('Unconfirmed result');
                }
                out._initResult()._initValue()._initComplete().token='derived';
              },
            }).client();
          },
        }).client();
      }}).client();
    },
  }));
  await page.goto(origin+'/grain/requester');
  const frame = page.frameLocator('iframe').getByRole('textbox');
  const dialog = page.getByRole('dialog',{name:'Capability request'});
  const begin = async rpcId => frame.evaluate((_,rpcId)=>{
    window.replies ??= [];
    if (!window.listening) { window.listening=true; addEventListener('message',e=>window.replies.push(e.data)); }
    parent.postMessage({powerboxRequest:{rpcId}},'*');
  },rpcId);
  await begin('url');
  const search = dialog.getByRole('textbox',{name:'Search connection options'});
  await expect(search).toBeFocused();
  await expect(dialog.getByRole('button',{name:'Load more options'})).toHaveCount(0);
  await search.fill('First');
  await expect.poll(()=>pages.length).toBe(1);
  await expect(dialog.getByText('Searching options…')).toBeVisible();
  await search.press('Enter');
  await expect(search).toBeFocused();
  await search.fill('Another');
  slowPage.resolve();
  await expect(dialog.getByRole('button',{name:'Another option'})).toBeVisible();
  assert.deepEqual(pages.slice(-2),[['Another',1],['Another',2]]);
  await search.fill('absent');
  await expect(dialog.getByText('No matching options.')).toBeVisible();
  await search.fill('NOTEbook  first');
  await expect(dialog.getByRole('button',{name:'First option'})).toBeVisible();
  await expect(dialog.getByText('Searching options…')).toHaveCount(0);
  await search.press('Enter');
  await expect(dialog.getByRole('button',{name:'Allow connection'})).toBeVisible();
  assert.equal(selections,0);
  await dialog.getByRole('button',{name:'Back'}).click();
  await search.fill('');
  await expect(dialog.getByRole('button',{name:'Entry 29'})).toBeVisible();
  await expect(dialog.getByRole('button',{name:'Another option'})).toHaveCount(0);
  await dialog.getByRole('button',{name:'Entry 29'}).scrollIntoViewIfNeeded();
  await expect(dialog.locator('li button').first()).toHaveText('Another option');
  assert.deepEqual(pages.slice(-2),[['',1],['',2]]);

  const input = dialog.getByLabel('URL');
  const submit = dialog.getByRole('button',{name:'Allow connection'});
  await dialog.getByRole('button',{name:'Connect to a URL'}).press('Enter');
  await input.fill('https://api.example.test/#typo');
  await submit.press('Enter');
  await expect(dialog.getByRole('alert')).toHaveText('Invalid URL.');
  await expect(input).toHaveValue('https://api.example.test/#typo');
  await input.fill('https://api.example.test/#correct');
  await submit.press('Enter');
  const response = rpcId => frame.evaluate((_,id)=>window.replies.find(r=>r.rpcId===id),rpcId);
  await expect.poll(()=>response('url')).toMatchObject({token:'derived'});
  await begin('unknown');
  await dialog.getByRole('button',{name:'Connect to a URL'}).press('Enter');
  await input.fill('https://api.example.test/#unknown');
  await submit.press('Enter');
  await expect(dialog.getByRole('alert')).toContainText('Could not confirm');
  await expect(submit).toHaveCount(0);
  assert.equal(selections,3);
  await dialog.getByRole('button',{name:'Close request'}).press('Enter');
  await begin('share');
  await dialog.getByRole('button',{name:'Example recipient'}).press('Enter');
  await dialog.getByRole('button',{name:'Share with person'}).press('Enter');
  await expect.poll(()=>selections).toBe(4);
  await dialog.getByRole('button',{name:'Close request'}).press('Enter');
  await expect.poll(async ()=>(await response('share'))?.error).toMatch(/confirm whether access was shared/);
  shareResponse.resolve();
  await expect(dialog).toHaveCount(0);
  await begin('email');
  await dialog.getByRole('button',{name:'Verify address'}).press('Enter');
  await dialog.getByLabel('Email address').fill('alice@example.test');
  await dialog.getByRole('button',{name:'Send verification code'}).press('Enter');
  const verification = dialog.getByLabel('Verification code for alice@example.test');
  await verification.fill('mistyped');
  await dialog.getByRole('button',{name:'Verify and connect'}).press('Enter');
  await expect(dialog.getByRole('alert')).toHaveText('Invalid verification code.');
  await verification.fill('correct');
  await dialog.getByRole('button',{name:'Verify and connect'}).press('Enter');
  await expect.poll(()=>response('email')).toMatchObject({token:'derived'});

  await begin('rename');
  await dialog.getByRole('button',{name:'Old title'}).click();
  await dialog.getByRole('button',{name:'Connect grain'}).click();
  await expect(dialog.getByRole('alert')).toHaveText('Title changed.');
  await dialog.getByRole('button',{name:'Updated title'}).click();
  await dialog.getByRole('button',{name:'Connect grain'}).click();
  await expect.poll(()=>response('rename')).toMatchObject({token:'derived'});
});
