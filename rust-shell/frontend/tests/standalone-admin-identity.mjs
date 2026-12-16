// The caller supplies the operator's page and the setup wizard's loopback SMTP sink.
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { expect } from '@playwright/test';
import { serveProbe } from './harness.mjs';
import { textBody } from './smtp-harness.mjs';

async function verifyNonAdmin(page, origin, smtp) {
  const guest = await page.context().browser().newPage();
  try {
    await guest.goto(origin + '/admin/email');
    await guest.getByRole('link', {name:'Sign in to administer Sandstorm'}).click();
    const address = 'identity-member@example.test';
    const beforeLogin = smtp.messages.length;
    await guest.getByLabel('Email address').fill(address);
    await guest.getByRole('button', {name:'Send sign-in code'}).click();
    await expect(guest.getByLabel('One-time code')).toBeVisible();
    assert.equal(smtp.messages.length, beforeLogin + 1);
    const mail = smtp.messages[beforeLogin];
    assert.ok(mail.accepted);
    assert.match(mail.raw, /^To: identity-member@example\.test\r?$/m);
    const link = new URL(textBody(mail.raw).match(/https:\/\/[^\s]+/)[0]);
    assert.equal(link.origin, origin);
    const code = new URLSearchParams(link.hash.slice(1)).get('code');
    assert.match(code, /^[a-zA-Z0-9]{12}$/);
    await guest.getByLabel('One-time code').fill(code);
    await guest.getByRole('button', {name:'Sign in', exact:true}).click();
    await expect(guest.getByRole('alert')).toHaveText('Administrator access is required.');
    await expect(guest.getByLabel('SMTP hostname')).toHaveCount(0);
    await guest.goto(origin + '/admin/login');
    await expect(guest.getByRole('alert')).toHaveText('Administrator access is required.');
    await expect(guest.getByRole('list', {name:'Login providers'})).toHaveCount(0);

    for (const section of ['stats', 'network-capabilities']) {
      await guest.goto(origin + '/admin/' + section);
      await expect(guest.getByRole('alert')).toHaveText('Administrator access is required.');
    }

    await serveProbe(guest, './admin-identity-probe.ts', 'admin-identity-probe.js');
    const beforeSend = smtp.messages.length;
    const denied = await guest.evaluate(async port =>
      (await import('/admin-identity-probe.js')).deniedIdentity(port), smtp.port);
    assert.deepEqual(denied, [true, true, true, true, true], 'read, save, disable, signOutProvider and testSend must each return permissionDenied');
    assert.equal(smtp.messages.length, beforeSend);
  } finally {
    await guest.close();
  }
}

async function verifyProviders(page, providers) {
  const github = providers.getByRole('listitem').filter({hasText:'GitHub'});
  const oidc = providers.getByRole('listitem').filter({hasText:'OpenID Connect'});
  const client = page.getByLabel('Client ID', {exact:true});
  const secret = page.getByLabel('Client secret', {exact:true});
  const alert = page.getByRole('alert');

  await github.getByRole('button', {name:'Configure GitHub'}).click();
  await client.fill('github-fixture');
  const enable = page.getByRole('button', {name:'Enable GitHub'});
  await enable.click();
  await expect(alert).toContainText('Complete the required provider fields');
  await expect(github).toContainText('Disabled');
  await secret.fill(randomUUID());
  await enable.click();
  await expect(github).toContainText('Enabled');
  await page.reload();
  await expect(github).toContainText('Enabled');
  await github.getByRole('button', {name:'Configure GitHub'}).click();
  await expect(client).toHaveValue('github-fixture');
  await expect(secret).toHaveValue('');
  await page.getByRole('button', {name:'Disable GitHub'}).click();
  await expect(github).toContainText('Disabled');

  await github.getByRole('button', {name:'Sign out GitHub users'}).click();
  const confirm = page.getByRole('dialog', {name:'Sign out GitHub users?'});
  await confirm.getByRole('button', {name:'Sign out users'}).click();
  await expect(page.getByRole('status').filter({hasText:'Signed out all accounts that can sign in with GitHub.'})).toBeVisible();

  await oidc.getByRole('button', {name:'Configure OpenID Connect'}).click();
  await client.fill('oidc-fixture');
  await secret.fill(randomUUID());
  await page.getByLabel('Issuer URL').fill('incomplete-issuer');
  await page.getByRole('button', {name:'Enable OpenID Connect'}).click();
  await expect(alert).toContainText('Could not discover a valid OpenID Connect provider');
  await page.reload();
  await expect(oidc).toContainText('Disabled');
  await expect(github).toContainText('Disabled');
}

export async function verifyIdentity(page, origin, smtp) {
  await page.goto(origin + '/admin/login');
  const providers = page.getByRole('list', {name:'Login providers'});
  await expect(providers.getByRole('listitem')).toHaveCount(6);
  await expect(providers.getByRole('listitem').filter({hasText:'Passwordless email'})).toContainText('Enabled');

  await verifyProviders(page, providers);

  await page.goto(origin + '/admin/email');
  const host = page.getByLabel('SMTP hostname');
  const sender = page.getByLabel('Return email address');
  const username = page.getByLabel('SMTP username');
  const password = page.getByLabel('SMTP password');
  const remove = page.getByLabel('Remove saved password');
  const recipient = page.getByLabel('Test recipient');
  const save = page.getByRole('button', {name:'Save configuration', exact:true});
  await expect(host).toHaveValue('127.0.0.1');
  await expect(page.getByLabel('SMTP port')).toHaveValue(String(smtp.port));
  await expect(page.getByLabel('SMTP connection security')).toHaveValue('starttls');
  await expect(page.getByLabel('Additional trusted CA certificates')).toHaveValue(/BEGIN CERTIFICATE/);
  await expect(username).toHaveValue('fixture');
  await expect(remove).toBeVisible();
  const originalSender = await sender.inputValue();
  const savedSender = 'identity-saved@example.test';
  const draftSender = 'identity-draft@example.test';
  const testRecipient = 'identity-recipient@example.test';
  const secret = randomUUID();
  const savedNotice = page.getByRole('status').filter({hasText:'Configuration saved.'});
  await serveProbe(page, './admin-identity-probe.ts', 'admin-identity-probe.js');

  try {
    await sender.fill(savedSender);
    await username.fill('identity-fixture');
    await password.fill(secret);
    await save.click();
    await expect(savedNotice).toBeVisible();
    await page.reload();
    await expect(sender).toHaveValue(savedSender);
    await expect(username).toHaveValue('identity-fixture');
    await expect(password).toHaveValue('');
    await expect(remove).toBeVisible();
    const readSmtp = () => page.evaluate(async value =>
      (await import('/admin-identity-probe.js')).savedSmtp(value), secret);
    const expected = {sender:savedSender, username:'identity-fixture', hasSecret:true, secretDisclosed:false};
    assert.deepEqual(await readSmtp(), expected);

    // The draft uses the relay's credentials while the stored configuration keeps its new password.
    await username.fill('fixture');
    await password.fill('password');
    await sender.fill(draftSender);
    await recipient.fill(testRecipient);
    const beforeTest = smtp.messages.length;
    await page.getByRole('button', {name:'Send test email', exact:true}).click();
    await expect(page.getByRole('status').filter({hasText:testRecipient})).toContainText('The relay accepted');
    assert.equal(smtp.messages.length, beforeTest + 1);
    const mail = smtp.messages[beforeTest];
    assert.ok(mail.accepted);
    const headers = mail.raw.split('\r\n\r\n')[0].replace(/\r\n[ \t]+/g, ' ');
    assert.match(headers, /^From: (?:.*<identity-draft@example\.test>|identity-draft@example\.test)\r?$/m);
    assert.match(headers, /^To: identity-recipient@example\.test\r?$/m);
    assert.match(headers, /^Subject: Sandstorm test email\r?$/m);
    await page.reload();
    await expect(sender).toHaveValue(savedSender);
    await expect(recipient).toHaveValue('');
    await expect(password).toHaveValue('');
    assert.deepEqual(await readSmtp(), expected);

    page.once('dialog', dialog => dialog.accept());
    await page.getByRole('button', {name:'Disable Outgoing email'}).click();
    await expect(page.getByText('No outgoing SMTP relay is saved.')).toBeVisible();
    await page.reload();
    await expect(host).toHaveValue('');
  } finally {
    // Later checks sign in by email using the original setup credentials.
    await page.goto(origin + '/admin/email');
    await host.fill('127.0.0.1');
    await expect(sender).toBeVisible();
    await username.fill('fixture');
    await password.fill('password');
    await sender.fill(originalSender);
    await save.click();
    await expect(savedNotice).toBeVisible();
  }

  await verifyNonAdmin(page, origin, smtp);
  console.log('Verified persisted identity settings, write-only SMTP credentials, draft test delivery and non-admin RPC denials.');
}
