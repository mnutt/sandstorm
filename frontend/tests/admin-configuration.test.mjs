import assert from 'node:assert/strict';
import { test } from 'node:test';
import { build } from 'vite';
import { fileURLToPath } from 'node:url';

const output = await build({configFile:false,logLevel:'silent',build:{
  write:false,lib:{entry:fileURLToPath(new URL('../src/lib/shell-configuration.ts',import.meta.url)),formats:['es']},
}});
const code=output[0].output.find(item=>item.type==='chunk').code;
const {maintenanceBanner}=await import('data:text/javascript;base64,'+Buffer.from(code).toString('base64'));
const time='2026-12-01T14:00:00.000Z';
const now=Date.parse(time);
const defaults={adminAlert:'',adminAlertTime:'',adminAlertUrl:'',accountExpires:''};

test('banner renders repeated placeholders literally, with encoded app names in links',()=>{
  const schedule=new Date(time);
  const settings={...defaults,adminAlert:'$APPNAME at $TIME $DATE $APPNAME',adminAlertTime:time,
    adminAlertUrl:'https://example.test/report?app=$APPNAME'};
  assert.deepEqual(maintenanceBanner(settings,'A/$&',now),{
    text:'A/$& at '+schedule.toLocaleTimeString()+' '+schedule.toLocaleDateString()+' A/$&',
    link:'https://example.test/report?app=A%2F%24%26',
  });
});

test('countdowns honor date, expiration and stale boundaries',()=>{
  const settings={...defaults,adminAlert:'Restart $IN_COUNTDOWN',adminAlertTime:time};
  for(const [offset,value] of [[-3601000,'in 1 hour'],[-120000,'in 2 minutes'],[-500,'any moment'],[3600000,'any moment']]) {
    assert.equal(maintenanceBanner(settings,'',now+offset).text,'Restart '+value);
  }
  assert.equal(maintenanceBanner(settings,'',now+3600001),undefined);
  assert.equal(maintenanceBanner({...defaults,adminAlert:'Maintenance $DATE'},'',now),undefined);
  assert.equal(maintenanceBanner({...defaults,adminAlert:'Expires $ACCOUNT_EXPIRES_IN'},'',now),undefined);
  assert.equal(maintenanceBanner({...defaults,adminAlert:'Expires $ACCOUNT_EXPIRES_IN',accountExpires:time},'',now-10000).text,'Expires in 10 seconds');
});

test('root updates preserve an admin draft and demotion closes the editor', async t=>{
  const {createServer} = await import('vite');
  const {chromium,expect} = await import('@playwright/test');
  const {availablePort} = await import('./harness.mjs');
  const port = await availablePort();
  const server = await createServer({root:fileURLToPath(new URL('..',import.meta.url)),
    server:{port,hmr:false}, logLevel:'error'});
  await server.listen();
  t.after(()=>server.close());
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM || '/usr/bin/chromium'});
  t.after(()=>browser.close());
  const page = await browser.newPage();
  await page.route('**/draft-fixture',route=>route.fulfill({contentType:'text/html',
    body:'<!doctype html><body><script type="module" src="/tests/admin-draft-fixture.js"></script></body>'}));
  await page.goto('http://127.0.0.1:'+port+'/draft-fixture');
  const input = page.locator('[name=ipBlacklist]');
  await input.fill('192.0.2.0/24');
  await page.evaluate(()=>window.replaceSnapshot());
  await expect(input).toHaveValue('192.0.2.0/24');
  const save = page.getByRole('button',{name:'Save',exact:true});
  await save.click();
  await page.waitForFunction(()=>typeof window.finishSave==='function');
  await page.evaluate(()=>window.replaceSnapshot());
  await page.evaluate(()=>window.finishSave());
  await expect(page.getByText('Saved changes.',{exact:true})).toBeVisible();
  await page.evaluate(()=>window.replaceSnapshot());
  await expect(page.getByText('Saved changes.',{exact:true})).toBeVisible();
  await expect(input).toHaveValue('192.0.2.0/24');
  await expect(save).toBeDisabled();
  await page.evaluate(()=>window.demote());
  await expect(page.getByRole('alert')).toHaveText('Administrator access is required.');
  await expect(input).toHaveCount(0);
});
