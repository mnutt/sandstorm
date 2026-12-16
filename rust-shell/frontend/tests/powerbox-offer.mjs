// Exercise the original PowerboxTest app's copy/paste handoff across shells.
import {expect} from '@playwright/test';

const appId = 'ygpudg61w49gg0x1t2gw4p7q2q7us24gxsyr1as1hf0ezn2uycth';
const packageId = 'f855d3c96e18e785a3a734a49919ef18';
const fixture = 'https://dl.sandstorm.org/testapps/sandstorm-powerbox-test-app4.spk';

export async function powerboxOffer({page, origin, mainOrigin, meteorToken, isolatedProcess, directory}) {
  await page.goto(origin + '/install/' + packageId + '?url=' + encodeURIComponent(fixture));
  await page.getByRole('button', {name:'Download app', exact:true}).click();
  await page.getByRole('button', {name:'Install app', exact:true}).click({timeout:60000});
  await expect(page.getByRole('button', {name:'Open app'})).toBeVisible();

  // Rust handles offered UiViews but doesn't yet display generic offer links.
  const legacy = await page.context().newPage();
  await legacy.goto(mainOrigin);
  await legacy.waitForFunction(() => globalThis.Meteor?.loginWithToken);
  await legacy.evaluate(token => new Promise((resolve, reject) =>
    Meteor.loginWithToken(token, error => error ? reject(error) : resolve())), meteorToken);
  const requests = [];
  for (const action of ['request', 'request-save-restore', 'request-failing-requirements']) {
    await page.goto(origin + '/apps/' + appId);
    await page.getByRole('button', {name:'New grain', exact:true}).click();
    await expect(page.getByLabel('Grain title')).toHaveValue(/PowerboxTest/);
    await page.getByRole('button', {name:'Create grain', exact:true}).click();
    await page.waitForURL(/\/grain\/[^/]+$/);
    const id = new URL(page.url()).pathname.split('/')[2];
    await legacy.goto(mainOrigin + '/grain/' + id);
    const app = legacy.frameLocator('#grain-frame-' + id);
    await app.locator('#offer').click({timeout:60000});
    await expect(app.locator('#offer-result')).toContainText('offer: success');
    const popup = legacy.locator('.topbar-popup.offer');
    const link = await popup.locator('.copy-me').innerText();
    await popup.getByRole('button', {name:'Dismiss'}).click();
    requests.push({action, id, link});
  }
  await legacy.close();

  const meteor = await isolatedProcess(directory);
  process.kill(meteor, 'SIGSTOP');
  try {
    for (const {action, id, link} of requests) {
      await page.goto(origin + '/grain/' + id);
      const app = page.frameLocator('.frame-stage iframe:visible');
      await app.locator('#' + action).click({timeout:60000});
      const chooser = page.getByRole('dialog', {name:'Connect an app'});
      await chooser.getByRole('button', {name:'Paste capability link'}).click();
      // Playwright's fill diagnostics can include the capability URL.
      try {
        await chooser.getByLabel('API capability link').fill(link);
      } catch {
        throw new Error('Could not enter the offered Powerbox link');
      }
      await chooser.getByRole('button', {name:'Connect using link'}).click();
      await expect(chooser).toHaveCount(0);
      const result = app.locator('#request-result');
      if (action === 'request-failing-requirements') {
        await expect(result).toContainText('request:');
        await expect(result).not.toContainText('footest');
        await page.goto(origin + '/grainlog/' + id);
        await expect(page.getByRole('region', {name:'Grain debug log'}))
          .toContainText('Missing permissions for this Powerbox request', {timeout:15000});
      } else {
        await expect(result).toContainText('request: footest', {timeout:15000});
      }
      console.log('Verified PowerboxTest', action);
    }
  } finally {
    process.kill(meteor, 'SIGCONT');
  }
}
