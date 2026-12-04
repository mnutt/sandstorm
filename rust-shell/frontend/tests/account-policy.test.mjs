import assert from 'node:assert/strict';
import {test} from 'node:test';
import {mkdtemp,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {chromium,expect} from '@playwright/test';
import {createServer} from 'vite';
import {availablePort} from './harness.mjs';

test('policy agreement can be the only profile change, and a missing presentation endpoint permits profile edits', {timeout:90000}, async t=>{
  const root=fileURLToPath(new URL('..',import.meta.url));
  const cacheDir=await mkdtemp(join(tmpdir(),'sandstorm-profile-policy-'));
  t.after(()=>rm(cacheDir,{recursive:true,force:true}));
  const port=await availablePort();
  const vite=await createServer({root,cacheDir,logLevel:'error',server:{host:'127.0.0.1',port,
    fs:{allow:[root,cacheDir]},hmr:false}});
  t.after(()=>vite.close());
  await vite.listen();
  const browser=await chromium.launch({executablePath:process.env.CHROMIUM || '/usr/bin/chromium'});
  t.after(()=>browser.close());
  const page=await browser.newPage();
  const original={name:'Alice',handle:'alice',pronoun:'neutral'};
  let profile={...original};
  let policy={termsUrl:'/terms',needsPolicyAgreement:true};
  let unavailable=false;
  const writes=[];
  const origin='http://127.0.0.1:'+port;
  await page.route(origin+'/fixture/account', route=>route.fulfill({contentType:'text/html',
    body:'<!doctype html><body><script type="module" src="/tests/account-policy-fixture.js"></script></body>'}));
  await page.route(origin+'/api/shell-configuration', route=>unavailable ? route.fulfill({status:503,body:''}) : route.fulfill({json:policy}));
  await page.route(origin+'/fixture/profile', async route=>{
    if(route.request().method()==='POST'){
      profile=JSON.parse(route.request().postData());
      writes.push(profile);
      policy={...policy,needsPolicyAgreement:false};
    }
    await route.fulfill({json:profile});
  });
  await page.goto(origin+'/fixture/account');
  const agreement=page.getByRole('checkbox',{name:/I agree/});
  const save=page.getByRole('button',{name:'Save profile',exact:true});
  await expect(agreement).toBeVisible();
  await expect(save).toBeDisabled();
  await agreement.check();
  await expect(save).toBeEnabled();
  // Previously checked terms do not authorize a changed policy.
  policy={...policy,termsUrl:'/new-terms'};
  await page.evaluate(()=>window.dispatchEvent(new Event('sandstorm-configuration-changed')));
  await expect(agreement).not.toBeChecked();
  await expect(save).toBeDisabled();
  await agreement.check();
  await save.click();
  await expect(agreement).toHaveCount(0);
  await expect(save).toBeDisabled();
  assert.deepEqual(writes,[original]);

  unavailable=true;
  await page.reload();
  await page.getByLabel('Display name',{exact:true}).fill('Alice updated');
  await expect(save).toBeEnabled();
  await save.click();
  await expect.poll(()=>writes.length).toBe(2);
  assert.deepEqual(writes[1],{...original,name:'Alice updated'});
  await page.reload();
  await expect(page.getByLabel('Display name',{exact:true})).toHaveValue('Alice updated');
});
