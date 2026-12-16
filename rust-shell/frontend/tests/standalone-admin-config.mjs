// Run with an authenticated administrator on the isolated bootstrap installation.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {expect} from '@playwright/test';
import {verifyGrainCreation} from './standalone-grain.mjs';
import {rpcSession, serveProbe} from './harness.mjs';

async function save(page, section) {
  const button = page.getByRole('button', {name:section === 'maintenance' ? 'Set message' : 'Save', exact:true});
  await button.click();
  await expect(page.getByText('Saved changes.', {exact:true})).toBeVisible();
  await expect(button).toBeDisabled();
}

async function withField(page, name, inspect) {
  // The hosting form hides this field when quotas are off. Expose it in the
  // draft and restore the checkbox before saving, preserving quota enforcement.
  const quota = page.locator('[name=quotaEnabled]');
  const reveal = name === 'billingPromptUrl' && !await quota.isChecked();
  if (reveal) await quota.check();
  try {
    const field = page.locator(`[name="${name}"]`);
    await expect(field).toBeVisible();
    return await inspect(field);
  } finally {
    if (reveal) await quota.uncheck();
  }
}

async function roundTrip(page, origin, section, name, change, whileSaved) {
  const url = origin + '/admin/' + section;
  await page.goto(url);
  if (name === 'emailDomain') {
    // Configure an inactive membership rule so no user's access changes.
    await expect(page.locator('[name=emailEnabled]')).not.toBeChecked();
    await expect(page.locator('[name=emailDomain]')).toBeEnabled();
  }
  const original = await withField(page, name, field => field.inputValue());
  const edited = change(original);
  assert.notEqual(original, edited);
  try {
    await withField(page, name, field => field.fill(edited));
    await save(page, section);
    await page.reload();
    await withField(page, name, field => expect(field).toHaveValue(edited));
    if (whileSaved) await whileSaved();
  } finally {
    await page.goto(url);
    const needsRestore = await withField(page, name, async field => {
      if (await field.inputValue() === original) return false;
      await field.fill(original);
      return true;
    });
    if (needsRestore) await save(page, section);
    await page.reload();
    await withField(page, name, field => expect(field).toHaveValue(original));
  }
}

async function signedOutRpcDenied(page) {
  const session = await rpcSession(page.context(), new URL(page.url()).origin);
  assert.equal(session.account, null);
  assert.equal(session.fixture, false);
}

export async function verifyConfiguration(page, origin) {
  const id = randomUUID();
  const market = origin + '/fixture-market/' + id;
  const second = await page.context().newPage();
  try {
    await second.goto(origin + '/admin/app-sources');
    await second.locator('[name=appMarketUrl]').fill(origin + '/stale-market/' + id);
    await roundTrip(page, origin, 'app-sources', 'appMarketUrl', () => market, async () => {
      await second.getByRole('button', {name:'Save', exact:true}).click();
      await expect(second.getByRole('alert')).toContainText('These settings changed');
      await second.getByRole('button', {name:'Reload settings'}).click();
      await expect(second.locator('[name=appMarketUrl]')).toHaveValue(market);
    });
  } finally {
    await second.close();
  }
  await roundTrip(page, origin, 'networking', 'ipBlacklist', original => {
    // Allow the loopback package fixture only during this disposable install test.
    return [...original.split('\n').filter(cidr => cidr && cidr !== '127.0.0.0/8'), '192.0.2.253/32'].join('\n');
  }, () => verifyGrainCreation(page, origin));
  await roundTrip(page, origin, 'organization', 'emailDomain', () => 'example.test', async () => {
    const membership = page.getByLabel('Email-token organization membership');
    const guests = page.getByLabel('Disallow guests');
    await expect(guests).not.toBeChecked();
    await membership.check();
    await guests.check();
    await save(page, 'organization');
    await page.reload();
    await expect(membership).toBeChecked();
    await expect(guests).toBeChecked();
    await guests.uncheck();
    await membership.uncheck();
    await save(page, 'organization');
  });
  await roundTrip(page, origin, 'hosting-management', 'billingPromptUrl', () => origin + '/fixture-quota/' + id);

  const viewer = await page.context().browser().newPage();
  const message = 'Configuration fixture ' + id;
  const title = 'Fixture server ' + id;
  const logo = page.getByRole('img', {name:'Current sign-in logo'});
  const visibleLogo = viewer.locator('img.login-logo');
  const banner = viewer.getByRole('region', {name:'Maintenance message'});
  const defaultLogo = await page.locator('.brand-logo').getAttribute('src');
  try {
    await roundTrip(page, origin, 'maintenance', 'adminAlert', () => message, async () => {
      await roundTrip(page, origin, 'personalization', 'serverTitle', () => title, async () => {
        // The bootstrap starts with the default logo. Preserve any preexisting
        // custom asset by failing before attempting an upload on such a server.
        await expect(logo).toHaveAttribute('src', defaultLogo);
        try {
          await page.locator('input[type=file]').setInputFiles({
            name:'config-fixture.png', mimeType:'image/png',
            buffer:Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGMQCZ0FAAGEAQSsjDORAAAAAElFTkSuQmCC', 'base64'),
          });
          await expect(page.getByText('Uploaded logo.', {exact:true})).toBeVisible();
          await page.reload();
          await expect(logo).toHaveAttribute('src', /^\/image-assets\//);
          const uploaded = await logo.getAttribute('src');
          await viewer.goto(origin + '/login');
          await expect(banner).toHaveText(message);
          await expect(viewer.getByRole('heading', {name:'Sign in to ' + title})).toBeVisible();
          await expect(visibleLogo).toHaveAttribute('src', uploaded);
          await expect.poll(() => visibleLogo.evaluate(img => img.naturalWidth)).toBe(1);
          await signedOutRpcDenied(viewer);
        } finally {
          await page.goto(origin + '/admin/personalization');
          await expect(logo).toBeVisible();
          if (await logo.getAttribute('src') !== defaultLogo) {
            await page.getByRole('button', {name:'Use default logo'}).click();
            await expect(page.getByText('Restored default logo.', {exact:true})).toBeVisible();
          }
          await expect(logo).toHaveAttribute('src', defaultLogo);
        }
      });
    });
    // The existing signed-out tab receives the restored settings without reloading.
    await expect(visibleLogo).toHaveAttribute('src', defaultLogo);
    await expect(viewer.getByRole('heading', {name:'Sign in to ' + title})).toHaveCount(0);
    await expect(banner.filter({hasText:message})).toHaveCount(0);
  } finally {
    await viewer.close();
  }
}

// Call while the bootstrap still holds a signed-in non-admin invitee page.
export async function verifyConfigurationDenied(member, origin) {
  const path = 'admin-config-denial-probe.js';
  await member.goto(origin + '/account');
  await serveProbe(member, './admin-config-denial-probe.ts', path);
  try {
    await member.evaluate(async path => (await import('/' + path)).verifyDenied(), path);
  } finally {
    await member.unroute('**/' + path);
  }
}
