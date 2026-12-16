// Mail delivery through the same mailbox package as tests/apps/roundcube.js.
import assert from 'node:assert/strict';
import {createRequire} from 'node:module';
import {expect} from '@playwright/test';
import {incomingMailFixture, smtpFixture} from './smtp-harness.mjs';

const requireShell = createRequire(new URL('../../../shell/package.json', import.meta.url));
const {simpleParser} = requireShell('mailparser');
const packageId = '373a821a7a9cde5b13258922046fe217';
const appId = '0qhha1v9ne1p42s5jw7r6qq6rt5tcx80zpg1f5ptsg7ryr4hws1h';
const fixtureUrl = 'https://dl.sandstorm.org/testapps/roundcube-6.spk';

export async function verifyRoundcube(page, origin, directory, mongo, certChain) {
  await page.goto(origin + '/login');
  await page.getByRole('button', {name:'Alice (admin)', exact:true}).click();
  await expect(page.locator('.account-name')).toHaveText(/Alice/);
  await page.goto(origin + '/install/' + packageId + '?url=' + encodeURIComponent(fixtureUrl));
  await page.getByRole('button', {name:'Download app', exact:true}).click();
  await page.getByRole('button', {name:'Install app', exact:true}).click({timeout:60000});
  await page.getByRole('button', {name:'Open app', exact:true}).click();
  await expect(page).toHaveURL(origin + '/apps/' + appId);
  await page.getByRole('button', {name:'New grain', exact:true}).click();
  const title = 'New Roundcube Mailbox';
  await expect(page.getByLabel('Grain title')).toHaveValue(title);
  await page.getByRole('button', {name:'Create grain', exact:true}).click();
  await page.waitForURL(/\/grain\/[^/]+$/);
  await expect(page.locator('.grain-title h2')).toHaveText(title);
  const mailbox = page.frameLocator('.frame-stage iframe:visible');
  await mailbox.locator('.button-settings').waitFor({timeout:60000});
  // Roundcube ignores toolbar clicks during the initial inbox request.
  await expect.poll(() => mailbox.locator('body').evaluate(() => !!window.rcmail && !window.rcmail.busy)).toBe(true);
  await mailbox.locator('.button-settings').click();
  await mailbox.locator('#settings-tabs .identities > a').click();
  const identity = await mailbox.locator('#identities-table #rcmrow2 .mail').innerText();
  const address = identity.match(/[a-z0-9]+@local\.sandstorm\.io\b/i)?.[0];
  assert.ok(address, 'Expected a grain email address in the mailbox identity');
  const incoming = incomingMailFixture(certChain);
  const sender = 'test@example.com';
  const subject = 'Hello world email';
  const text = 'Hello world!';
  try {
    await incoming.sendMail({from:sender, to:address, subject, text, html:'<b>Hello world!</b>'});
  } finally {
    incoming.close();
  }
  await mailbox.locator('#toplogo').click();
  const firstSubject = mailbox.locator('#messagelist tbody tr .subject').first();
  await expect(async () => {
    await mailbox.locator('.mailbox.inbox > a').click({timeout:2000});
    await expect(firstSubject).toContainText(subject, {timeout:1500});
  }).toPass({timeout:30000});

  const smtp = await smtpFixture({});
  try {
    await mongo(directory, `db.settings.replaceOne({_id:"smtpConfig"},{_id:"smtpConfig",value:{
      hostname:"127.0.0.1",port:${smtp.port},returnAddress:"sandstorm@example.test"}},{upsert:true})`);
    await mailbox.locator('.compose').click();
    const from = mailbox.locator('#_from');
    // The test admin's profile address is unverified. Send as the mailbox itself.
    const label = await from.locator('option').filter({hasText:address}).innerText();
    await from.selectOption({label});
    await mailbox.locator('#_to').fill(sender);
    await mailbox.locator('#compose-subject').fill('Hello world response');
    await mailbox.locator('#composebody').fill(text);
    await mailbox.locator('.send').click();
    await expect.poll(() => smtp.messages.length, {timeout:30000}).toBe(1);
    const mail = await simpleParser(smtp.messages[0].raw);
    assert.equal(mail.from.value[0].address, address);
    assert.equal(mail.to.value[0].address, sender);
    assert.equal(mail.subject, 'Hello world response');
    // This version of Roundcube appends a line containing a single dot.
    assert.equal(mail.text, text + '\n.\n');
  } finally {
    await smtp.close();
  }
}
