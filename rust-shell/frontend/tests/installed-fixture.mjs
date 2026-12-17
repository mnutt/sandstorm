import {createCipheriv, createHash, randomBytes} from 'node:crypto';
import assert from 'node:assert/strict';
import {expect} from '@playwright/test';
import {execFileSync} from 'node:child_process';
import {access, readFile, realpath, rename, writeFile} from 'node:fs/promises';
import {basename, dirname, join} from 'node:path';
import {fileURLToPath} from 'node:url';

export const testGrainTitle = 'Untitled Sandstorm Test App instance';

// Give grains distinct names only where the test needs to tell them apart.
export async function renameGrain(page, title) {
  await page.getByRole('button', {name:'Rename grain', exact:true}).click();
  await page.getByLabel('Grain title', {exact:true}).fill(title);
  await page.getByRole('button', {name:'Save title', exact:true}).click();
  await expect(page.getByRole('heading', {name:title, exact:true})).toBeVisible();
}

export async function assertTestInstallation(directory) {
  const path = await realpath(directory);
  assert.equal(dirname(path), fileURLToPath(new URL('../../../tests', import.meta.url)));
  assert.match(basename(path), /^tmp-sandstorm\.[a-zA-Z0-9]{8}$/);
  assert.match(await readFile(join(path, 'sandstorm.conf'), 'utf8'), /^IS_TESTING=true$/m);
}

export async function seedTestPackage(directory, mongoValue, fixturePath) {
  const fixture = await unpackTestPackage(directory, fixturePath);
  const {packageId, appId, manifest} = fixture;
  await mongoValue(directory, `db.packages.updateOne({_id:${JSON.stringify(packageId)}},
    {$setOnInsert:${JSON.stringify({appId,manifest,status:'ready'})}}, {upsert:true}).acknowledged`);
  return fixture;
}

// Build 308 uses MongoDB 2.6, which predates updateOne.
export async function unpackTestPackage(directory, fixturePath) {
  await assertTestInstallation(directory);
  const apps = join(directory, 'var/sandstorm/apps');
  const bundleBin = join(directory, 'latest/bin');
  const spk = join(bundleBin, 'spk');
  const source = process.env.SANDSTORM_SOURCE_DIR || fileURLToPath(new URL('../../../', import.meta.url));
  const fixture = fixturePath || process.env.SANDSTORM_TESTAPP_PATH || join(source, 'build/dev/packages/test-app.spk');
  const {appId, packageId} = JSON.parse(execFileSync(spk, ['verify', fixture]));
  const installed = join(apps, packageId);
  try {
    await access(join(installed, 'sandstorm-manifest'));
  } catch (e) {
    if (e.code !== 'ENOENT') throw e;
    execFileSync(spk, ['unpack', fixture, installed]);
  }
  const manifestBytes = await readFile(join(installed, 'sandstorm-manifest'));
  const manifest = JSON.parse(execFileSync('capnp', ['convert', 'binary:json', '-I'+join(source,'src'),
    '-I'+join(source,'deps/capnproto/c++/src'), join(source,'src/sandstorm/package.capnp'), 'Manifest'],
    {input:manifestBytes}));
  return {installed, packageId, appId, manifestBytes, manifest};
}

// The HTML is embedded in the test executable. An equal-length heading identifies
// the bytes actually running inside a grain, independently of shell metadata.
export async function writeTestAppVariant(executable, destination, heading) {
  const original = '<h1>Test App</h1>';
  const replacement = Buffer.from('<h1>' + heading + '</h1>');
  assert.equal(replacement.length, original.length);
  const bytes = Buffer.from(executable);
  const index = bytes.indexOf(original);
  assert.ok(index >= 0 && bytes.indexOf(original, index + 1) < 0);
  replacement.copy(bytes, index);
  // Dev mount updates must leave the running executable's inode intact.
  await writeFile(destination + '.next', bytes, {mode:0o755});
  await rename(destination + '.next', destination);
}

export const fixtureTokenId = token => createHash('sha256').update(token).digest('base64');

export function encryptFixtureValue(token, value) {
  const cipher = createCipheriv('chacha20', Buffer.from(token, 'base64url'), Buffer.alloc(16));
  return Buffer.concat([cipher.update(value), cipher.final()]).toString('base64');
}

// Seed temporary grants only in disposable installations. Keep Mongo's
// representation out of the tests that exercise claim, save and restore.
export async function seedRequestGrant(directory, mongo, page, source) {
  await assertTestInstallation(directory);
  const frame = new URL(await page.locator('.frame-stage iframe').getAttribute('src'));
  const sessionId = frame.searchParams.get('sessionid');
  assert.ok(sessionId);
  const leaf = randomBytes(32).toString('base64url');
  const encrypted = encryptFixtureValue(leaf, source);
  await mongo(directory, `
    const sessionId = ${JSON.stringify(sessionId)};
    const {grainId} = db.sessions.findOne({_id:sessionId});
    const parent = db.apiTokens.findOne({_id:${JSON.stringify(fixtureTokenId(source))}});
    const grant = parent.accountId
      ? {grainId:parent.grainId, accountId:parent.accountId, roleAssignment:{allAccess:null}}
      : {parentTokenKey:BinData(0,${JSON.stringify(encrypted)})};
    db.apiTokens.insertOne({...grant, _id:${JSON.stringify(fixtureTokenId(leaf))}, parentToken:parent._id,
      created:new Date(), owner:{clientPowerboxRequest:{grainId, sessionId}}});
  `);
  return leaf;
}
