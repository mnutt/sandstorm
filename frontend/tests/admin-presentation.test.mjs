import assert from 'node:assert/strict';
import { test } from 'node:test';
import { build } from 'vite';
import { fileURLToPath } from 'node:url';
import { chromium, expect } from '@playwright/test';

// Exercise the production UI with local responses, including anonymous pages.
// Every browser request is intercepted, including iframe navigation.
test('public settings reach login, home, invitations, the banner and account menu', { timeout:120000 }, async t=>{
  const bundle=await build({root:fileURLToPath(new URL('..',import.meta.url)),logLevel:'silent',build:{write:false}});
  await t.test('admin RPC bindings load with their respective screens', () => {
    // RPC descriptors retain their schema names even after minification.
    for (const screen of ['Configuration', 'Identity', 'Certificates', 'Monitoring', 'Resources']) {
      const chunks = bundle.output.filter(item => item.type === 'chunk' &&
        item.code.includes(`shell.capnp:Admin${screen}`));
      assert.equal(chunks.length, 1, screen);
      const [binding] = chunks;
      // Monitoring and Scheduled Tasks share a service. Both must load it
      // lazily, and no unrelated screen should import it.
      const consumers = screen === 'Monitoring'
        ? bundle.output.filter(item => item.type === 'chunk' && item.imports.includes(binding.fileName))
        : [binding];
      const screens = consumers.map(chunk => {
        assert.ok(chunk.isDynamicEntry, `Admin${screen} loaded in ${chunk.fileName}`);
        return chunk.facadeModuleId?.split('/admin/').pop();
      });
      assert.deepEqual(screens.sort(), screen === 'Monitoring'
        ? ['Monitoring.svelte', 'Tasks.svelte'] : [`${screen}.svelte`]);
    }
  });
  const files=new Map(bundle.output.map(item=>['/'+item.fileName,item]));
  let config={serverTitle:'Engineering Lab',whitelabelUseServerTitleForHomeText:true,
    adminAlert:'Scheduled downtime', adminAlertUrl:'https://local.test/status',
    whitelabelCustomLoginProviderName:'with the Lab directory', logoUrl:'/image-assets/lab',
    signupDialog:'Join the Engineering Lab',termsUrl:'https://local.test/terms',
    splashUrl:'https://welcome.local.test/',whiteLabelHideAbout:true,whitelabelHideTroubleshooting:true,
    whitelabelHideSendFeedback:true};
  const browser=await chromium.launch({executablePath:process.env.CHROMIUM || '/usr/bin/chromium',headless:true});
  t.after(()=>browser.close());
  const page=await browser.newPage();
  const errors=[];
  page.on('pageerror',e=>errors.push(e.message));
  let publicSocket;
  await page.routeWebSocket(url => url.pathname === '/rpc', socket => {
    publicSocket = socket;
    socket.send(JSON.stringify({fixture:false,account:null,configuration:config}));
  });
  await page.route('**/*',route=>{
    const url=new URL(route.request().url());
    if(url.hostname==='welcome.local.test') return route.fulfill({contentType:'text/html',body:'Welcome'});
    if(url.pathname==='/auth/options') return route.fulfill({json:{ldap:true,saml:true}});
    if(url.pathname==='/image-assets/lab')
      return route.fulfill({contentType:'image/svg+xml',body:'<svg xmlns="http://www.w3.org/2000/svg"/>'});
    const file=files.get(url.pathname) ?? (route.request().isNavigationRequest() && files.get('/index.html'));
    if (!file) return route.fulfill({status:404,body:''});
    const contentType=file.fileName.endsWith('.svg') ? 'image/svg+xml' : file.fileName.endsWith('.html') ? 'text/html' : file.fileName.endsWith('.css') ? 'text/css' : 'text/javascript';
    return route.fulfill({contentType,body:file.type==='chunk'?file.code:file.source});
  });
  await page.goto('https://local.test/login');
  await expect(page.getByRole('heading',{name:'Sign in to Engineering Lab'})).toBeVisible();
  await expect(page.getByRole('link',{name:'Engineering Lab',exact:true})).toHaveAttribute('href','/grains');
  await expect(page.getByRole('link',{name:'Scheduled downtime'})).toHaveAttribute('href','https://local.test/status');
  await expect(page.getByRole('img',{name:'Engineering Lab'})).toHaveAttribute('src','/image-assets/lab');
  await expect(page.getByTitle('Server welcome page')).toHaveAttribute('sandbox','');
  await expect(page.getByRole('button',{name:'Sign in with the Lab directory'})).toHaveCount(2);
  await expect(page.getByRole('link',{name:'Terms of service'})).toHaveAttribute('href','https://local.test/terms');
  await expect(page.getByRole('link',{name:'Troubleshooting'})).toHaveCount(0);
  await expect(page.getByRole('link',{name:'About Sandstorm'})).toHaveCount(0);
  await page.getByRole('button',{name:/^Account:/}).click();
  await expect(page.locator('.account-menu')).toBeVisible();
  await expect(page.getByRole('link',{name:'Send feedback'})).toHaveCount(0);
  config={...config,whiteLabelHideAbout:false,whitelabelHideSendFeedback:false,whitelabelHideTroubleshooting:false,adminAlert:''};
  publicSocket.send(JSON.stringify({configuration:config}));
  await expect(page.getByRole('link',{name:'Send feedback'})).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(page.getByRole('link',{name:'Troubleshooting'})).toBeVisible();
  await expect(page.getByRole('link',{name:'About Sandstorm'})).toBeVisible();
  await expect(page.getByRole('link',{name:'Scheduled downtime'})).toHaveCount(0);
  await page.goto('https://local.test/');
  await expect(page.getByRole('heading',{name:'Sign in to Engineering Lab'})).toBeVisible();
  // Hold a login request open to check the transition independently of network speed.
  const {promise, resolve} = Promise.withResolvers();
  await page.route('**/auth/native', async route => {
    await promise;
    await route.fulfill({status:401,json:{error:'Invalid credentials'}});
  });
  await page.getByLabel('Username').fill('test');
  await page.getByLabel('Password').fill('example');
  const card = page.locator('.login section');
  const before = await card.boundingBox();
  await card.locator('form button').click();
  const spinner = card.locator('.spinner');
  await expect(spinner).toBeVisible();
  await expect(card.getByRole('status')).toHaveText('Signing in…');
  await expect(page.getByLabel('Username')).toBeHidden();
  assert.deepEqual(await card.boundingBox(), before);
  const box = await spinner.boundingBox();
  assert.ok(Math.abs(box.x + box.width/2 - before.x - before.width/2) < 1);
  assert.ok(Math.abs(box.y + box.height/2 - before.y - before.height/2) < 1);
  resolve();
  await expect(card.getByRole('alert')).toContainText('Invalid credentials');
  await expect(spinner).toHaveCount(0);
  await expect(page.getByLabel('Username')).toBeVisible();

  await page.goto('https://local.test/signup/local-key');
  await expect(page.getByText('Join the Engineering Lab')).toBeVisible();
  assert.deepEqual(errors,[]);
});
