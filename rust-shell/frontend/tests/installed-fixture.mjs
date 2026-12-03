import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {access, readFile, realpath, rename, writeFile} from 'node:fs/promises';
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
