// Invoked by tests/release-gates/upgrade-from-308.sh --rust-ui.
import {chromium, expect} from '@playwright/test';
import {readFile, writeFile} from 'node:fs/promises';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {assertTestInstallation, unpackTestPackage} from './installed-fixture.mjs';

const [, , phase, directory, port] = process.argv;
await assertTestInstallation(directory);
const fixture = join(directory, 'fixture.json');
const load = async path => JSON.parse(await readFile(path, 'utf8'));

if (phase === 'prepare') {
  const app = process.env.SANDSTORM_METEOR_TESTAPP_PATH ||
    fileURLToPath(new URL('../../../build/dev/packages/meteor-testapp.spk', import.meta.url));
  const {packageId, appId, manifest} = await unpackTestPackage(directory, app);
  await writeFile(fixture, JSON.stringify({_id:packageId, appId, manifest, status:'ready'}));
} else {
  const browser = await chromium.launch({
    executablePath:process.env.CHROMIUM || '/usr/bin/chromium',
    args:['--host-resolver-rules=MAP local.sandstorm.io 127.0.0.1,MAP *.local.sandstorm.io 127.0.0.1'],
  });
  const page = await browser.newPage();
  try {
    if (phase === 'create') {
      const origin = 'http://local.sandstorm.io:' + port;
      await page.goto(origin + '/apps');
      await page.waitForFunction(() => window.Meteor?.status().connected && !Meteor.loggingIn());
      await page.evaluate(() => {
        // Build 308's fast login generates an invalid handle for names containing spaces.
        const profile = {name:'Upgrade Bob', handle:'upgrade_bob', pronoun:'robot'};
        return new Promise((resolve, reject) => Accounts.callLoginMethod({
          methodName:'createDevAccount',
          methodArguments:['Bob Dev User', false, profile, 'bob@example.test'],
          userCallback:error => error ? reject(new Error('createDevAccount ' + error.message)) : resolve(),
        }));
      });
      // Meteor first logs into the credential, then switches to the account.
      await page.locator('.app-list').waitFor();
      const grain = await page.evaluate(async pkg => {
        const call = (method, ...args) => new Promise((resolve, reject) =>
          Meteor.call(method, ...args, (error, result) =>
            error ? reject(new Error(method + ' ' + error.message)) : resolve(result)));
        await call('addUserActions', pkg._id);
        return call('newGrain', pkg._id, pkg.manifest.actions[0].command, 'Upgrade test');
      }, await load(fixture));
      await page.goto(origin + '/grain/' + grain);
      await expect(page.frameLocator('.grain-frame').locator('#name')).toContainText('Upgrade Bob', {timeout:60000});
    } else if (phase === 'verify') {
      const {grainId, profileName, devName} = await load(join(directory, 'build-308-state.json'));
      expect(devName).toBe('Bob Dev User');
      expect(profileName).toBe('Upgrade Bob');
      const origin = 'http://sandstorm.localhost:' + port;
      await expect.poll(async () => {
        try {
          const response = await page.request.get('http://127.0.0.1:' + port + '/healthz', {
            headers:{Host:new URL(origin).host},
          });
          return response.ok();
        } catch { return false; }
      }, {timeout:60000}).toBe(true);
      await page.goto(origin + '/login');
      await page.getByRole('button', {name:'Bob', exact:true}).click();
      await expect(page.locator('.account-name')).toContainText(profileName);
      const url = origin + '/grain/' + grainId;
      await page.goto(url);
      const app = page.frameLocator('.frame-stage iframe:visible');
      await expect(app.locator('#name')).toContainText(profileName, {timeout:60000});
      await expect(app.locator('#serverRuntime')).toContainText('classic');
      await expect(page).toHaveURL(url);
      console.log('Verified build-308 grain and profile in standalone Rust');
    } else throw new Error('Unknown upgrade phase');
  } catch (error) {
    for (const frame of page.frames()) {
      console.error(await frame.locator('body').innerText({timeout:1000}).catch(() => 'Frame unavailable'));
    }
    throw error;
  } finally {
    await browser.close();
  }
}
