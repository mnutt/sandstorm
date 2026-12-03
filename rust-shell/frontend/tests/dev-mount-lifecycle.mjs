// Called after recovery.mjs verifies the disposable installation and disables Node.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {chmod, cp, mkdtemp, readFile, rename, writeFile} from 'node:fs/promises';
import {basename, join} from 'node:path';
import {seedTestPackage} from './installed-fixture.mjs';
import {expect} from '@playwright/test';

export async function verifyDevMountLifecycle(directory, page, origin, mongoValue, isolatedProcess) {
  const {installed, packageId, appId, manifestBytes} = await seedTestPackage(directory, mongoValue);
  const apps = join(directory, 'var/sandstorm/apps');
  const bundleBin = join(directory, 'latest/bin');
  const config = await readFile(join(directory, 'sandstorm.conf'), 'utf8');
  const port = [...config.matchAll(/^MONGO_PORT=(\d+)$/gm)].at(-1)[1];
  const command = (op, mount, app) => {
    // Unprivileged test installations have no FUSE dev daemon. Invoke its packaged
    // DB writer with the installation's credentials and normal manifest input.
    execFileSync('bwrap', ['--ro-bind','/','/','--ro-bind',join(directory,'var'),'/var',
      join(bundleBin,'sandstorm-rust-shell'),'--dev-package',port,op,basename(mount),app,'false'],
    {input:manifestBytes,timeout:30000});
  };
  const frame = p => p.frameLocator('.frame-stage iframe');
  async function heading(p, name) {
    await expect(frame(p).getByRole('heading', {name,exact:true})).toBeVisible({timeout:45000});
  }
  async function create(p, title) {
    await p.getByRole('button',{name:'New grain',exact:true}).click();
    await p.getByLabel('Grain title').fill(title);
    await p.getByRole('button',{name:'Create grain',exact:true}).click();
    await expect(p).toHaveURL(/\/grain\/[^/]+$/, {timeout:45000});
    return new URL(p.url()).pathname.split('/')[2];
  }
  // Replace the fixture's embedded heading with an equal-length marker. Use a
  // fresh inode on update so an already-running executable retains its old bytes.
  const executable = await readFile(join(installed,'test-app'));
  const template = '<h1>Test App</h1>';
  const index = executable.indexOf(template);
  assert.ok(index >= 0 && executable.indexOf(template,index+1) < 0);
  async function variant(mount, name) {
    const html = '<h1>'+name+'</h1>';
    assert.equal(html.length,template.length);
    const bytes = Buffer.from(executable);
    bytes.write(html,index);
    const tmp = join(mount,'test-app.next');
    await writeFile(tmp, bytes, {mode:0o755});
    await rename(tmp,join(mount,'test-app'));
  }
  async function mountCopy(name) {
    const mount = await mkdtemp(join(apps,'dev-'));
    await cp(installed,mount,{recursive:true});
    await chmod(mount,0o755);
    await variant(mount,name);
    return mount;
  }
  await page.goto(origin+'/login');
  await page.getByRole('button',{name:'Alice (admin)',exact:true}).click();
  await expect(page).not.toHaveURL(/\/login$/);
  await page.goto(origin+'/install/'+packageId);
  const install = page.getByRole('button',{name:'Install app',exact:true});
  const open = page.getByRole('button',{name:'Open app',exact:true});
  await expect(install.or(open)).toBeVisible();
  if (await install.isVisible()) await install.click();
  await open.click();
  const grain = await create(page, 'Installed runtime');
  await heading(page,'Test App');
  const grainUrl = page.url();
  const devOnly = '0'.repeat(52);
  const dev = await mountCopy('Dev Only');
  const override = await mountCopy('Dev One!');
  const other = await page.context().newPage();
  try {
    await other.goto(origin+'/apps');
    const installedList = other.locator('[aria-labelledby="installed-apps-title"]');
    const devTile = installedList.locator('a[href="/apps/'+devOnly+'"]');
    await expect(installedList.locator('a[href="/apps/'+appId+'"]')).toBeVisible();
    await expect(devTile).toHaveCount(0);
    command('insert',dev,devOnly);
    await expect(devTile).toHaveCSS('background-image', /devmode\.png/);
    const background = await other.request.get(origin+'/devmode.png');
    expect(background.ok()).toBe(true);
    expect(background.headers()['content-type']).toMatch(/^image\/png/);
    await expect(installedList.locator('.app-tile').first()).toHaveAttribute('href','/apps/'+devOnly);
    await devTile.click();
    await expect(other.locator('.app-detail-heading')).toHaveCSS('background-image', /devmode\.png/);
    const unrelated = await create(other,'First dev grain');
    await heading(other,'Dev Only');
    const tabIcon = other.getByRole('link',{name:'Switch to First dev grain'}).locator('img');
    await expect(tabIcon).toBeVisible();
    await expect.poll(() => tabIcon.evaluate(img => img.naturalWidth)).toBeGreaterThan(0);
    const pid = await isolatedProcess(directory,'grain',unrelated);
    async function relaunch(expected) {
      await expect.poll(() => mongoValue(directory,
        `db.grains.countDocuments({_id:${JSON.stringify(grain)},rustPendingUpgrade:true})`),
      {timeout:60000}).toBe(0);
      await page.goto(grainUrl);
      await heading(page,expected);
      assert.equal(await isolatedProcess(directory,'grain',unrelated),pid);
    }
    await other.goto(origin+'/apps');
    const installedTile = installedList.locator('a[href="/apps/'+appId+'"]');
    await expect(installedTile).toHaveCSS('background-image', 'none');
    const mostUsed = other.locator('[aria-labelledby="most-used-apps-title"]');
    const usedInstalled = mostUsed.locator('a[href="/apps/'+appId+'"]');
    await expect(usedInstalled).toBeVisible();
    await expect(mostUsed.locator('a[href="/apps/'+devOnly+'"]')).toHaveCount(0);
    command('insert',override,appId);
    await expect(installedTile).toHaveCSS('background-image', /devmode\.png/);
    await expect(usedInstalled).toHaveCount(0);
    await relaunch('Dev One!');
    await variant(override,'Dev Two!');
    command('update',override,appId);
    await relaunch('Dev Two!');
    command('remove',override,appId);
    await expect(installedTile).toHaveCSS('background-image', 'none');
    await expect(usedInstalled).toBeVisible();
    await relaunch('Test App');
    command('remove',dev,devOnly);
    await expect(devTile).toHaveCount(0);
    await expect.poll(() => mongoValue(directory,
      `db.grains.countDocuments({_id:${JSON.stringify(unrelated)},rustPendingUpgrade:true})`)).toBe(0);
    await other.goto(origin+'/grain/'+unrelated);
    await expect(other.getByRole('alert')).toContainText('This development app is not currently mounted.');
    // Represent an installed-package grain whose recorded package is absent.
    await mongoValue(directory, `db.grains.updateOne({_id:${JSON.stringify(grain)}},
      {$set:{packageId:${JSON.stringify('f'.repeat(32))}}}).modifiedCount`);
    await page.goto(grainUrl);
    await expect(page.getByRole('alert')).toContainText('This app is not installed.');
  } finally {
    command('remove',override,appId);
    command('remove',dev,devOnly);
    await other.close();
  }
}
