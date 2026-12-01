import assert from 'node:assert/strict';
import { test } from 'node:test';
import { build } from 'vite';
import { fileURLToPath } from 'node:url';
import { chromium, expect } from '@playwright/test';

// Exercise the production UI with local responses, including anonymous pages.
// Every browser request is intercepted, including iframe navigation.
test('public settings reach login, home, invitations, the banner and account menu', { timeout:120000 }, async t=>{
  const bundle=await build({root:fileURLToPath(new URL('..',import.meta.url)),logLevel:'silent',build:{write:false}});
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
  await page.route('**/*',route=>{
    const url=new URL(route.request().url());
    if(url.hostname==='welcome.local.test') return route.fulfill({contentType:'text/html',body:'Welcome'});
    if(url.pathname==='/api/shell-configuration') return route.fulfill({json:config});
    if(url.pathname==='/auth/session') return route.fulfill({status:401,json:{}});
    if(url.pathname==='/auth/options') return route.fulfill({json:{ldap:true,saml:true}});
    if(url.pathname==='/image-assets/lab' || url.pathname==='/sandstorm-logo.svg')
      return route.fulfill({contentType:'image/svg+xml',body:'<svg xmlns="http://www.w3.org/2000/svg"/>'});
    const file=files.get(url.pathname) ?? (route.request().isNavigationRequest() && files.get('/index.html'));
    if (!file) return route.fulfill({status:404,body:''});
    const contentType=file.fileName.endsWith('.html') ? 'text/html' : file.fileName.endsWith('.css') ? 'text/css' : 'text/javascript';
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
  await page.evaluate(()=>window.dispatchEvent(new Event('sandstorm-configuration-changed')));
  await expect(page.getByRole('link',{name:'Send feedback'})).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(page.getByRole('link',{name:'Troubleshooting'})).toBeVisible();
  await expect(page.getByRole('link',{name:'About Sandstorm'})).toBeVisible();
  await expect(page.getByRole('link',{name:'Scheduled downtime'})).toHaveCount(0);
  await page.goto('https://local.test/');
  await expect(page.getByRole('heading',{name:'Sign in to Engineering Lab'})).toBeVisible();
  await page.goto('https://local.test/signup/local-key');
  await expect(page.getByText('Join the Engineering Lab')).toBeVisible();
  assert.deepEqual(errors,[]);
});
