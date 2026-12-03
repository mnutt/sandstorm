import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {access, readFile, realpath} from 'node:fs/promises';
import {basename, dirname, join} from 'node:path';
import {fileURLToPath} from 'node:url';

export async function assertTestInstallation(directory) {
  const path = await realpath(directory);
  assert.equal(dirname(path), fileURLToPath(new URL('../../../tests', import.meta.url)));
  assert.match(basename(path), /^tmp-sandstorm\.[a-zA-Z0-9]{8}$/);
  assert.match(await readFile(join(path, 'sandstorm.conf'), 'utf8'), /^IS_TESTING=true$/m);
}

export async function seedTestPackage(directory, mongoValue) {
  await assertTestInstallation(directory);
  const apps = join(directory, 'var/sandstorm/apps');
  const bundleBin = join(directory, 'latest/bin');
  const spk = join(bundleBin, 'spk');
  const source = process.env.SANDSTORM_SOURCE_DIR || fileURLToPath(new URL('../../../', import.meta.url));
  const fixture = process.env.SANDSTORM_TESTAPP_PATH || join(source, 'build/dev/packages/test-app.spk');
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
  await mongoValue(directory, `db.packages.updateOne({_id:${JSON.stringify(packageId)}},
    {$setOnInsert:${JSON.stringify({appId,manifest,status:'ready'})}}, {upsert:true}).acknowledged`);
  return {installed, packageId, appId, manifestBytes, manifest};
}
