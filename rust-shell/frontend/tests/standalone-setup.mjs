// Browser and SMTP client fixtures run outside the disposable Sandstorm installation.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {createHash, X509Certificate} from 'node:crypto';
import {readFileSync} from 'node:fs';
import {chromium, expect} from '@playwright/test';
import {rpcSession, serveProbe} from './harness.mjs';
import {verifyAdmin} from './standalone-admin.mjs';
import {verifyConfigurationDenied} from './standalone-admin-config.mjs';
import {signedSmtpFixture, textBody} from './smtp-harness.mjs';

const [control, origin, certificate, relayKey] = process.argv.slice(2);
const {publicKey} = new X509Certificate(readFileSync(certificate));
const pin = createHash('sha256').update(publicKey.export({format:'der', type:'spki'})).digest('base64');
const browser = await chromium.launch({
  executablePath:process.env.CHROMIUM || '/usr/bin/chromium',
  args:['--no-sandbox', `--host-resolver-rules=MAP ${new URL(origin).hostname} 127.0.0.1, MAP *.${new URL(origin).hostname} 127.0.0.1`, '--ignore-certificate-errors-spki-list='+pin],
});
function latestCode(smtp) {
  const link = new URL(textBody(smtp.messages.at(-1).raw).match(/https:\/\/[^\s]+/)[0]);
  const code = new URLSearchParams(link.hash.slice(1)).get('code');
  assert.equal(link.origin, origin);
  assert.match(code, /^[a-zA-Z0-9]{12}$/);
  return code;
}

async function signIn(page, smtp, address) {
  const before = smtp.messages.length;
  await page.getByLabel('Email address').fill(address);
  await page.getByRole('button', {name:'Send sign-in code'}).click();
  const input = page.getByLabel('One-time code');
  await expect(input).toBeVisible();
  assert.equal(smtp.messages.length, before + 1);
  const code = latestCode(smtp);
  await input.fill(code);
  await page.getByRole('button', {name:'Sign in', exact:true}).click();
}

async function verifyProviderSignOut(page, smtp) {
  const member = await browser.newPage();
  try {
    await member.goto(origin + '/login');
    await signIn(member, smtp, 'invitee@example.test');
    await expect(member).toHaveURL(origin + '/grains');
    await page.goto(origin + '/admin/login');
    const trigger = page.getByRole('button', {name:'Sign out Passwordless email users'});
    const dialog = page.getByRole('dialog', {name:'Sign out Passwordless email users?'});
    await trigger.click();
    await expect(dialog).toContainText('includes your account');
    await dialog.getByRole('button', {name:'Cancel'}).click();
    for (const client of [member, page]) {
      assert.ok((await rpcSession(client.context(), origin)).account);
    }

    await trigger.click();
    await dialog.getByRole('button', {name:'Sign out users'}).click();
    await expect(page.getByRole('link', {name:'Sign in to administer Sandstorm'})).toBeVisible({timeout:15000});
    for (const client of [member, page]) {
      assert.equal((await rpcSession(client.context(), origin)).account, null);
    }
  } finally {
    await member.close();
  }
}

async function verifyCredentialLink(page, smtp) {
  const address = 'unused@example.test';
  const unused = await browser.newPage();
  try {
    await unused.goto(origin + '/login');
    await signIn(unused, smtp, address);
    await expect(unused).toHaveURL(origin + '/grains');
    const original = (await rpcSession(unused.context(), origin)).account.key;
    const owner = (await rpcSession(page.context(), origin)).account.key;
    assert.notEqual(owner, original);

    await page.goto(origin + '/account');
    await page.getByLabel('Add an email address').fill(address);
    await page.getByLabel('Allow this email to log in').check();
    const before = smtp.messages.length;
    await page.getByRole('button', {name:'Send verification code'}).click();
    const field = page.getByLabel('Verification code for ' + address);
    await expect(field).toBeVisible();
    assert.equal(smtp.messages.length, before + 1);
    await field.fill(latestCode(smtp));
    await page.getByRole('button', {name:'Verify email', exact:true}).click();
    const login = page.getByRole('listitem').filter({hasText:'unused'}).getByLabel('Allow login');
    await expect(login).toBeChecked();
    assert.equal((await rpcSession(unused.context(), origin)).account, null);

    await unused.goto(origin + '/login');
    await signIn(unused, smtp, address);
    await expect(unused).toHaveURL(origin + '/grains');
    assert.equal((await rpcSession(unused.context(), origin)).account.key, owner);
    await login.click();
    await expect(login).not.toBeChecked();
    const denied = await browser.newPage();
    try {
      await denied.goto(origin + '/login');
      await signIn(denied, smtp, address);
      await expect(denied.getByRole('alert')).toContainText('not allowed to sign in');
      assert.equal((await rpcSession(denied.context(), origin)).account, null);
    } finally { await denied.close(); }
  } finally { await unused.close(); }
}

try {
  const smtp = await signedSmtpFixture(certificate, relayKey);
  smtp.startTls = true;
  try {
    const token = execFileSync(control, ['admin-token', '--quiet'], {encoding:'utf8'}).trim();
    const context = await browser.newContext();
    const page = await context.newPage();
    await page.goto(origin+'/setup/token/'+token);
    await page.getByRole('button', {name:'Begin setup'}).click();
    await page.getByLabel('Configure provider').selectOption('email');
    await page.getByText('Setup diagnostics', {exact:true}).click();
    await expect(page.getByLabel('Server log')).toContainText('Starting');
    await page.getByText('Setup diagnostics', {exact:true}).click();
    const setupSession = (await page.context().cookies(origin)).find(c => c.name === '__Host-sandstorm-setup').value;
    await page.getByLabel('SMTP hostname').fill('127.0.0.1');
    await page.getByLabel('SMTP port').fill(String(smtp.port));
    await page.getByLabel('SMTP connection security').selectOption('starttls');
    await page.getByLabel('Additional trusted CA certificates').fill(smtp.caPem);
    await page.getByLabel('SMTP username').fill('fixture');
    await page.getByLabel('SMTP password').fill('password');
    await page.getByLabel('Sender email address').fill('sandstorm@example.test');
    await page.getByRole('button', {name:'Enable Email sign-in'}).click();
    await page.getByRole('link', {name:'Sign in to Sandstorm'}).click();
    await signIn(page, smtp, 'operator@example.test');
    assert.ok(smtp.authentications > 0);
    await page.getByRole('button', {name:/Grant administrator access to/}).click();
    await expect(page).toHaveURL(origin+'/account');
    const logStatus = await page.evaluate(async token => (await fetch('/admin/status/log/tail', {
      method:'POST', credentials:'omit', body:new URLSearchParams({setup_token:token}),
    })).status, setupSession);
    assert.equal(logStatus, 403, 'Claiming the administrator account consumes setup access to the log');
    console.log('Verified fresh administrator setup using email sign-in without Meteor.');
    await page.getByRole('link', {name:'Invite users'}).click();
    await expect(page).toHaveURL(origin+'/admin/users/invite');
    await page.getByRole('button', {name:'Create invitation link'}).click();
    const field = page.getByLabel('Invitation link');
    await expect(field).toBeVisible();
    const invitation = await field.inputValue();
    const addresses = page.getByLabel('Recipients (one address per line)');
    await addresses.fill('mail-invitee@example.test\n\nextra@example.test\nunavailable@example.test\nlater@example.test');
    await page.getByLabel('Subject').fill('Join our server');
    await page.getByLabel('Message', {exact:true}).fill('Your personal invitation is $KEY');
    const count = smtp.messages.length;
    await page.getByRole('button', {name:'Send invitations'}).click();
    await expect(page.getByRole('alert')).toContainText('unavailable@example.test');
    await expect(addresses).toHaveValue('unavailable@example.test\nlater@example.test');
    await expect(page.getByText('2 invitations accepted by the mail relay.')).toBeVisible();
    assert.equal(smtp.messages.length, count + 2);
    assert.equal(smtp.rejectedRecipients, 1);
    const links = ['mail-invitee@example.test', 'extra@example.test'].map((address, i) => {
      const {raw, sender, recipients} = smtp.messages[count + i];
      assert.equal(sender, 'sandstorm@example.test');
      assert.deepEqual(recipients, [address]);
      const headers = raw.split('\r\n\r\n')[0].split('\r\n');
      assert.ok(headers.includes('To: ' + address));
      assert.ok(headers.includes('Subject: Join our server'));
      assert.match(raw, /^From: .*<sandstorm@example\.test>\r?$/m);
      const body = textBody(raw).trim();
      const link = body.split(' ').at(-1);
      assert.equal(body, 'Your personal invitation is ' + link);
      assert.ok(link.startsWith(origin + '/signup/'));
      return link;
    });
    assert.equal(new Set([invitation, ...links]).size, 3);
    for (const [address, target, accepted] of [
      ['invitee@example.test', invitation, true],
      ['second@example.test', invitation, false],
      ['mail-invitee@example.test', links[0], true],
      ['extra@example.test', links[1], true],
    ]) {
      const guest = await browser.newPage();
      await guest.goto(target);
      await guest.getByRole('link', {name:'Sign in to accept this invitation'}).click();
      await signIn(guest, smtp, address);
      await expect(guest).toHaveURL(target);
      await guest.getByRole('button', {name:'Accept invitation'}).click();
      await expect(accepted ? guest.getByText('Your account has access.') : guest.getByRole('alert')).toHaveText(
        accepted ? 'Your account has access.' : 'This invitation is invalid or has already been used.');
      await guest.goto(origin+'/apps');
      if (accepted) await expect(guest.getByRole('button',{name:'Upload an SPK'})).toBeEnabled();
      else {
        await expect(guest.getByText('Only invited, non-demo accounts can upload apps.')).toBeVisible();
        await expect(guest.getByRole('button',{name:'Upload an SPK'})).toBeDisabled();
      }
      await guest.goto(origin+'/admin/users/invite');
      await expect(guest.getByText('Administrator access is required.')).toBeVisible();
      if (address === 'second@example.test') {
        await verifyConfigurationDenied(guest, origin);
        await guest.goto(origin+'/admin/users');
        await expect(guest.getByRole('alert')).toHaveText('Administrator access is required.');
        await page.goto(origin+'/account');
        await page.getByRole('link', {name:'Manage users'}).click();
        const visitors = page.getByRole('checkbox',{name:/Visitors/});
        await visitors.check();
        await page.getByRole('button',{name:'Last active',exact:true}).click();
        await expect(page.getByRole('columnheader',{name:'Last active'})).toHaveAttribute('aria-sort','descending');
        await page.getByLabel('Search users').fill('email second@example.test');
        await page.getByRole('button',{name:'Search',exact:true}).click();
        await expect(page.getByRole('cell',{name:'Visitor',exact:true})).toBeVisible();
        await visitors.uncheck();
        await expect(page.getByText('No matching accounts.')).toBeVisible();
        await visitors.check();
        await page.locator('tbody a').filter({hasText:'second'}).click();
        await expect(page.getByRole('heading',{name:'Credentials',exact:true})).toBeVisible();
        await expect(page.getByRole('link',{name:'second@example.test',exact:true})).toHaveAttribute('href','mailto:second@example.test');
        await expect(page.getByRole('cell',{name:'Login credential',exact:true})).toBeVisible();
        await guest.goto(page.url());
        await expect(guest.getByRole('alert')).toHaveText('Administrator access is required.');
        const role = page.getByLabel('Direct access');
        await role.selectOption({label:'Administrator'});
        await page.getByRole('button',{name:'Save access'}).click();
        await expect(page.getByRole('status').filter({hasText:'Access updated.'})).toBeVisible();
        await guest.goto(origin+'/admin/users');
        await expect(guest.getByRole('columnheader',{name:'Account',exact:true})).toBeVisible();
        // Both browsers inspect the same account. Only the other admin can edit it.
        await guest.goto(page.url());
        await expect(guest.getByText('Direct access: Administrator (your account)')).toBeVisible();
        await expect(guest.getByRole('button',{name:'Save access'})).toHaveCount(0);
        await serveProbe(guest, './admin-config-denial-probe.ts', 'admin-self-probe.js');
        await guest.evaluate(async () => {
          const probe = await import('/admin-self-probe.js');
          await probe.verifySelfDemotionDenied(location.pathname.split('/').at(-1));
        });
        await guest.goto(origin+'/admin/users');
        await expect(guest.getByRole('columnheader',{name:'Account',exact:true})).toBeVisible();
        await role.selectOption({label:'No direct grant'});
        await page.getByRole('button',{name:'Save access'}).click();
        await expect(page.getByRole('button',{name:'Save access'})).toBeDisabled();
        await expect(page.getByRole('status').filter({hasText:'Access updated.'})).toBeVisible();
        await guest.getByRole('button',{name:'Search',exact:true}).click();
        await expect(guest.getByRole('alert')).toHaveText('Administrator access is required.');
        page.once('dialog', dialog=>dialog.accept());
        await page.getByRole('button',{name:'Suspend account',exact:true}).click();
        await expect(page.getByRole('button',{name:'Reactivate account',exact:true})).toBeVisible();
        await guest.goto(origin+'/account');
        await expect(guest.getByRole('link',{name:'Sign in with Sandstorm',exact:true}).last()).toBeVisible();
        const detailUrl = page.url();
        const beforeSchedule = smtp.messages.length;
        page.once('dialog', dialog=>dialog.accept());
        await page.getByRole('button',{name:'Schedule account deletion',exact:true}).click();
        await expect(page.getByText(/Eligible for deletion after/)).toBeVisible();
        const eligible = Date.parse(await page.locator('time[datetime]').getAttribute('datetime'));
        assert.ok(Math.abs(eligible - Date.now() - 7*86400000) < 60000);
        await expect(page.getByText(/Deletion requested by/).getByRole('link')).toHaveAttribute('href',/^\/admin\/users\/[a-zA-Z0-9_-]+$/);
        await expect.poll(()=>smtp.messages.length).toBe(beforeSchedule+1);
        const deletionEmail = smtp.messages[beforeSchedule].raw;
        assert.match(deletionEmail,/^To: operator@example\.test\r?$/m);
        assert.match(deletionEmail.replace(/\r\n[ \t]+/g,' '),/Subject: Account for second@example\.test on .* will be deleted in 7 days/);
        assert.ok(textBody(deletionEmail).includes(detailUrl));
        await page.goto(detailUrl);
        await page.getByRole('button',{name:'Cancel deletion and reactivate',exact:true}).click();
        await expect(page.getByText(/Eligible for deletion after/)).toHaveCount(0);
        await expect(page.getByRole('button',{name:'Suspend account',exact:true})).toBeVisible();
        await guest.goto(origin+'/login');
        await signIn(guest,smtp,address);
        await guest.waitForURL(origin+'/grains');
        console.log('Verified directory access, account search, promotion and demotion on a signed-in account.');
      }
      await guest.close();
    }
    const otherBrowser = await browser.newPage();
    try {
      await otherBrowser.goto(origin + '/login');
      await signIn(otherBrowser, smtp, 'operator@example.test');
      await expect(otherBrowser).toHaveURL(origin + '/grains');
      assert.equal(!!(await rpcSession(otherBrowser.context(), origin)).account, true);
      await page.goto(origin + '/account');
      await page.getByRole('button', {name:'Log out all other sessions', exact:true}).click();
      await expect(page.getByRole('status').filter({hasText:'Logged out all other sessions.'})).toBeVisible();
      assert.equal(!!(await rpcSession(otherBrowser.context(), origin)).account, false);
      assert.equal(!!(await rpcSession(page.context(), origin)).account, true);
      console.log('Verified that signing out other sessions preserves the initiating browser.');
    } finally {
      await otherBrowser.close();
    }
    await verifyCredentialLink(page, smtp);
    await verifyAdmin(page, origin, smtp, certificate);
    await verifyProviderSignOut(page, smtp);
    console.log('Verified administrator invitation creation, signed-out return, redemption and rejection of reuse.');
  } finally { await smtp.close(); }
} finally { await browser.close(); }
