// Called with the claimed administrator's page on the disposable standalone server.
import assert from 'node:assert/strict';
import {stat} from 'node:fs/promises';
import {expect} from '@playwright/test';

async function readExport(page, origin, link) {
  const url = new URL(link);
  assert.equal(url.origin, origin);
  assert.match(url.pathname, /^\/fetchStats\/[A-Za-z0-9_-]+$/);
  return page.evaluate(async path => {
    const response = await fetch(path, {credentials:'omit', cache:'no-store', redirect:'error'});
    return {status:response.status, history:response.ok ? await response.json() : null};
  }, url.pathname);
}

export async function verifyMonitoring(page, origin) {
  const [tail] = await Promise.all([
    page.waitForResponse(r => r.url() === origin + '/admin/status/log/tail' && r.request().method() === 'POST'),
    page.goto(origin + '/admin/status'),
  ]);
  assert.equal(tail.status(), 200);
  const text = await tail.text();
  assert.ok(text.trim().length > 0, 'The packaged server should have written startup logs');
  await expect(page.getByLabel('Server log')).toContainText(text.trim().split('\n').at(-1));
  await expect(page.getByText(/Shell WebSocket connected\. \d+ users and \d+ grains/)).toBeVisible();
  await expect(page.getByText(/Wildcard connection · Connected/)).toBeVisible({timeout:35000});

  const [download] = await Promise.all([
    page.waitForEvent('download'),
    page.getByRole('button', {name:'Download full log'}).click(),
  ]);
  assert.equal(download.suggestedFilename(), 'sandstorm.log');
  assert.equal(await download.failure(), null);
  assert.ok((await stat(await download.path())).size > 0);

  await page.goto(origin + '/admin/stats');
  await page.getByRole('button', {name:'Disable reporting'}).click();
  await expect(page.getByText('Reporting preference saved.', {exact:true})).toBeVisible();
  await page.reload();
  await expect(page.getByText(/Reporting is disabled\./)).toBeVisible();

  const field = page.getByLabel('Private statistics URL');
  await expect(field).toBeVisible();
  const previous = await field.inputValue();
  const before = await readExport(page, origin, previous);
  assert.equal(before.status, 200);
  assert.ok(Array.isArray(before.history));
  await page.getByRole('button', {name:'Regenerate link'}).click();
  await expect(page.getByText('Statistics link regenerated.', {exact:true})).toBeVisible();
  const current = await field.inputValue();
  assert.notEqual(current, previous);
  assert.equal((await readExport(page, origin, previous)).status, 404);
  const after = await readExport(page, origin, current);
  assert.equal(after.status, 200);
  assert.ok(Array.isArray(after.history));
}
