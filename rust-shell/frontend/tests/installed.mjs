// Invoked by tests/run-local.sh after it starts a disposable packaged server.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {test, before, after} from 'node:test';
import {chromium, expect} from '@playwright/test';
import recoveryCases from './recovery-cases.cjs';
import {assertTestInstallation, seedTestPackage} from './installed-fixture.mjs';
import {closeMongo, mongoValue, prepareRecovery, runRecovery} from './recovery.mjs';
import {verifyGrainSessions} from './installed-grain.mjs';

const directory = process.env.SANDSTORM_DIR;
const origin = process.env.LAUNCH_URL;
let browser;
before(async () => {
  await assertTestInstallation(directory);
  assert.equal(origin, 'http://local.sandstorm.io:9000');
  browser = await chromium.launch({
    executablePath: process.env.CHROMIUM || '/usr/bin/chromium',
    args: ['--host-resolver-rules=MAP local.sandstorm.io 127.0.0.1,MAP *.local.sandstorm.io 127.0.0.1'],
  });
});
after(async () => { await Promise.all([browser?.close(), closeMongo()]); });

async function withPage(account, run) {
  const context = await browser.newContext();
  context.setDefaultTimeout(30000);
  try {
    const page = await context.newPage();
    await page.goto(origin);
    await page.waitForFunction(() => window.Meteor?.status().connected && !Meteor.loggingIn());
    if (account) {
      await page.evaluate(({name, admin}) => new Promise((resolve, reject) => {
        const profile = {name, pronoun:'robot', handle:'_' + name.toLowerCase().replace(/[^a-z0-9_]+/g, '_')};
        Package['accounts-base'].Accounts.callLoginMethod({
          methodName:'createDevAccount', methodArguments:[name, admin, profile, name + '@example.com'],
          userCallback: error => error ? reject(new Error(error.reason || error.message)) : resolve(),
        });
      }), account);
      await page.goto(origin + '/apps');
      await page.locator('.app-list').waitFor();
    }
    return await run(page);
  } finally {
    await context.close();
  }
}
const account = () => ({name: randomUUID().replaceAll('-', ''), admin: false});

async function openTestGrain(page, title = "Installed test grain") {
  const {packageId, manifest} = await seedTestPackage(directory, mongoValue);
  const id = await page.evaluate(async ({packageId, command, title}) => {
    await Meteor.callAsync('addUserActions', packageId);
    return Meteor.callAsync('newGrain', packageId, command, title);
  }, {packageId, command: manifest.actions[0].command, title});
  assert.ok(id);
  await page.goto(origin + '/grain/' + id);
  await expect(page.frameLocator('#grain-frame-' + id).locator('#do-test-system-api')).toBeVisible({timeout:45000});
  return id;
}

async function checkMethods(page, names) {
  for (const name of names) {
    const result = await page.evaluate(async name => {
      try {
        return await Meteor.callAsync(name);
      } catch (error) {
        throw new Error(name + ': ' + (error.reason || error.message || error));
      }
    }, name);
    assert.equal(result, true, name);
  }
}

if (process.env.RUN_RUST_RECOVERY === '1') {
  test('Installed recovery: ' + (process.env.RUST_RECOVERY_CASE || 'default'), async () => {
    const keys = await prepareRecovery(directory);
    const setup = await withPage({name:'Alice Dev Admin', admin:true}, async page => {
      const grain = recoveryCases.needsTestGrain(process.env.RUST_RECOVERY_CASE)
        ? await openTestGrain(page) : undefined;
      const token = await page.evaluate(async keys => {
        await Meteor.callAsync('setTlsKeys', null, keys);
        return localStorage.getItem('Meteor.loginToken');
      }, keys);
      return {grain, token};
    });
    await browser.close();
    browser = undefined;
    await runRecovery(directory, process.env.SANDSTORM_TEST_BUNDLE, setup.grain, setup.token, keys);
  });
} else {
  test('Installed authentication, credential linking and profile bridge', {timeout:120000}, () =>
    withPage(account(), page => checkMethods(page, [
      'testRustOAuth', 'testRegressionOidcSigninAndIndexMigration', 'testRustProfile',
      'testRegressionEmailCredentialLinkAwaitsFailure', 'testRustGrainQueries',
      'testRustGrainReadiness', 'testRustInstallPermissions',
    ])));
  // These Nightwatch cases exercise shared server methods via the Meteor
  // bridge. They belong in the dual-shell suite, never the Node-free run.
  for (const name of [
    'AccountSuspensionAndDeletion', 'LdapQuotaReturnValue', 'EmailTokenCreationAndLogin',
    'AdminMethods', 'SetupSessionClear', 'ReplicaMigrationCoordination', 'Notifications',
    'OrganizationMembershipAndLoginValidation', 'PaymentMethods', 'PaymentWebhooksAndMailchimp',
    'ScheduledJobsPublication', 'TransferMethods', 'TransferRoutes', 'TransferDownloader',
  ]) {
    const method = 'testRegression' + name;
    test('Installed server method ' + method, {timeout:60000}, () =>
      withPage(null, page => checkMethods(page, [method])));
  }
  test('Installed Meteor translation helpers', () => withPage(null, async page => {
    const result = await page.evaluate(() => window.testI18nHelpers.runTapi18nRegression());
    assert.equal(result.success, true, result.failures.join('\n'));
  }));
  test('Installed backend restore lifecycle', {timeout:120000}, () =>
    withPage(account(), async page => {
      const grain = await openTestGrain(page);
      assert.equal(await page.evaluate(id => Meteor.callAsync('testBackupRestoreLifecycle', id), grain), true);
    }));
  test('Installed Mongo observation and persistence', {timeout:120000}, () =>
    withPage(null, page => checkMethods(page, ['testRegressionRustShellObservation', 'testRegressionRustShellPersistence'])));
  test('Installed grain sessions, sharing, Powerbox and management', {timeout:240000}, () =>
    withPage(account(), async page => {
      const provider = await openTestGrain(page, 'Installed Powerbox provider');
      const requester = await openTestGrain(page);
      await verifyGrainSessions(page, requester, provider);
    }));
}
