// Download the locally built test app through the normal installer on the disposable Node-free site.
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {readFile} from 'node:fs/promises';
import {createServer} from 'node:http';
import {once} from 'node:events';
import {expect} from '@playwright/test';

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

export async function verifyGrainCreation(page, origin) {
  const bytes = await readFile(new URL('../../../build/dev/packages/test-app.spk', import.meta.url));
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
    const title = 'Standalone creation regression';
    await page.getByLabel('Grain title').fill(title);
    await page.getByRole('button', {name:'Create grain', exact:true}).click();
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
    await tasks.getByRole('button',{name:'Close',exact:true}).click();
    const app = page.frameLocator('.frame-stage iframe:visible');
    await app.locator('#do-schedule-hourly').click();
    await expect(app.locator('#sched-response')).toContainText('Success: true');
    await page.getByRole('button',{name:'Scheduled tasks',exact:true}).click();
    const row = tasks.getByRole('row').filter({has:page.getByRole('cell',{name:'hourly',exact:true})});
    await expect(row.getByRole('cell')).toHaveCount(4);
    await expect(row.getByRole('cell').nth(2)).not.toHaveText('Unknown');
    await tasks.getByRole('button',{name:'Close',exact:true}).click();
    await expect(heading).toBeVisible();
    await verifyClientOffer(page, origin);
    console.log('Verified signed-in client offer, discovery, renewal and scoped API access.');
    console.log('Verified app action creation, first start and reopening on a Node-free installation.');
  } finally {
    await new Promise(resolve => server.close(resolve));
  }
}
