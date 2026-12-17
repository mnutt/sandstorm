// Exercise Collections sharing, cycles and revocation through the native shell.
import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import {join} from 'node:path';
import {expect} from '@playwright/test';

const appId = 's3u2xgmqwznz2n3apf30sm3gw1d85y029enw5pymx734cnk5n78h';
const packageId = 'e9408a7c077f7a9baeb9c02f0437ae40';
const fixtureUrl = 'https://dl.sandstorm.org/testapps/collections3.spk';
const sourceCollection = {title:'Collections click source', description:'Original shared collection'};
const editable = {title:'Collections editable target', description:'Editor destination with a link back'};
const legacyTarget = {title:'Collections legacy target', description:'Viewer-only destination saved through Meteor'};
const nativeTarget = {title:'Collections native target', description:'Viewer-only destination saved through the native chooser'};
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

async function createTarget(page, origin, {title, description}) {
  const id = await createCollection(page, origin, title);
  const target = nativeFrame(page);
  await target.locator('button[title="add description"]').click();
  await target.locator('form.description-row input[type=text]').fill(description);
  await target.getByRole('button', {name:'done', exact:true}).click();
  await expect(target.locator('.description-row p')).toHaveText(description);
  await expect(target.locator(editor)).toBeVisible();
  return id;
}

async function login(context, origin, name) {
  await context.request.get(origin + '/auth/options');
  const response = await context.request.post(origin + '/auth/native', {
    headers:{Origin:origin}, data:{operation:'dev', data:{name}},
  });
  assert.equal(response.status(), 200);
}

async function shareLink(page, label) {
  await page.getByRole('button', {name:'Share', exact:true}).click();
  const dialog = page.getByRole('dialog', {name:'Sharing'});
  await dialog.getByRole('tab', {name:'Create link'}).click();
  await dialog.getByLabel('Link label').fill(label);
  await dialog.getByLabel('Permissions', {exact:true}).selectOption('all');
  await dialog.getByRole('button', {name:'Create link'}).click();
  const link = await dialog.getByLabel('New sharing link', {exact:true}).inputValue();
  await dialog.getByRole('button', {name:'Done'}).click();
  return link;
}

async function acceptLink(context, url, name, path) {
  const page = await context.newPage();
  try {
    await page.goto(url);
    await page.getByRole('button', {name:new RegExp('Open as ' + name)}).click();
    await expect(page).toHaveURL(path);
    await expect(nativeFrame(page).locator(editor)).toBeVisible({timeout:30000});
  } finally {
    await page.close();
  }
}

async function verifyEditor(frame, description) {
  await expect(frame.locator('.description-row p')).toHaveText(description, {timeout:60000});
  await expect(frame.locator(editor)).toBeVisible();
}

const collectionRow = (page, title) => nativeFrame(page).locator(entry).filter({hasText:title});

async function addEntry(page, title, role) {
  await nativeFrame(page).locator('tr.add-grain button').click({timeout:60000});
  const chooser = page.getByRole('dialog', {name:'Capability request'});
  await chooser.getByRole('button', {name:new RegExp(title)}).click();
  await chooser.getByLabel('Connection permissions').selectOption(role);
  await chooser.getByRole('button', {name:'Connect grain', exact:true}).click();
  await expect(collectionRow(page, title)).toHaveCount(1, {timeout:30000});
}

async function follow(page, title, url) {
  await collectionRow(page, title).locator('.click-to-go').first().click();
  await expect(page).toHaveURL(url, {timeout:30000});
}

async function verifyViewer(frame, description) {
  await expect(frame.locator('.description-row p')).toHaveText(description, {timeout:60000});
  await expect(frame.locator(editor)).toHaveCount(0);
  await expect(frame.locator('tr.add-grain button')).toHaveCount(0);
}

export async function collectionsClick({page, origin, mainOrigin, meteorToken, mongoValue, isolatedProcess, directory}) {
  await page.goto(origin + '/install/' + packageId + '?url=' + encodeURIComponent(fixtureUrl));
  await page.getByRole('button', {name:'Download app', exact:true}).click();
  await page.getByRole('button', {name:'Install app', exact:true}).click({timeout:60000});
  await expect(page.getByRole('button', {name:'Open app'})).toBeVisible();
  const sourceId = await createTarget(page, origin, sourceCollection);
  const legacyId = meteorToken && await createTarget(page, origin, legacyTarget);

  const recipient = await page.context().browser().newContext({ignoreHTTPSErrors:true});
  const downstream = await page.context().browser().newContext({ignoreHTTPSErrors:true});
  const guest = await page.context().browser().newContext({ignoreHTTPSErrors:true});
  const legacy = meteorToken && await page.context().newPage();
  let pausedMeteor;
  try {
    await login(recipient, origin, 'Bob');
    await login(downstream, origin, 'Carol');
    const bob = await mongoValue(directory, `db.users.findOne({"loginCredentials.id":
      db.users.findOne({"services.dev.name":"Bob Dev User"})._id})._id`);
    const sourcePath = origin + '/grain/' + sourceId;
    let webkey;
    const meteor = legacy && await isolatedProcess(directory);
    if (legacy) {
      await legacy.goto(mainOrigin);
      await legacy.waitForFunction(() => globalThis.Meteor?.loginWithToken);
      await legacy.evaluate(token => new Promise((resolve, reject) =>
        Meteor.loginWithToken(token, error => error ? reject(error) : resolve())), meteorToken);
      await legacy.goto(mainOrigin + '/grain/' + sourceId);
      const source = legacy.frameLocator('#grain-frame-' + sourceId);
      await source.locator('tr.add-grain button').click({timeout:60000});
      await legacy.locator('.topbar-popup.request button[data-card-id="grain-' + legacyId + '"]').click();
      const form = legacy.locator('.topbar-popup.request .selected-card form');
      await form.locator('input[value="1"]').check();
      await form.locator('button.connect-button').click();
      await expect(source.locator(entry)).toContainText(legacyTarget.title, {timeout:30000});
      await legacy.evaluate(({sourceId, bob, sourceTitle}) =>
        Meteor.callAsync('newApiToken', {accountId:Meteor.userId()}, sourceId, 'Collections source',
          {allAccess:null}, {user:{accountId:bob, title:sourceTitle}}), {sourceId, bob, sourceTitle:sourceCollection.title});

      webkey = await legacy.evaluate(async sourceId =>
        (await Meteor.callAsync('newApiToken', {accountId:Meteor.userId()}, sourceId, 'Collections guest source',
          {allAccess:null}, {webkey:{forSharing:true}})).token, sourceId);
      assert.ok(typeof webkey === 'string' && webkey.length > 0);
    } else {
      await page.goto(sourcePath);
      await acceptLink(recipient, await shareLink(page, 'Collections source'), 'Bob', sourcePath);
      webkey = new URL(await shareLink(page, 'Collections guest source')).pathname.split('/')[2];
      assert.ok(webkey);
    }
    async function pauseMeteor() {
      process.kill(meteor, 'SIGSTOP');
      pausedMeteor = meteor;
      await expect.poll(async () => /^State:\s+T\b/m.test(await readFile(`/proc/${meteor}/status`, 'utf8')))
        .toBe(true);
    }
    if (meteor) await pauseMeteor();

    const editableId = await createTarget(page, origin, editable);
    const nativeId = await createTarget(page, origin, nativeTarget);
    const editablePath = origin + '/grain/' + editableId;
    await page.goto(sourcePath);
    await addEntry(page, editable.title, '0');
    await addEntry(page, nativeTarget.title, '1');
    await follow(page, nativeTarget.title, origin + '/grain/' + nativeId);
    await verifyEditor(nativeFrame(page), nativeTarget.description);

    const linksFromSource = id => mongoValue(directory, `db.apiTokens.countDocuments({
      grainId:${JSON.stringify(id)}, "owner.grain.grainId":${JSON.stringify(sourceId)}})`);
    await expect.poll(() => linksFromSource(nativeId), {timeout:30000}).toBeGreaterThan(0);

    const visitor = await recipient.newPage();
    await visitor.goto(sourcePath);
    await verifyEditor(nativeFrame(visitor), sourceCollection.description);
    await follow(visitor, editable.title, editablePath);
    await verifyEditor(nativeFrame(visitor), editable.description);
    await addEntry(visitor, sourceCollection.title, '1');
    await follow(visitor, sourceCollection.title, sourcePath);
    await verifyEditor(nativeFrame(visitor), sourceCollection.description);

    const viewers = [{...nativeTarget, id:nativeId}];
    if (legacy) viewers.push({...legacyTarget, id:legacyId});
    for (const {id:targetId, title:targetTitle, description} of viewers) {
      if (targetId === legacyId) await visitor.goto(sourcePath);
      const active = nativeFrame(visitor);
      await expect(active.locator('tr.add-grain button')).toBeVisible({timeout:60000});
      const row = active.locator(entry).filter({hasText:targetTitle});
      await expect(row).toHaveCount(1);
      assert.equal(await mongoValue(directory, `db.apiTokens.countDocuments({
        grainId:${JSON.stringify(targetId)}, "owner.user.accountId":${JSON.stringify(bob)}})`), 0);
      try {
        await row.locator('.click-to-go').first().click();
        await expect(visitor).toHaveURL(origin + '/grain/' + targetId, {timeout:30000});
        await verifyViewer(active, description);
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
    }

    const anonymous = await guest.newPage();
    const sourceUrl = origin + '/shared/' + webkey;
    // Sign in only after checking every anonymous link.
    for (const {id:targetId, title:targetTitle, description} of [...viewers, {...editable, id:editableId}]) {
      // Browser navigation exceptions can include the webkey. Report only the failed step.
      let step = 'open guest source';
      try {
        await anonymous.goto(sourceUrl);
        const frame = nativeFrame(anonymous);
        await verifyEditor(frame, sourceCollection.description);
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
        step = 'verify anonymous target content and permissions';
        if (targetId === editableId) {
          await verifyEditor(frame, description);
          step = 'reopen the target link with a revealed identity';
          await login(guest, origin, 'Dave');
          await anonymous.reload();
          await anonymous.getByRole('button', {name:/Open as Dave/}).click();
          await verifyEditor(frame, description);
        } else {
          await verifyViewer(frame, description);
        }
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
      console.log('Verified signed-in and guest access to', targetTitle, 'without Meteor.');
    }

    if (legacy) {
      process.kill(meteor, 'SIGCONT');
      pausedMeteor = undefined;
      const carol = await mongoValue(directory, `db.users.findOne({"loginCredentials.id":
        db.users.findOne({"services.dev.name":"Carol Dev User"})._id})._id`);
      const bobLegacy = await recipient.newPage();
      await bobLegacy.goto(mainOrigin);
      await bobLegacy.waitForFunction(() => typeof window.loginDevAccountFast === 'function');
      await bobLegacy.evaluate(() => window.loginDevAccountFast('Bob Dev User', false));
      await bobLegacy.waitForFunction(id => Meteor.userId() === id, bob);
      await bobLegacy.evaluate(({editableId, carol, title}) =>
        Meteor.callAsync('newApiToken', {accountId:Meteor.userId()}, editableId, 'Collections downstream',
          {allAccess:null}, {user:{accountId:carol, title}}), {editableId, carol, title:editable.title});
      await bobLegacy.close();
      await pauseMeteor();
    } else {
      await visitor.goto(editablePath);
      await acceptLink(downstream, await shareLink(visitor, 'Collections downstream'), 'Carol', editablePath);
    }

    const viewer = await downstream.newPage();
    await viewer.goto(editablePath);
    await verifyEditor(nativeFrame(viewer), editable.description);
    await follow(viewer, sourceCollection.title, sourcePath);
    await verifyViewer(nativeFrame(viewer), sourceCollection.description);
    await viewer.close();

    await page.goto(sourcePath);
    const linked = collectionRow(page, editable.title);
    expect(await linksFromSource(editableId)).toBeGreaterThan(0);
    await linked.locator('input[type=checkbox]').check();
    await nativeFrame(page).locator('button[title="unlink selected grains"]').click();
    await expect(linked).toHaveCount(0);
    await expect(collectionRow(page, nativeTarget.title)).toBeVisible();
    // Collections can remove the row before the saved capability is dropped.
    await expect.poll(() => linksFromSource(editableId), {timeout:30000}).toBe(0);
    // Keep Carol's login, but avoid restoring both sides of the cycle on reload.
    const revisit = await downstream.newPage();
    await revisit.goto(sourcePath);
    await expect(revisit.getByRole('alert')).toContainText('This grain is no longer in your list.', {timeout:30000});
    await expect(revisit.locator('.frame-stage iframe:visible')).toHaveCount(0);
  } finally {
    if (pausedMeteor) process.kill(pausedMeteor, 'SIGCONT');
    await downstream.close();
    await guest.close();
    await legacy?.close();
    await recipient.close();
  }
}
