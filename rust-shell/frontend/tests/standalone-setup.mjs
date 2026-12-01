// Browser and SMTP client fixtures run outside the disposable Sandstorm installation.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {createHash, X509Certificate} from 'node:crypto';
import {readFileSync} from 'node:fs';
import {chromium, expect} from '@playwright/test';
import {smtpFixture, textBody} from './smtp-harness.mjs';

const [control, origin, certificate] = process.argv.slice(2);
const {publicKey} = new X509Certificate(readFileSync(certificate));
const pin = createHash('sha256').update(publicKey.export({format:'der', type:'spki'})).digest('base64');
const browser = await chromium.launch({
  executablePath:process.env.CHROMIUM || '/usr/bin/chromium',
  args:['--no-sandbox', '--host-resolver-rules=MAP '+new URL(origin).hostname+' 127.0.0.1', '--ignore-certificate-errors-spki-list='+pin],
});
try {
  const smtp = await smtpFixture({});
  try {
    const token = execFileSync(control, ['admin-token', '--quiet'], {encoding:'utf8'}).trim();
    const page = await browser.newPage();
    await page.goto(origin+'/setup/token/'+token);
    await page.getByRole('button', {name:'Begin setup'}).click();
    await page.getByLabel('Configure provider').selectOption('email');
    await page.getByLabel('SMTP hostname').fill('127.0.0.1');
    await page.getByLabel('SMTP port').fill(String(smtp.port));
    await page.getByLabel('Sender email address').fill('sandstorm@example.test');
    await page.getByRole('button', {name:'Enable Email sign-in'}).click();
    await page.getByRole('link', {name:'Sign in to Sandstorm'}).click();
    await page.getByLabel('Email address').fill('operator@example.test');
    await page.getByRole('button', {name:'Send sign-in code'}).click();
    const input = page.getByLabel('One-time code');
    await expect(input).toBeVisible();
    assert.equal(smtp.messages.length, 1);
    const link = new URL(textBody(smtp.messages[0].raw).match(/https:\/\/[^\s]+/)[0]);
    const code = new URLSearchParams(link.hash.slice(1)).get('code');
    assert.equal(link.origin, origin);
    assert.match(code, /^[a-zA-Z0-9]{12}$/);
    await input.fill(code);
    await page.getByRole('button', {name:'Sign in', exact:true}).click();
    await page.getByRole('button', {name:/Grant administrator access to/}).click();
    await expect(page).toHaveURL(origin+'/account');
    console.log('Verified fresh administrator setup using email sign-in without Meteor.');
  } finally { await smtp.close(); }
} finally { await browser.close(); }
