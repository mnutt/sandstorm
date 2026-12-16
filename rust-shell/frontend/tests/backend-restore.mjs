// Run in the disposable installation with the build's Node for the native
// Cap'n Proto addon. The shell itself runs with Meteor disabled.
import assert from 'node:assert/strict';
import {randomBytes} from 'node:crypto';
import {mkdir, readFile, stat, writeFile} from 'node:fs/promises';
import {createRequire} from 'node:module';
import {join} from 'node:path';
import {assertTestInstallation} from './installed-fixture.mjs';

await assertTestInstallation(process.cwd());
const {grainId, userId, appId, appVersion} = JSON.parse(process.argv[2]);
const require = createRequire(process.execPath);
const capnp = require('../node_modules/capnp.js');
const {Backend} = capnp.import(require.resolve('../usr/include/sandstorm/backend.capnp'));
const connection = capnp.connect('unix:var/sandstorm/socket/rust-shell-backend');
const backend = connection.restore(null, Backend);
const archive = randomBytes(16).toString('hex');
const target = randomBytes(16).toString('hex');
const directory = join('var/sandstorm/grains', target);
const restore = () => backend.restoreGrain(archive, userId, target);
const remove = () => backend.deleteGrain(userId, target);

try {
  const invalidIds = ['', '../escape', 'abcdefgh/other'];
  for (const invalid of invalidIds) {
    await assert.rejects(backend.uploadBackup(invalid));
    await assert.rejects(backend.restoreGrain(invalid, userId, target));
  }

  const {stream} = await backend.uploadBackup(archive);
  try {
    await stream.write(Buffer.from('not a zip archive'));
    await stream.done();
  } finally {
    stream.close();
  }
  await assert.rejects(restore());
  await assert.rejects(stat(directory), {code:'ENOENT'});

  // Rollback may only remove directories created by this restore.
  await mkdir(directory);
  const sentinel = join(directory, 'sentinel');
  await writeFile(sentinel, 'keep me');
  await assert.rejects(restore());
  assert.equal(await readFile(sentinel, 'utf8'), 'keep me');
  await remove();
  await backend.deleteBackup(archive);

  const title = 'Restore lifecycle test';
  await backend.backupGrain(archive, userId, grainId, {appId, appVersion, title});
  // Use a valid archive so a missing backup cannot explain a rejection.
  for (const invalid of invalidIds) {
    await assert.rejects(backend.restoreGrain(archive, userId, invalid));
  }
  const {info} = await restore();
  assert.equal(info.title, title);
  assert.ok((await stat(join(directory, 'sandbox'))).isDirectory());
  await remove();

  // Send both calls in order on one connection without awaiting extraction.
  await Promise.all([restore(), remove()]);
  await assert.rejects(stat(directory), {code:'ENOENT'});
} finally {
  try {
    await Promise.all([remove(), backend.deleteBackup(archive)]);
  } finally {
    backend.close();
    connection.close();
  }
}
