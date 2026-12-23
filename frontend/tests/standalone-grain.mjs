// Download the locally built test app through the normal installer on the disposable Node-free site.
import {verifyTransfers} from "./standalone-transfers.mjs";
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {cp, mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {execFileSync} from 'node:child_process';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {testGrainTitle, writeTestAppVariant} from './installed-fixture.mjs';
import {createServer} from 'node:http';
import {once} from 'node:events';
import {expect} from '@playwright/test';

const root = fileURLToPath(new URL('../../', import.meta.url));
const build = process.env.SANDSTORM_NATIVE_BUILD_DIR || join(root, 'build/rust');

async function verifyClientOffer(page, origin) {
  const app = page.frameLocator('.frame-stage iframe:visible');
  await app.locator('body').evaluate((body, shellOrigin) => {
    window.addEventListener('message', function receive(event) {
      if (event.source !== parent || event.origin !== shellOrigin || event.data?.rpcId !== 'client-offer') return;
      window.removeEventListener('message', receive);
      if (event.data.error) {
        body.append(document.createTextNode(event.data.error));
        return;
      }
      const frame = document.createElement('iframe');
      frame.id = 'client-offer';
      frame.src = event.data.uri;
      body.append(frame);
    });
    parent.postMessage({renderTemplate:{
      rpcId:'client-offer', template:'Connect client', clientapp:'davros',
      roleAssignment:{none:null}, unauthenticated:{
        resources:{'/client.status':{type:'text/plain', language:'en', body:'available'}},
        options:{dav:['1', 'calendar-access']},
      },
    }}, shellOrigin);
  }, origin);
  // Read the configuration from the shell-owned offer frame just as a desktop client would.
  const link = app.frameLocator('#client-offer').getByRole('link', {name:'Connect client'});
  await expect(link).toBeVisible();
  const href = await link.getAttribute('href');
  assert.ok(href.startsWith('clientapp-davros:'));
  const endpoint = new URL(href.slice('clientapp-davros:'.length));
  const token = endpoint.hash.slice(1);
  const expected = new URL(origin);
  expected.hostname = 'api-' + createHash('sha256').update('x' + token).digest('hex').slice(0,32) + '.' + expected.hostname;
  assert.equal(endpoint.origin, expected.origin);

  const client = await page.context().browser().newPage();
  try {
    const status = await client.goto(endpoint.origin + '/client.status');
    assert.equal(status.status(), 200);
    assert.equal(status.headers()['content-type'].split(';')[0], 'text/plain');
    assert.equal(await status.text(), 'available');
    const result = await client.evaluate(async token => {
      const request = (path, init) => fetch(path, {credentials:'omit', ...init});
      const authorization = {Authorization:'Bearer ' + token};
      const head = await request('/client.status', {method:'HEAD'});
      const options = await request('/', {method:'OPTIONS'});
      const renewal = await request('/', {method:'POST', headers:{...authorization, 'X-Sandstorm-Token-Keepalive':'300000'}});
      const visitor = await request('/visitor', {headers:authorization});
      const permission = await request('/editing-permission', {headers:authorization});
      return {length:head.headers.get('Content-Length'), dav:options.headers.get('DAV'),
        renewed:renewal.status, visitor:await visitor.text(), permission:await permission.text()};
    }, token);
    assert.equal(result.length, '9');
    assert.equal(result.dav, '1, calendar-access');
    assert.equal(result.renewed, 200);
    assert.match(result.visitor, /\/id\/cap$/);
    assert.equal(result.permission, 'viewer');
  } finally {
    await client.close();
  }
}

async function verifyUploadedUpgrade(grain, origin, originalId, title) {
  const destination = grain.url();
  const work = await mkdtemp(join(tmpdir(), 'sandstorm-upgrade-spk-'));
  const apps = await grain.context().newPage();
  try {
    // Sign version 1 with the same fixture key as the installed version 0.
    const stage = join(work, 'app');
    await cp(join(build, 'tmp/sandstorm/test-app'), stage, {recursive:true});
    const definition = join(stage, 'test-app.capnp');
    const source = await readFile(definition, 'utf8');
    assert.ok(source.includes('appVersion = 0,'));
    await writeFile(definition, source.replace('appVersion = 0,', 'appVersion = 1,'));
    const binary = join(stage, 'test-app');
    await writeTestAppVariant(await readFile(binary), binary, 'Test Two');
    const spk = join(work, 'replacement.spk');
    execFileSync(join(build, 'bin/spk'), ['pack',
      '-k', join(root, 'src/sandstorm/test-app/test-app.key'), '-I', join(root, 'src'),
      '-p', definition + ':pkgdef', spk]);
    const id = createHash('sha256').update(await readFile(spk)).digest('hex').slice(0, 32);
    assert.notEqual(id, originalId);

    async function upload(file, packageId) {
      await apps.goto(origin + '/apps');
      const chooser = apps.waitForEvent('filechooser');
      await apps.getByRole('button', {name:'Upload an SPK', exact:true}).click();
      await (await chooser).setFiles(file);
      await expect(apps).toHaveURL(origin + '/install/' + packageId, {timeout:60000});
    }
    await upload(spk, id);
    await apps.getByRole('button', {name:'Install app', exact:true}).click();
    const upgrade = apps.getByRole('button', {name:'Upgrade 1 existing grain', exact:true});
    await expect(upgrade).toBeVisible();
    const original = grain.frameLocator('.frame-stage iframe:visible');
    await expect(original.getByRole('heading', {name:'Test App', exact:true})).toBeVisible();
    await upgrade.click();
    await expect(apps.getByRole('button', {name:/^(Upgrade \d+ existing grains?|Upgrading…)$/})).toHaveCount(0);
    await expect(apps.getByRole('button', {name:'Open app', exact:true})).toBeEnabled();

    // The original package can be collected once its last grain upgrades.
    await upload(join(build, 'test-app.spk'), originalId);
    await expect(apps.getByLabel('App installation')).toContainText('A newer version is already installed.');
    await expect(apps.getByRole('button', {name:'Install app', exact:true})).toHaveCount(0);
    await apps.getByRole('button', {name:'Install older version', exact:true}).click();
    await expect(apps.getByRole('button', {name:'Open app', exact:true})).toBeEnabled();
    await apps.reload();
    await expect(apps.getByLabel('App installation')).toContainText('Installed for your account.');
    await expect(upgrade).toHaveCount(0);
    const downgrade = apps.getByRole('button', {name:'Downgrade 1 existing grain', exact:true});
    await expect(downgrade).toBeEnabled();

    await apps.getByRole('link', {name:'Grains', exact:true}).click();
    await apps.getByRole('table', {name:'Grains'}).getByRole('link')
      .filter({has:apps.getByText(title, {exact:true})}).click();
    await expect(apps).toHaveURL(destination);
    const reopened = apps.frameLocator('.frame-stage iframe:visible');
    await expect(reopened.getByRole('heading', {name:'Test Two', exact:true})).toBeVisible({timeout:60000});
    await apps.goto(origin + '/install/' + originalId);
    apps.once('dialog', dialog => dialog.accept());
    await downgrade.click();
    await expect(apps.getByRole('button', {name:'Open app', exact:true})).toBeEnabled();
    await expect(downgrade).toHaveCount(0);
    await apps.goto(destination);
    await expect(reopened.getByRole('heading', {name:'Test App', exact:true})).toBeVisible({timeout:60000});
  } finally {
    await apps.close();
    await rm(work, {recursive:true, force:true});
  }
}

export async function verifyGrainCreation(page, origin) {
  const bytes = await readFile(join(build, 'test-app.spk'));
  const packageId = createHash('sha256').update(bytes).digest('hex').slice(0, 32);
  const server = createServer((request, response) => {
    if (request.url !== '/test-app.spk') { response.writeHead(404).end(); return; }
    response.writeHead(200, {'Content-Type':'application/octet-stream'}).end(bytes);
  });
  server.listen(0, '127.0.0.1');
  try {
    await once(server, 'listening');
    const source = 'http://127.0.0.1:' + server.address().port + '/test-app.spk';
    await page.goto(origin + '/install/' + packageId + '?url=' + encodeURIComponent(source));
    await page.getByRole('button', {name:'Download app', exact:true}).click();
    await page.getByRole('button', {name:'Install app', exact:true}).click({timeout:60000});
    await page.getByRole('button', {name:'Open app', exact:true}).click();
    await page.getByRole('button', {name:'New grain', exact:true}).click();
    const title = testGrainTitle;
    await expect(page).toHaveURL(/\/grain\/[a-zA-Z0-9_-]+$/, {timeout:30000});
    const destination = page.url();
    const heading = page.frameLocator('.frame-stage iframe:visible').getByRole('heading', {name:'Test App'});
    await expect(heading).toBeVisible({timeout:60000});
    await page.goto(origin + '/grains');
    const link = page.getByRole('table', {name:'Grains'}).getByRole('link').filter({has:page.getByText(title, {exact:true})});
    await expect(link).toHaveCount(1);
    await link.click();
    await expect(page).toHaveURL(destination);
    await expect(heading).toBeVisible();
    await page.getByRole('button',{name:'Scheduled tasks',exact:true}).click();
    const tasks = page.getByRole('dialog',{name:'Scheduled tasks'});
    await expect(tasks.getByText('No scheduled tasks on this page.')).toBeVisible();
    // Schedule from the app while its owner keeps the task list open.
    const app = page.frameLocator('.frame-stage iframe:visible');
    await app.locator('#do-schedule-hourly').evaluate(button => button.click());
    await expect(app.locator('#sched-response')).toContainText('Success: true');
    const row = tasks.getByRole('row').filter({has:page.getByRole('cell',{name:'hourly',exact:true})});
    await expect(row.getByRole('cell')).toHaveCount(4, {timeout:10000});
    await expect(row.getByRole('cell').nth(2)).not.toHaveText('Unknown');
    await tasks.getByRole('button',{name:'Close',exact:true}).click();
    await expect(heading).toBeVisible();
    const admin = await page.context().newPage();
    try {
      await admin.goto(origin + '/admin/scheduled-tasks');
      const id = new URL(destination).pathname.split('/').pop();
      const task = admin.getByRole('row').filter({has:admin.getByRole('cell',{name:id,exact:true})});
      await expect(task).toContainText('hourly');
    } finally {
      await admin.close();
    }
    await verifyClientOffer(page, origin);
    await verifyUploadedUpgrade(page, origin, packageId, title);
    await verifyTransfers(page, origin, title);
    console.log('Verified separate app and grain upgrades and downgrades with uploaded SPKs.');
    console.log('Verified signed-in client offer, discovery, renewal and scoped API access.');
    console.log('Verified app action creation, first start and reopening on a Node-free installation.');
  } finally {
    await new Promise(resolve => server.close(resolve));
  }
}
