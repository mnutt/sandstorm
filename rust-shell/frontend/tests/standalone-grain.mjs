// Download the locally built test app through the normal installer on the disposable Node-free site.
import {createHash} from 'node:crypto';
import {readFile} from 'node:fs/promises';
import {createServer} from 'node:http';
import {once} from 'node:events';
import {expect} from '@playwright/test';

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
    const link = page.getByRole('table', {name:'Grains'}).getByRole('link', {name:title, exact:true});
    await expect(link).toHaveCount(1);
    await link.click();
    await expect(page).toHaveURL(destination);
    await expect(heading).toBeVisible();
    console.log('Verified app action creation, first start and reopening on a Node-free installation.');
  } finally {
    await new Promise(resolve => server.close(resolve));
  }
}
