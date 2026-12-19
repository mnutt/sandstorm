import assert from 'node:assert/strict';
import {expect} from '@playwright/test';
import {textBody} from './smtp-harness.mjs';

function deliveredCode(smtp, before, address, origin, path) {
  assert.equal(smtp.messages.length, before + 1);
  const {raw} = smtp.messages[before];
  assert.match(raw, /^From: "?Native SMTP test"? <sandstorm@example\.test>\r?$/m);
  assert.ok(raw.includes('To: ' + address));
  const body = textBody(raw);
  const url = new URL(body.match(/https:\/\/[^\s]+/)[0]);
  assert.equal(url.origin, origin);
  assert.equal(url.pathname, path);
  const code = new URLSearchParams(url.hash.slice(1)).get('code');
  assert.match(code, /^[a-zA-Z0-9]{12}$/);
  assert.equal(body.trim().split(/\s+/).at(-1), code);
  return {code, url};
}

async function requestLink(page, smtp, address) {
  const before = smtp.messages.length;
  await page.getByLabel('Add an email address').fill(address);
  await page.getByLabel('Allow this email to log in').check();
  await page.getByRole('button', {name:'Send verification code'}).click();
  const field = page.getByLabel('Verification code for ' + address);
  await expect(field).toBeVisible();
  const delivery = deliveredCode(smtp, before, address, new URL(page.url()).origin, '/account');
  await field.fill(delivery.code);
  return delivery;
}

function verify(page) {
  return page.getByRole('button', {name:'Verify email', exact:true}).click();
}

async function verifySingleUse(page, smtp, expire) {
  const address = 'single-use@example.test';
  await requestLink(page, smtp, address);
  await expire(address);
  await verify(page);
  await expect(page.getByRole('alert')).toContainText('Invalid authentication code');
  await expect(allowLogin(page, address)).toHaveCount(0);
  await page.getByRole('button', {name:'Cancel', exact:true}).click();

  // The original form and the link from the same email can both be open.
  const {url, code} = await requestLink(page, smtp, address);
  const tab = await page.context().newPage();
  try {
    await tab.goto(url.href);
    await expect(tab.getByLabel('Verification code for ' + address)).toHaveValue(code);
    await Promise.all([verify(page), verify(tab)]);
    const outcomes = await Promise.all([page, tab].map(async current => {
      const region = current.getByRole('region', {name:'Login methods'});
      await expect(region.getByRole('alert').or(allowLogin(current, address))).toBeVisible();
      return allowLogin(current, address).isVisible();
    }));
    assert.equal(outcomes.filter(Boolean).length, 1);
  } finally {
    await tab.close();
  }
  await page.reload();
  await expect(allowLogin(page, address)).toBeChecked();
}

function allowLogin(page, address) {
  return page.getByRole('listitem').filter({hasText:address}).getByLabel('Allow login');
}

// Use the installed email provider for the account.js multi-account linking flow.
export async function verifyAccountLinking(owner, origin, smtp, ownerEmail, expire) {
  const context = await owner.context().browser().newContext({ignoreHTTPSErrors:true});
  const other = await context.newPage();
  try {
    const address = 'second-account@example.test';
    await other.goto(origin + '/login');
    await other.getByLabel('Email address', {exact:true}).fill(address);
    const send = other.getByRole('button', {name:'Send sign-in code'});
    const field = other.getByLabel('One-time code');
    const before = smtp.messages.length;
    let first;
    for (let i = 0; i < 3; ++i) {
      await send.click();
      await expect(field).toBeVisible();
      const delivery = deliveredCode(smtp, before + i, address, origin, '/login');
      first ??= delivery;
      await other.getByRole('button', {name:'Change email'}).click();
    }
    await send.click();
    await expect(other.getByRole('alert')).toContainText('Three codes are pending');
    assert.equal(smtp.messages.length, before + 3);

    // The first delivery still works after the later requests.
    const {url, code} = first;
    await other.goto(url.href);
    await expect(field).toHaveValue(code);
    await field.fill('incorrect');
    const submit = other.getByRole('button', {name:'Sign in', exact:true});
    await submit.click();
    await expect(other.getByRole('alert')).toContainText('Invalid authentication code');
    await field.fill(' ' + code + ' ');
    await submit.click();
    await expect(other).toHaveURL(origin + '/grains');

    await other.goto(origin + '/account');
    await requestLink(other, smtp, ownerEmail);
    await verify(other);
    await expect(other.getByRole('alert')).toContainText('already logs into another account');
    await expect(allowLogin(other, ownerEmail)).toHaveCount(0);
    await other.getByRole('button', {name:'Cancel', exact:true}).click();

    await verifySingleUse(other, smtp, expire);
    const shared = 'shared-contact@example.test';
    await requestLink(other, smtp, shared);
    await verify(other);
    const login = allowLogin(other, shared);
    await expect(login).toBeChecked();
    await login.click();
    await expect(login).not.toBeChecked();

    await owner.goto(origin + '/account');
    await expect(allowLogin(owner, ownerEmail)).toBeChecked();
    await requestLink(owner, smtp, shared);
    await verify(owner);
    await expect(allowLogin(owner, shared)).toBeVisible();
    await expect(allowLogin(owner, shared)).not.toBeChecked();
    await other.reload();
    await expect(login).toBeVisible();
    await expect(login).not.toBeChecked();
  } finally {
    await context.close();
  }
}
