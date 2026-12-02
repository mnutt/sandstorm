// Exercise a Collections entry saved by the legacy powerbox, then opened in the native shell.
import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import {join} from 'node:path';
import {expect} from '@playwright/test';

const appId = 's3u2xgmqwznz2n3apf30sm3gw1d85y029enw5pymx734cnk5n78h';
const packageId = 'e9408a7c077f7a9baeb9c02f0437ae40';
const fixtureUrl = 'https://dl.sandstorm.org/testapps/collections3.spk';
const sourceTitle = 'Collections click source';
const targetTitle = 'Collections click target';
const description = 'Viewer-only destination saved through Meteor';
const entry = 'table.grain-list-table tr.grain';
const editor = '.description-row button.description-button';
const nativeFrame = page => page.frameLocator('.frame-stage iframe:visible');

async function createCollection(page, origin, title) {
  await page.goto(origin + '/apps/' + appId);
  await page.getByRole('button', {name:'New grain', exact:true}).click();
  await page.getByLabel('Grain title').fill(title);
  await page.getByRole('button', {name:'Create grain', exact:true}).click();
  await page.waitForURL(/\/grain\/[^/]+$/);
  await expect(nativeFrame(page).locator('button[title="add description"]')).toBeVisible({timeout:60000});
  return new URL(page.url()).pathname.split('/')[2];
}

async function verifyViewer(frame) {
  await expect(frame.locator('.description-row p')).toHaveText(description, {timeout:60000});
  await expect(frame.locator(editor)).toHaveCount(0);
  await expect(frame.locator('tr.add-grain button')).toHaveCount(0);
}

export async function collectionsClick({page, origin, mainOrigin, meteorToken, mongoValue, isolatedProcess, directory}) {
  await page.goto(origin + '/install/' + packageId + '?url=' + encodeURIComponent(fixtureUrl));
  await page.getByRole('button', {name:'Download app', exact:true}).click();
  await page.getByRole('button', {name:'Install app', exact:true}).click({timeout:60000});
  await expect(page.getByRole('button', {name:'Open app'})).toBeVisible();
  const sourceId = await createCollection(page, origin, sourceTitle);
  const targetId = await createCollection(page, origin, targetTitle);
  const target = nativeFrame(page);
  await target.locator('button[title="add description"]').click();
  await target.locator('form.description-row input[type=text]').fill(description);
  await target.getByRole('button', {name:'done', exact:true}).click();
  await expect(target.locator('.description-row p')).toHaveText(description);
  await expect(target.locator(editor)).toBeVisible();

  const recipient = await page.context().browser().newContext({ignoreHTTPSErrors:true});
  const guest = await page.context().browser().newContext({ignoreHTTPSErrors:true});
  const legacy = await page.context().newPage();
  let pausedMeteor;
  try {
    await recipient.request.get(origin + '/auth/options');
    const login = await recipient.request.post(origin + '/auth/native', {
      headers:{Origin:origin}, data:{operation:'dev', data:{name:'Bob'}},
    });
    assert.equal(login.status(), 200);
    const bob = await mongoValue(directory, `db.users.findOne({"loginCredentials.id":
      db.users.findOne({"services.dev.name":"Bob Dev User"})._id})._id`);
    await legacy.goto(mainOrigin);
    await legacy.waitForFunction(() => globalThis.Meteor?.loginWithToken);
    await legacy.evaluate(token => new Promise((resolve, reject) =>
      Meteor.loginWithToken(token, error => error ? reject(error) : resolve())), meteorToken);
    await legacy.goto(mainOrigin + '/grain/' + sourceId);
    const source = legacy.frameLocator('#grain-frame-' + sourceId);
    await source.locator('tr.add-grain button').click({timeout:60000});
    await legacy.locator('.topbar-popup.request button[data-card-id="grain-' + targetId + '"]').click();
    const form = legacy.locator('.topbar-popup.request .selected-card form');
    await form.locator('input[value="1"]').check();
    await form.locator('button.connect-button').click();
    await expect(source.locator(entry)).toContainText(targetTitle, {timeout:30000});
    await legacy.evaluate(({sourceId, bob, sourceTitle}) =>
      Meteor.callAsync('newApiToken', {accountId:Meteor.userId()}, sourceId, 'Collections source',
        {allAccess:null}, {user:{accountId:bob, title:sourceTitle}}), {sourceId, bob, sourceTitle});

    const webkey = await legacy.evaluate(async sourceId =>
      (await Meteor.callAsync('newApiToken', {accountId:Meteor.userId()}, sourceId, 'Collections guest source',
        {allAccess:null}, {webkey:{forSharing:true}})).token, sourceId);
    assert.ok(typeof webkey === 'string' && webkey.length > 0);
    const meteor = await isolatedProcess(directory);
    process.kill(meteor, 'SIGSTOP');
    pausedMeteor = meteor;
    await expect.poll(async () => /^State:\s+T\b/m.test(await readFile(`/proc/${meteor}/status`, 'utf8')))
      .toBe(true);

    const visitor = await recipient.newPage();
    await visitor.goto(origin + '/grain/' + sourceId);
    const active = nativeFrame(visitor);
    await expect(active.locator('tr.add-grain button')).toBeVisible({timeout:60000});
    const row = active.locator(entry).filter({hasText:targetTitle});
    await expect(row).toHaveCount(1);
    assert.equal(await mongoValue(directory, `db.apiTokens.countDocuments({
      grainId:${JSON.stringify(targetId)}, "owner.user.accountId":${JSON.stringify(bob)}})`), 0);
    console.log('Verified legacy Collections viewer grant and native recipient source access. Clicking target.');
    try {
      await row.locator('.click-to-go').first().click();
      await expect(visitor).toHaveURL(origin + '/grain/' + targetId, {timeout:30000});
      await verifyViewer(active);
    } catch (error) {
      const sessions = await mongoValue(directory, `db.sessions.find({grainId:${JSON.stringify(sourceId)},
        userId:${JSON.stringify(bob)}}).toArray().map(s => ({native:!!s.rustShellLeaseExpires,
        offerKeys:Object.keys(s.powerboxView?.offer || {}), permissions:s.permissions}))`);
      const grants = await mongoValue(directory, `db.apiTokens.find({grainId:${JSON.stringify(targetId)}})
        .toArray().map(t => ({owner:Object.keys(t.owner || {}),recipient:t.owner?.user?.accountId === ${JSON.stringify(bob)},
        role:t.roleAssignment, parent:!!t.parentToken, revoked:!!t.revoked}))`);
      const log = await readFile(join(directory, 'var/sandstorm/grains', sourceId, 'log'), 'utf8');
      console.log('Collections click diagnostics', {sessions, grants, sourceLogBytes:Buffer.byteLength(log),
        sourceLogErrors:log.split('\n').filter(line => /error|exception|failed/i.test(line)).length});
      throw error;
    }
    console.log('Verified signed-in Collections click with viewer permissions while Meteor was paused.');
    const anonymous = await guest.newPage();
    const sourceUrl = origin + '/shared/' + webkey;
    // Browser navigation exceptions can include the webkey. Report only the failed step.
    let step = 'open guest source';
    try {
      await anonymous.goto(sourceUrl);
      const frame = nativeFrame(anonymous);
      const targetRow = frame.locator(entry).filter({hasText:targetTitle});
      await expect(targetRow).toBeVisible({timeout:60000});
      step = 'click guest Collections row';
      await targetRow.locator('.click-to-go').first().click();
      step = 'navigate to distinct target sharing link';
      await expect.poll(() => {
        const url = new URL(anonymous.url());
        return url.origin === origin && /^\/shared\/[^/]+$/.test(url.pathname) &&
          url.pathname !== new URL(sourceUrl).pathname;
      }, {timeout:30000}).toBe(true);
      step = 'verify anonymous target content and viewer permissions';
      await verifyViewer(frame);
    } catch {
      const frames = await Promise.all(anonymous.frames().map(f => f.evaluate(() => ({
        ready:document.readyState, rows:document.querySelectorAll('tr.grain').length,
        alerts:document.querySelectorAll('[role=alert]').length, title:document.title.includes('Collection'),
      })).catch(() => ({}))));
      const sessions = await mongoValue(directory, `db.sessions.find({userId:{$exists:false},
        hashedToken:{$exists:true}}).toArray().map(s => ({source:s.grainId === ${JSON.stringify(sourceId)},
        pendingView:!!s.powerboxView?.offer?.uiView, permissions:s.permissions}))`);
      const grants = await mongoValue(directory, `db.apiTokens.find({grainId:${JSON.stringify(targetId)}})
        .toArray().map(t => ({owner:Object.keys(t.owner || {}), parent:!!t.parentToken, role:t.roleAssignment}))`);
      console.log('Anonymous Collections diagnostics', JSON.stringify({frames, sessions, grants}));
      throw new Error('Anonymous Collections failed to ' + step);
    }
    console.log('Verified anonymous Collections click opened a different shared URL with target viewer permissions while Meteor was paused.');
  } finally {
    if (pausedMeteor) process.kill(pausedMeteor, 'SIGCONT');
    await guest.close();
    await legacy.close();
    await recipient.close();
  }
}
