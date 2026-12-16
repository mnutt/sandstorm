// Installed-server recovery gate. Each scenario owns its installation.
import {assertTestInstallation, encryptFixtureValue, fixtureTokenId as idOf, seedRequestGrant, seedTestPackage} from './installed-fixture.mjs';
import assert from 'node:assert/strict';
import recoveryCases from './recovery-cases.cjs';
import {execFile, spawn} from 'node:child_process';
import {promisify} from 'node:util';
import {createInterface} from 'node:readline';
import {Readable} from 'node:stream';
import {createRequire} from 'node:module';
import {readFile, appendFile, realpath, readdir, stat, rename, mkdir, unlink, writeFile} from 'node:fs/promises';
import {fileURLToPath} from 'node:url';
import {join} from 'node:path';
import {randomBytes, generateKeyPairSync, createHash, createPrivateKey, createPublicKey, sign, verify, X509Certificate} from 'node:crypto';
import {connect as connectTls,createServer as tlsServer} from 'node:tls';
import {createServer as tcpServer, connect as tcpConnect} from 'node:net';
import {createSocket} from 'node:dgram';
import {gzipSync, inflateRawSync, deflateRawSync} from 'node:zlib';
import {createServer} from 'node:http';
import {createServer as httpsServer} from 'node:https';
import {checkPublishedFiles} from './published-files.mjs';
import {collectionsClick} from './collections-click.mjs';
import {acmeFixture} from './acme-harness.mjs';
import {ldapFixture} from './ldap-harness.mjs';
import {rpcSession, serveProbe, viewAllNotifications } from './harness.mjs';
import {incomingMailFixture,signedSmtpFixture,smtpFixture,textBody} from './smtp-harness.mjs';
import {chromium, expect} from '@playwright/test';
const exec = promisify(execFile);
const mainOrigin = 'https://local.sandstorm.io:9443';
const origin = 'https://local.sandstorm.io:9444';

async function isolated(directory) {
  assert.equal(process.env.RUN_RUST_RECOVERY, '1');
  await assertTestInstallation(directory);
}
export async function prepareRecovery(directory) {
  await isolated(directory);
  const key = join(directory,'recovery-key.pem'), cert = join(directory,'recovery-cert.pem');
  await exec('openssl',['req','-x509','-newkey','rsa:2048','-nodes','-days','1','-subj','/CN=local.sandstorm.io',
    '-addext','subjectAltName=DNS:local.sandstorm.io,DNS:*.local.sandstorm.io','-keyout',key,'-out',cert]);
  return {key:await readFile(key,'utf8'),certChain:await readFile(cert,'utf8')};
}
// Select by ancestry under this installation's supervisor. Sandstorm's user
// namespace may prevent /proc/<pid>/root inspection even for its owning user.
async function isolatedProcess(directory, kind = 'meteor', grainId, expected = 1) {
  const supervisor = Number((await readFile(join(directory, 'var/pid/sandstorm.pid'), 'utf8')).trim());
  assert.ok(Number.isSafeInteger(supervisor) && supervisor > 1);
  const processes = new Map();
  for (const name of await readdir('/proc')) {
    if (!/^\d+$/.test(name)) continue;
    try {
      const status = await readFile(`/proc/${name}/status`, 'utf8');
      const args = (await readFile(`/proc/${name}/cmdline`, 'utf8')).split('\0');
      processes.set(Number(name), {parent:Number(status.match(/^PPid:\s+(\d+)/m)?.[1]), args, name:status.match(/^Name:\s+(.+)/m)?.[1]});
    } catch { /* Process exited or belongs to another user. */ }
  }
  const matches = [];
  for (const [pid, {args, name}] of processes) {
    const matchesKind = kind === 'meteor' ? args.includes('sandstorm-main.js')
      : kind === 'gateway' ? name?.endsWith('/gtway')
      : kind === 'grain' ? args.includes('supervisor') && args.includes(grainId)
      : args.includes('/bin/sandstorm-rust-shell');
    if (!matchesKind) continue;
    let parent = processes.get(pid)?.parent;
    while (parent > 1 && parent !== supervisor) parent = processes.get(parent)?.parent;
    if (parent === supervisor) matches.push(pid);
  }
  assert.equal(matches.length, expected, `expected ${expected} ${kind} descendants of the isolated supervisor`);
  return matches[0];
}

// Keep the installed CLI's authentication and mongosh semantics, but pay for
// one shell per server lifetime instead of one per assertion or poll.
let shell;
let pending = Promise.resolve();

export async function closeMongo() {
  await pending;
  if (!shell) return;
  const {child, closed} = shell;
  shell = undefined;
  child.stdin.end();
  await closed;
}

function openMongo(directory) {
  const child = spawn(join(directory, 'sandstorm'), ['mongo']);
  const lines = createInterface({input: child.stdout})[Symbol.asyncIterator]();
  let errors = '';
  child.stderr.setEncoding('utf8').on('data', chunk => { errors += chunk; });
  child.on('error', error => { errors += error.message; });
  child.stdin.on('error', error => { errors += error.message; });
  const closed = new Promise(resolve => child.once('close', resolve));

  async function run(script) {
    // A separate line terminates the response even on a syntax error. Use a
    // fresh block for each command so declarations don't leak across calls.
    const id = randomBytes(16).toString('hex');
    child.stdin.write(`try { ${script}; print("ok:${id}"); } catch (error) { print(error); }\nprint("end:${id}")\n`);
    const output = [];
    for (;;) {
      const {value, done} = await lines.next();
      if (done) throw new Error('Isolated Mongo exited: ' + errors);
      if (value.endsWith('end:' + id)) break;
      output.push(value);
    }
    if (!output.some(line => line.endsWith('ok:' + id))) {
      throw new Error('Isolated Mongo command failed: ' + output.join('\n'));
    }
    return output.join('\n');
  }
  return {directory, child, closed, run};
}

function mongo(directory, script) {
  // Serialize concurrent callers. A failed assertion may be retried by a poll.
  const result = pending.then(async () => {
    shell ??= openMongo(directory);
    assert.equal(shell.directory, directory);
    // An incomplete REPL input must fail the test instead of hanging CI.
    const timeout = setTimeout(() => shell.child.kill(), 60000);
    try {
      return await shell.run(script);
    } finally {
      clearTimeout(timeout);
    }
  });
  pending = result.then(() => {}, () => {});
  return result;
}

function certificate(port) {
  return new Promise((resolve, reject) => {
    const socket = connectTls({host:'127.0.0.1', port, servername:'local.sandstorm.io', rejectUnauthorized:false});
    socket.setTimeout(2000, () => socket.destroy(new Error('TLS probe timed out')));
    socket.once('error', reject);
    socket.once('secureConnect', () => {
      resolve(socket.getPeerCertificate().fingerprint256);
      socket.destroy();
    });
  });
}

async function nativeTls(directory, context) {
  const original = {key:await readFile(join(directory,'recovery-key.pem'),'utf8'),
    certChain:await readFile(join(directory,'recovery-cert.pem'),'utf8')};
  const fingerprint = new X509Certificate(original.certChain).fingerprint256;
  // A freshly started gateway has no cached keys. Meteor remains SIGSTOP'ed.
  process.kill(await isolatedProcess(directory, 'gateway'), 'SIGKILL');
  const check = expected => expect.poll(async () => {
    try { return await certificate(9444); } catch { return ''; }
  }, {timeout:30000, intervals:[250,500]}).toBe(expected);
  await check(fingerprint);
  assert.equal((await context.request.get(origin + '/')).status(), 200);
  // Existing TLS survives a source restart; rotation below proves reconnection.
  process.kill(await isolatedProcess(directory, 'rust'), 'SIGKILL');
  assert.equal(await certificate(9444), fingerprint);
  await expect.poll(async () => {
    try { return (await context.request.get(origin + '/', {timeout:2000})).status(); } catch { return 0; }
  }, {timeout:30000,intervals:[250,500]}).toBe(200);
  const rotatedPath = join(directory,'recovery-rotated.pem');
  await exec('openssl',['req','-new','-x509','-key',join(directory,'recovery-key.pem'),
    '-days','1','-subj','/CN=local.sandstorm.io','-set_serial','12345',
    '-addext','subjectAltName=DNS:local.sandstorm.io,DNS:*.local.sandstorm.io','-out',rotatedPath]);
  const rotated = await readFile(rotatedPath,'utf8');
  try {
    await mongo(directory, `db.settings.updateOne({_id:'tlsKeys'},{$set:{value:${JSON.stringify({...original,certChain:rotated})}}})`);
    await check(new X509Certificate(rotated).fingerprint256);
    assert.equal(await certificate(9443), new X509Certificate(rotated).fingerprint256);
    // Explicit deletion clears keys; restoring the setting resumes TLS.
    await mongo(directory, "db.settings.deleteOne({_id:'tlsKeys'})");
    await expect.poll(async () => { try {await certificate(9444); return true;} catch {return false;} },
      {timeout:15000,intervals:[250,500]}).toBe(false);
  } finally {
    await mongo(directory, `db.settings.updateOne({_id:'tlsKeys'},{$set:{value:${JSON.stringify(original)}}},{upsert:true})`);
    await check(fingerprint);
  }
  console.log('Verified Meteor stopped: fresh gateway HTTPS, Rust restart, certificate rotation on both ports, removal and restoration');
}

async function nativeImages(directory, page, context, grainId) {
  const svg = '<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><script>globalThis.iconScriptRan=true</script><rect width="32" height="32" fill="red"/></svg>';
  await mongo(directory, `db.staticAssets.insertMany([
    {_id:'native-icon-gate',mimeType:'image/svg+xml; charset=utf-8',encoding:'gzip',refcount:1,content:BinData(0,${JSON.stringify(gzipSync(svg).toString('base64'))})},
    {_id:'native-html-gate',mimeType:'text/html',refcount:1,content:BinData(0,'PGgxPng8L2gxPg==')}
  ]); const grain=db.grains.findOne({_id:${JSON.stringify(grainId)}}); db.packages.updateOne({_id:grain.packageId},{$set:{'manifest.metadata.icons.appGrid':{assetId:'native-icon-gate'},'manifest.metadata.icons.grain':{assetId:'native-icon-gate'}}})`);
  await page.goto(origin+'/apps');
  await expect.poll(() => page.locator('.app-tile img[src="/image-assets/native-icon-gate"]').first().evaluate(img => img.naturalWidth)).toBe(32);
  await page.goto(origin+'/grains');
  await expect.poll(() => page.locator('img[src="/image-assets/native-icon-gate"]').first().evaluate(img => img.naturalWidth)).toBe(32);
  // New context: no login, no cached icons, no warmed-up Meteor response.
  const anonymous = await context.browser().newContext({ignoreHTTPSErrors:true});
  try {
    const response = await anonymous.request.get(origin+'/image-assets/native-icon-gate');
    assert.equal(response.status(),200);
    assert.equal(await response.text(),svg);
    assert.equal(response.headers()['content-type'],'image/svg+xml');
    assert.equal(response.headers()['content-encoding'],'gzip');
    assert.match(response.headers()['cache-control'],/immutable/);
    assert.equal(response.headers()['x-content-type-options'],'nosniff');
    assert.match(response.headers()['content-security-policy'],/sandbox/);
    assert.equal((await anonymous.request.get(origin+'/image-assets/native-html-gate')).status(),404);
    assert.equal((await anonymous.request.get(origin+'/profile-picture/native-icon-gate')).status(),404);
    assert.equal((await anonymous.request.get(origin+'/image-assets/missing')).status(),404);
    const document = await anonymous.newPage();
    await document.goto(origin+'/image-assets/native-icon-gate');
    assert.equal(await document.evaluate(() => typeof globalThis.iconScriptRan), 'undefined');
    assert.equal(await document.evaluate(() => {
      try { document.cookie; return 'accessible'; } catch(error) { return error.name; }
    }), 'SecurityError');
  } finally { await anonymous.close(); }
  console.log('Verified Meteor stopped: app/grain icons, anonymous gzip images, sandboxed SVG documents, MIME rejection');
}

async function deleteRestoredGrain(page, id) {
  const failure = await page.evaluate(async id => {
    const probe = await import('/grain-management-probe.js');
    for (const operation of ['trash', 'remove']) {
      try {
        await probe[operation](id);
      } catch (error) {
        return operation + ': ' + String(error);
      }
    }
    return null;
  }, id);
  assert.equal(failure, null, failure);
}

async function verifyBackendRestore(directory, page) {
  const app = await createSeededGrain(directory, page, 'Restore source');
  await expect(app.getByRole('heading', {name:'Test App'})).toBeVisible({timeout:30000});
  const grainId = new URL(page.url()).pathname.split('/')[2];
  const grain = await mongoValue(directory, `db.grains.findOne({_id:${JSON.stringify(grainId)}},
    {_id:0,userId:1,appId:1,appVersion:1})`);
  const build = process.env.SANDSTORM_NATIVE_BUILD_DIR ||
    fileURLToPath(new URL('../../../build/dev/', import.meta.url));
  await exec(join(build, 'bundle/bin/node'), [
    fileURLToPath(new URL('./backend-restore.mjs', import.meta.url)),
    JSON.stringify({grainId, ...grain}),
  ], {cwd:directory, timeout:60000});
}

async function nativeRestores(directory, page, context, grainId) {
  await serveProbe(page,'./grain-management-probe.ts','grain-management-probe.js');
  const prepare = () => page.evaluate(async () => (await import('/grain-management-probe.js')).beginRestore());
  const finish = path => page.evaluate(async path => (await import('/grain-management-probe.js')).finishRestore(path),path);
  const close = path => page.evaluate(async path => (await import('/grain-management-probe.js')).closeRestore(path),path);
  const backup = await page.evaluate(async id => (await import('/grain-management-probe.js')).prepareBackup(id),grainId);
  const archive = await (await context.request.get(origin+backup)).body();
  const upload = await prepare();
  try {
    const anonymous = await context.browser().newContext({ignoreHTTPSErrors:true});
    try { assert.equal((await anonymous.request.post(origin+upload,{headers:{Origin:origin},data:archive})).status(),401); }
    finally { await anonymous.close(); }
    assert.equal((await context.request.post(origin+upload,{headers:{Origin:'https://other.example'},data:archive})).status(),403);
    assert.equal((await context.request.post(origin+upload,{headers:{Origin:origin},data:archive})).status(),204);
    assert.equal((await context.request.post(origin+upload,{headers:{Origin:origin},data:archive})).status(),404);
    const restored = await finish(upload);
    await assert.rejects(finish(upload));
    await mongo(directory, `const source=db.grains.findOne({_id:${JSON.stringify(grainId)}}); const restored=db.grains.findOne({_id:${JSON.stringify(restored)}}); if(!restored || restored.userId!==source.userId || restored.appId!==source.appId || restored.identityId!==source.identityId) throw new Error('Restore metadata mismatch');`);
    await page.goto(origin+'/grain/'+restored);
    await page.frameLocator('iframe').last().locator('#do-test-system-api').waitFor({timeout:30000});
    await deleteRestoredGrain(page, restored);
  } finally { await close(upload); }
  await page.evaluate(() => sessionStorage.clear());
  await page.goto(origin+'/grains');
  await page.getByRole('button',{name:'Restore backup',exact:true}).click();
  await page.locator('#backup-file').setInputFiles({name:'invalid.zip',mimeType:'application/zip',buffer:Buffer.from('invalid ZIP')});
  await page.getByRole('button',{name:'Restore',exact:true}).click();
  await expect(page.getByRole('alert')).toContainText('valid Sandstorm ZIP');
  await page.getByRole('button',{name:'Cancel',exact:true}).click();
  await page.getByRole('button',{name:'Restore backup',exact:true}).click();
  await page.locator('#backup-file').setInputFiles({name:'backup.zip',mimeType:'application/zip',buffer:archive});
  await page.getByRole('button',{name:'Restore',exact:true}).click();
  await page.waitForURL(/\/grain\/[^/]+$/);
  const fromUi = new URL(page.url()).pathname.split('/')[2];
  assert.notEqual(fromUi,grainId);
  await page.frameLocator('iframe').locator('#do-test-system-api').waitFor({timeout:30000});
  await deleteRestoredGrain(page, fromUi);
  await page.evaluate(() => sessionStorage.clear());
  await page.goto(origin+'/grain/'+grainId);
  await page.frameLocator('iframe').locator('#do-test-system-api').waitFor({timeout:30000});
  console.log('Verified native restore: same-origin/auth/one-use upload, metadata, live restored app, invalid ZIP error');
}

async function nativeBackups(directory, page, context, grainId) {
  const prepare = id => page.evaluate(async id => (await import('/grain-management-probe.js')).prepareBackup(id), id);
  const path = await prepare(grainId);
  assert.equal((await context.request.head(origin+path)).status(),405);
  const anonymous = await context.browser().newContext({ignoreHTTPSErrors:true});
  try { assert.equal((await anonymous.request.get(origin+path)).status(),401); }
  finally { await anonymous.close(); }
  const response = await context.request.get(origin+path);
  assert.equal(response.status(),200);
  assert.equal((await response.body()).subarray(0,2).toString(),'PK');
  assert.equal((await context.request.get(origin+path)).status(),404);
  const upload = await page.evaluate(async () => (await import('/grain-management-probe.js')).beginRestore());
  try {
    assert.equal((await context.request.post(origin+upload,{headers:{Origin:origin},data:await response.body()})).status(),204);
    const restored = await page.evaluate(async path => (await import('/grain-management-probe.js')).finishRestore(path),upload);
    await mongo(directory, `if(!db.grains.findOne({_id:${JSON.stringify(restored)}})) throw new Error('Native restore was not published');`);
    await deleteRestoredGrain(page, restored);
  } finally { await page.evaluate(async path => (await import('/grain-management-probe.js')).closeRestore(path),upload); }
  const waitForCleanup = downloadPath => expect.poll(async () => {
    const archive = join(directory, 'var/sandstorm/backups', downloadPath.split('/').pop());
    try { await stat(archive); return false; }
    catch (error) { if (error.code === 'ENOENT') return true; throw error; }
  }, {timeout:15000}).toBe(true);
  await waitForCleanup(path);
  const expired = await prepare(grainId);
  await mongo(directory, `db.rustShellBackups.updateOne({_id:${JSON.stringify(expired.split('/').pop())}},{$set:{expires:new Date(0)}})`);
  await waitForCleanup(expired);
  assert.equal((await context.request.get(origin+expired)).status(),404);
  await mongo(directory, `db.grains.insertOne({_id:'native-backup-missing',userId:db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId,title:'Missing files',appId:'test'})`);
  try {
    await assert.rejects(prepare('native-backup-missing'));
    // A failed backup must not strand a BackingUpGrain entry in the C++ backend.
    await page.evaluate(async () => (await import('/grain-management-probe.js')).restart('native-backup-missing'));
  } finally { await mongo(directory, "db.grains.deleteOne({_id:'native-backup-missing'})"); }
  console.log('Verified Meteor stopped: native backup and restore, one-use/HEAD/anonymous admission, expiry cleanup, failed-backup recovery');
}

export async function mongoValue(directory,expression) {
  const output=await mongo(directory,`print('__NATIVE_RESULT__'+JSON.stringify(${expression}))`);
  const marker=output.lastIndexOf('__NATIVE_RESULT__');
  assert.ok(marker>=0,'Isolated Mongo returned a result');
  return JSON.parse(output.slice(marker+'__NATIVE_RESULT__'.length).split('\n')[0].trim());
}
async function verifyAutoupdate(directory, page) {
  const oldId = '8'.repeat(32);
  const release = {appId:'jekyll', name:'Jekyll', packageId:'9'.repeat(32),
    versionNumber:9, version:'2015-06-29'};
  // Cache both releases. The separate nativeMaintenance case covers SPK download.
  const manifest = {appTitle:{defaultText:release.name}, actions:[
    {input:{none:null}, title:{defaultText:'New site'}, command:{argv:['/site']}},
  ]};
  await mongo(directory, `db.packages.insertMany(${JSON.stringify([
    {_id:oldId, appId:release.appId, status:'ready', manifest:{...manifest, appVersion:8}},
    {_id:release.packageId, appId:release.appId, status:'ready', manifest:{...manifest,
      appVersion:release.versionNumber, appMarketingVersion:{defaultText:release.version}}},
  ])})`);
  await page.goto(mainOrigin + '/login');
  await page.getByRole('button', {name:'Alice (admin)', exact:true}).click();
  await expect(page.locator('.account-name')).toHaveText(/Alice/);
  const install = page.getByRole('button', {name:'Install app', exact:true});
  const open = page.getByRole('button', {name:'Open app', exact:true});
  await page.goto(mainOrigin + '/install/' + oldId);
  await install.click();
  await open.click();
  const appUrl = mainOrigin + '/apps/' + release.appId;
  await expect(page).toHaveURL(appUrl);
  const unknown = page.getByText('Version unknown', {exact:true});
  await expect(unknown).toBeVisible();
  const bell = page.getByRole('button', {name:'Notifications', exact:true});
  const unread = bell.getByLabel('Unread notifications');
  await expect(unread).toHaveCount(0);

  const index = createServer((req, res) => {
    if (req.url !== '/apps/index.json') return res.writeHead(404).end();
    res.writeHead(200, {'Content-Type':'application/json'});
    res.end(JSON.stringify({apps:[release]}));
  });
  await new Promise(resolve => index.listen(0, '127.0.0.1', resolve));
  try {
    await mongo(directory, `
      db.settings.updateOne({_id:'appIndexUrl'},{$set:{value:'http://127.0.0.1:${index.address().port}'}},{upsert:true});
      db.settings.updateOne({_id:'ipBlacklist'},{$set:{value:''}},{upsert:true});
      db.rustShellMaintenance.updateOne({_id:'appIndex'},{$inc:{revision:1},$set:{nextRun:new Date(0)}},{upsert:true});
      db.settings.updateOne({_id:'appUpdatesEnabled'},{$set:{value:true}},{upsert:true});`);
    await expect(unread).toBeVisible({timeout:30000});
    await expect(unknown).toBeVisible();
    await bell.click();
    const preview = page.getByRole('dialog', {name:'Notifications'});
    await expect(preview.getByRole('heading', {name:'Review updates'})).toHaveCount(1);
    await expect(preview).toContainText(release.name);
    await preview.getByRole('link', {name:'Review updates'}).click();
    await page.getByRole('listitem').filter({hasText:release.name})
      .getByRole('button', {name:'Review update'}).click();
    await expect(page.getByText('Version ' + release.version, {exact:true})).toBeVisible();
    await install.click();
    await open.click();
    await expect(page).toHaveURL(appUrl);
    await page.reload();
    await expect(page.getByText('Version ' + release.version, {exact:true})).toBeVisible();
    await viewAllNotifications(page);
    await expect(page.getByText('You have no notifications.')).toBeVisible();
  } finally {
    await new Promise(resolve => index.close(resolve));
  }
}

async function nativeMaintenance(directory,page,context,grainId) {
  const bytes=await readFile(fileURLToPath(new URL('../../../build/dev/packages/test-app.spk',import.meta.url)));
  const id=createHash('sha256').update(bytes).digest('hex').slice(0,32);
  const original=await mongoValue(directory,`(()=>{const pkg=db.packages.findOne({_id:${JSON.stringify(id)}});return {appId:pkg.appId,version:Number(pkg.manifest.appVersion)};})()`);
  let indexRequests=0, downloads=0;
  const server=createServer((req,res)=>{
    if(req.url==='/apps/index.json') {
      ++indexRequests;
      res.writeHead(200,{'Content-Type':'application/json'});
      res.end(JSON.stringify({apps:[{appId:original.appId,packageId:id,versionNumber:original.version,name:'Native automatic update',version:'test'}]}));
    } else if(req.url==='/packages/'+id) {
      ++downloads;res.writeHead(200,{'Content-Length':bytes.length});res.end(bytes);
    } else {res.writeHead(404);res.end();}
  });
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  const base=`http://127.0.0.1:${server.address().port}`;
  const packagePath=join(directory,'var/sandstorm/apps',id),saved=join(directory,'native-maintenance-package');
  await rename(packagePath,saved);
  try {
    await mongo(directory,`db.settings.find({_id:{$in:['appUpdatesEnabled','appIndexUrl','ipBlacklist']}}).forEach(row=>db.rustShellMaintenanceTestSettings.insertOne(row));
      db.settings.updateOne({_id:'appUpdatesEnabled'},{$set:{value:false}},{upsert:true});
      db.settings.updateOne({_id:'appIndexUrl'},{$set:{value:${JSON.stringify(base)}}},{upsert:true});
      db.settings.updateOne({_id:'ipBlacklist'},{$set:{value:''}},{upsert:true});
      const owner=db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId;
      db.userActions.insertOne({_id:'native-maintenance-action',userId:owner,appId:${JSON.stringify(original.appId)},appVersion:${original.version-1}});
      db.appIndex.deleteOne({_id:${JSON.stringify(original.appId)}});db.packages.deleteOne({_id:${JSON.stringify(id)}});
      db.rustShellMaintenance.updateOne({_id:'appIndex'},{$inc:{revision:1},$set:{nextRun:new Date(0)}},{upsert:true});
      db.settings.updateOne({_id:'appUpdatesEnabled'},{$set:{value:true}});`);
    await expect.poll(async ()=>{
      try {await mongo(directory,`const pkg=db.packages.findOne({_id:${JSON.stringify(id)}}); if(!pkg || pkg.status!=='ready' || !pkg.rustShellUpdateNotified) throw new Error('Update pending');`);return true;} catch {return false;}
    },{timeout:30000,intervals:[100,250,500]}).toBe(true);
    assert.ok(indexRequests>0 && downloads>0,'Rust must fetch the index and SPK');
    const key=await mongoValue(directory,`db.notifications.findOne({['appUpdates.'+${JSON.stringify(original.appId)}+'.packageId']:${JSON.stringify(id)}})._id`);
    await mongo(directory,`db.notifications.updateOne({_id:${JSON.stringify(key)}},{$set:{isUnread:false}});db.rustShellMaintenance.updateOne({_id:'appIndex'},{$inc:{revision:1},$set:{nextRun:new Date(0)}});`);
    await expect.poll(()=>indexRequests).toBeGreaterThan(1);
    await expect.poll(async ()=> {
      try {await mongo(directory,`if(db.rustShellMaintenance.findOne({_id:'appIndex'}).nextRun<=new Date()) throw new Error('Refresh pending');`);return true;}catch{return false;}
    }).toBe(true);
    await mongo(directory,`if(db.notifications.findOne({_id:${JSON.stringify(key)}}).isUnread) throw new Error('Update was notified twice');`);
    await serveProbe(page,'./notification-probe.ts','notification-probe.js');
    assert.equal(await page.evaluate(async key=>(await import('/notification-probe.js')).dismiss(key),key),true);
    await mongo(directory,`if(db.notifications.findOne({_id:${JSON.stringify(key)}})) throw new Error('Update notification not dismissed');`);
    // Cleanup must resume from its durable claim after a backend outage and Rust restart.
    const garbage='5'.repeat(32),path=join(directory,'var/sandstorm/apps',garbage);
    await mkdir(path);await writeFile(join(path,'probe'),'unused package');
    const socket=join(directory,'var/sandstorm/socket/rust-shell-backend'),held=socket+'.maintenance-test';
    await rename(socket,held);
    try {
      await mongo(directory,`db.staticAssets.insertOne({_id:'native-maintenance-icon',refcount:1,mimeType:'image/png',content:BinData(0,'AA==')}); db.packages.insertOne({_id:${JSON.stringify(garbage)},status:'ready',appId:'native-unused-package',shouldCleanup:true,manifest:{metadata:{icons:{appGrid:{assetId:'native-maintenance-icon'}}}}});`);
      await expect.poll(async ()=>{
        try {await mongo(directory,`if(db.packages.findOne({_id:${JSON.stringify(garbage)}}).status!=='delete') throw new Error('Cleanup not claimed');`);return true;}catch{return false;}
      }).toBe(true);
    } finally {await rename(held,socket);}
    process.kill(await isolatedProcess(directory,'rust'),'SIGKILL');
    // Filesystem removal can precede the crash. Wait for the restarted worker
    // to acknowledge both the package and its asset within the restart window.
    await expect.poll(async () => ({
      files: await stat(path).then(() => true, error => {
        if (error.code === 'ENOENT') return false;
        throw error;
      }),
      metadata: await mongoValue(directory, `db.packages.countDocuments({_id:${JSON.stringify(garbage)}})
        + db.staticAssets.countDocuments({_id:'native-maintenance-icon'})`),
    }), {timeout:30000}).toEqual({files:false, metadata:0});
    await expect.poll(() => rpcSession(context, origin).then(s => !!s.account, () => false), {timeout:30000}).toBe(true);
    console.log('Verified Meteor stopped: automatic app-index download, update notification/dismissal, deduplication, and durable package/asset cleanup');
  } finally {
    await mongo(directory,`db.settings.updateOne({_id:'appUpdatesEnabled'},{$set:{value:false}});db.userActions.deleteOne({_id:'native-maintenance-action'});db.settings.deleteMany({_id:{$in:['appUpdatesEnabled','appIndexUrl','ipBlacklist']}});db.rustShellMaintenanceTestSettings.find().forEach(row=>db.settings.insertOne(row));db.rustShellMaintenanceTestSettings.drop();`);
    await new Promise(resolve=>server.close(resolve));
    try{await stat(packagePath);}catch{await rename(saved,packagePath);}
  }
}

async function nativeInstaller(directory,page,context) {
  const bytes=await readFile(fileURLToPath(new URL('../../../build/dev/packages/test-app.spk',import.meta.url)));
  const id=createHash('sha256').update(bytes).digest('hex').slice(0,32);
  const status=id=>page.evaluate(async id=>(await import('/installation-probe.js')).read(id),id);
  const request=(id,url,retry=true)=>page.evaluate(async ({id,url,retry})=>(await import('/installation-probe.js')).request(id,url,retry),{id,url,retry});
  const waitStage=(id,stage)=>expect.poll(async ()=>(await status(id)).stage,{timeout:30000,intervals:[100,250,500]}).toBe(stage);
  assert.equal((await context.request.post(origin+'/upload-package',{headers:{Origin:'https://attacker.test'},data:'bad'})).status(),403);
  assert.equal((await context.request.post(origin+'/upload-package',{headers:{Origin:origin,Cookie:''},data:'bad'})).status(),401);
  assert.equal((await context.request.post(origin+'/upload-package',{headers:{Origin:origin},data:'not an SPK'})).status(),400);
  await mongo(directory,`db.packages.updateOne({_id:${JSON.stringify(id)}},{$set:{status:'failed'},$unset:{manifest:''}});`);
  await page.route('**/native-installer-test.spk',route=>route.fulfill({status:200,body:bytes,contentType:'application/octet-stream'}));
  const uploaded=await page.evaluate(async ()=>{
    const body=await (await fetch('/native-installer-test.spk')).blob();
    const response=await fetch('/upload-package',{method:'POST',body});
    return {status:response.status,id:await response.text()};
  });
  assert.deepEqual(uploaded,{status:200,id});
  await waitStage(id,6);
  assert.ok((await status(id)).title);
  await mongo(directory,`const pkg=db.packages.findOne({_id:${JSON.stringify(id)}}); if(!pkg.rustShellInstaller || !pkg.manifest.continueCommand.argv.length) throw new Error('Native manifest missing');`);
  // Remove only this disposable server's package, forcing an actual HTTP download.
  const path=join(directory,'var/sandstorm/apps',id), saved=join(directory,'native-installer-package');
  await rename(path,saved);
  let resumeRequests=0;
  const server=createServer((req,res)=>{
    if(req.url==='/resume' && ++resumeRequests===1) {
      res.writeHead(200,{'Content-Type':'application/octet-stream','Content-Length':bytes.length});
      res.flushHeaders();
      return;
    }
    if(req.url==='/redirect') {res.writeHead(302,{Location:'/package'});res.end();}
    else if(req.url==='/blocked') {res.writeHead(302,{Location:`http://127.0.0.2:${server.address().port}/package`});res.end();}
    else {res.writeHead(200,{'Content-Type':'application/octet-stream','Content-Length':bytes.length});res.end(bytes);}
  });
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  const base=`http://127.0.0.1:${server.address().port}`;
  const mismatch='9'.repeat(32), blocked='8'.repeat(32);
  try {
    await mongo(directory,`db.packages.updateOne({_id:${JSON.stringify(id)}},{$set:{status:'failed'}}); db.settings.updateOne({_id:'ipBlacklist'},[{$set:{nativeInstallerOriginal:'$value',value:'127.0.0.0/8'}}]);`);
    await request(id,base+'/package');
    await waitStage(id,7);
    assert.match((await status(id)).error,/network policy/);
    await mongo(directory,`db.settings.updateOne({_id:'ipBlacklist'},{$set:{value:'127.0.0.2/32'}});`);
    await request(blocked,base+'/blocked',false);
    await waitStage(blocked,7);
    assert.match((await status(blocked)).error,/network policy/);
    await request(mismatch,base+'/package',false);
    await waitStage(mismatch,7);
    assert.match((await status(mismatch)).error,/verification failed/);
    await request(id,base+'/resume');
    await expect.poll(()=>resumeRequests).toBe(1);
    process.kill(await isolatedProcess(directory,'rust'),'SIGKILL');
    await expect.poll(() => rpcSession(context, origin).then(s => !!s.account, () => false), {timeout:30000,intervals:[250,500]}).toBe(true);
    await waitStage(id,6);
    assert.ok(resumeRequests>=2,'Pending package download must resume after Rust restarts');
    // A ready package can be requested again without starting another download.
    await request(id,base+'/redirect');
    await waitStage(id,6);
    await stat(path);
    console.log('Verified Meteor stopped: native SPK upload, manifest publication, download restart recovery, hash validation, and redirect SSRF policy');
  } finally {
    await new Promise(resolve=>server.close(resolve));
    await mongo(directory,`db.settings.updateOne({_id:'ipBlacklist',nativeInstallerOriginal:{$exists:true}},[{$set:{value:'$nativeInstallerOriginal'}},{$unset:'nativeInstallerOriginal'}]); db.packages.deleteMany({_id:{$in:[${JSON.stringify(mismatch)},${JSON.stringify(blocked)}]}});`);
    try {await stat(path);} catch {await rename(saved,path);}
    await page.unroute('**/native-installer-test.spk');
  }
}

async function nativeCredentialLink(directory,page,grainId) {
  const saved=await mongoValue(directory,'db.settings.findOne({_id:"emailToken"})');
  const email='native-link@example.test',code='native-credential-link-test';
  const digest=createHash('sha256').update(code).digest('hex');
  await mongo(directory,`db.settings.updateOne({_id:'emailToken'},{$set:{value:true}},{upsert:true});
    db.users.insertOne({_id:'native-link-email',type:'credential',profile:{name:'Native link'},services:{email:{email:${JSON.stringify(email)},tokens:[{algorithm:'sha-256-scoped-v1',purpose:{kind:'link',account:db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId,allowLogin:true},digest:${JSON.stringify(digest)},createdAt:new Date()}]}}});`);
  try {
    await serveProbe(page,'./account-probe.ts','account-probe.js');
    assert.deepEqual(await page.evaluate(async ({email,code})=>(await import('/account-probe.js')).linkEmail(email,code),{email,code}),
      {invalid:true,linked:true,replay:true,unlinked:true});
    await mongo(directory,`const account=db.users.findOne({_id:db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId});
      if(account.loginCredentials.some(c=>c.id==='native-link-email')) throw new Error('Unlink was not persisted');
      if(db.users.findOne({_id:'native-link-email'}).services.email.tokens.length) throw new Error('Email code was not consumed');`);
    console.log('Verified Meteor stopped: native one-use email code verification, transactional link, replay rejection and unlink through browser RPC');
  } finally {
    await mongo(directory,`db.users.deleteOne({_id:'native-link-email'});db.settings.deleteOne({_id:'emailToken'});`);
    if(saved) await mongo(directory,`db.settings.insertOne(${JSON.stringify(saved)});`);
  }
}

async function nativeEmailDelivery(directory,page,context,ownerId) {
  const ids=['smtpConfig','serverTitle','emailToken'];
  const saved=await mongoValue(directory,`db.settings.find({_id:{$in:${JSON.stringify(ids)}}}).toArray()`);
  const smtp=await signedSmtpFixture(join(directory,'recovery-cert.pem'), join(directory,'recovery-key.pem'));
  const email='native-delivery@example.test';
  let viewer;
  try {
    await mongo(directory,`db.settings.deleteMany({_id:{$in:${JSON.stringify(ids)}}});db.settings.insertMany([
      {_id:'emailToken',value:true},{_id:'serverTitle',value:'Native SMTP test'},
      {_id:'smtpConfig',value:{hostname:'127.0.0.1',port:${smtp.port},returnAddress:'sandstorm@example.test'}}]);`);
    await serveProbe(page,'./account-probe.ts','email-delivery-probe.js');
    const send=()=>page.evaluate(async email=>(await import('/email-delivery-probe.js')).sendEmail(email),email);
    assert.deepEqual(await send(),{sent:true,error:''});
    assert.equal(smtp.messages.length,1);
    const link=new URL(textBody(smtp.messages[0].raw).match(/https:\/\/[^\s]+/)[0]);
    assert.equal(link.origin,origin);assert.equal(link.pathname,'/account');assert.equal(link.search,'');
    const params=new URLSearchParams(link.hash.slice(1)),code=params.get('code');
    assert.equal(params.get('email'),email);assert.match(code,/^[a-zA-Z0-9]{12}$/);
    const digest=createHash('sha256').update(code).digest('hex');
    await mongo(directory,`const c=db.users.findOne({'services.email.email':${JSON.stringify(email)}});
      if(c._id!==${JSON.stringify(createHash('sha256').update('email:'+email).digest('hex'))}||c.services.email.tokens.length!==1||c.services.email.tokens[0].digest!==${JSON.stringify(digest)})throw new Error('Native code issuance mismatch');`);
    smtp.startTls=true;smtp.reject=true;
    await mongo(directory,`db.settings.updateOne({_id:'smtpConfig'},{$set:{'value.auth':{user:'fixture',pass:'password'},'value.caPem':${JSON.stringify(smtp.caPem)}}});`);
    const failure=await send();assert.equal(failure.sent,false);assert.match(failure.error,/Could not send the email/);
    assert.equal(smtp.authentications,1,'SMTP STARTTLS authentication');assert.equal(smtp.messages.length,2,'SMTP accepted and rejected attempts');assert.deepEqual(smtp.errors,[]);
    await mongo(directory,`const tokens=db.users.findOne({'services.email.email':${JSON.stringify(email)}}).services.email.tokens;
      if(tokens.length!==1||tokens[0].digest!==${JSON.stringify(digest)})throw new Error('Failed SMTP delivery damaged the previous code');`);
    viewer=await context.newPage();
    const wrong=new URL(link);const wrongParams=new URLSearchParams(params);wrongParams.set('account','another-account');wrong.hash=wrongParams.toString();
    await viewer.goto(wrong.href);await viewer.getByText(/This verification link belongs to another account/).waitFor();
    await viewer.goto(link.href);await expect(viewer.locator('#verification-code')).toHaveValue(code);
    assert.equal(new URL(viewer.url()).hash,'');
    await viewer.getByRole('button',{name:'Verify email',exact:true}).click();
    await expect(viewer.locator('#verification-code')).toHaveCount(0);
    await mongo(directory,`const account=db.users.findOne({_id:${JSON.stringify(ownerId)}});
      const credential=db.users.findOne({'services.email.email':${JSON.stringify(email)}});
      if(!account.loginCredentials.some(c=>c.id===credential._id)||credential.services.email.tokens.length)throw new Error('Native mail link was not verified');`);
    console.log('Verified Meteor stopped: SMTP delivery, STARTTLS/authentication, failure cleanup, native email link confirmation and wrong-account rejection');
    smtp.reject=false;
    const original=(await rpcSession(context, origin)).account.key;
    for (const [address,existing] of [[email,true],['native-new-login@example.test',false]]) {
      const anonymous=await context.browser().newContext({ignoreHTTPSErrors:true});
      try {
        const post=(operation,data,requestOrigin=origin)=>anonymous.request.post(origin+'/auth/native',{headers:{Origin:requestOrigin},data:{operation,data}});
        assert.equal((await post('sendEmail',{email:address})).status(),403,'Login requires flow cookie');
        assert.equal((await anonymous.request.get(origin+'/auth/options')).status(),200);
        assert.equal((await post('sendEmail',{email:address},'https://other.example')).status(),403,'Login requires same origin');
        if (existing) {
          smtp.reject = true;
          const attempts = smtp.messages.length;
          for (let i = 0; i < 4; ++i) {
            const failed = await post('sendEmail', {email:address});
            assert.equal(failed.status(), 424);
            assert.match(await failed.text(), /SMTP settings/);
          }
          assert.equal(smtp.messages.length, attempts + 4, 'Failed deliveries must release pending code slots');
          assert.equal(await mongoValue(directory, `db.users.findOne({'services.email.email':${JSON.stringify(address)}}).services.email.tokens.length`), 0);
          smtp.reject = false;
        }
        const sent=await post('sendEmail',{email:address});assert.equal(sent.status(),200);assert.deepEqual(await sent.json(),{sent:true});
        const link=new URL(textBody(smtp.messages.at(-1).raw).match(/https:\/\/[^\s]+/)[0]);
        assert.equal(link.pathname,'/login');assert.equal(link.search,'');
        const code=new URLSearchParams(link.hash.slice(1)).get('code');
        const login=await anonymous.newPage();await login.goto(link.href);
        await expect(login.locator('#sign-in-code')).toHaveValue(code);
        assert.equal(new URL(login.url()).hash,'');
        assert.equal((await rpcSession(anonymous, origin)).account, null,'Email link must not sign in automatically');
        await login.getByRole('button',{name:'Sign in',exact:true}).click();
        await expect.poll(async()=>new URL(login.url()).pathname).toBe('/grains');
        const account=(await rpcSession(anonymous, origin)).account;
        if(existing)assert.equal(account.key,original,'Email reopens original account');
        else assert.notEqual(account.key,original,'Unlinked email creates its own account');
        await anonymous.request.get(origin+'/auth/options');
        assert.equal((await post('email',{email:address,code})).status(),403,'Email code is one-use');
      } finally { await anonymous.close(); }
    }
    const attempt = randomBytes(32).toString('hex');
    const domain = 'mail-consent.test';
    const token = randomBytes(32).toString('hex');
    const tokenHash = createHash('sha256').update(token).digest('base64');
    const visitor = await context.browser().newContext({ignoreHTTPSErrors:true});
    try {
      await mongo(directory,`db.standaloneDomains.insertOne({_id:'${domain}',token:'${token}'});
        db.rustShellStandaloneLogins.insertOne({_id:'${attempt}',phase:'pending',domain:'${domain}',
          origin:'https://${domain}',path:'/folder',tokenHash:'${tokenHash}',expires:new Date(Date.now()+300000)})`);
      const request = await visitor.newPage();
      await request.goto(origin+'/login?standalone='+attempt);
      await request.getByLabel('Email address',{exact:true}).fill(email);
      await request.getByRole('button',{name:'Send sign-in code'}).click();
      await expect(request.locator('#sign-in-code')).toBeVisible();
      const emailed = new URL(textBody(smtp.messages.at(-1).raw).match(/https:\/\/[^\s]+/)[0]);
      assert.equal(emailed.searchParams.get('standalone'),attempt);
      const confirmation = await visitor.newPage();
      await confirmation.goto(emailed.href);
      await confirmation.getByRole('button',{name:'Sign in',exact:true}).click();
      await expect(confirmation).toHaveURL(origin+'/_sandstorm/standalone/authorize?id='+attempt);
      await expect(confirmation.getByRole('heading',{name:'Share your Sandstorm identity?'})).toBeVisible();
    } finally {
      await visitor.close();
      await mongo(directory,`db.rustShellStandaloneLogins.deleteOne({_id:'${attempt}'});
        db.standaloneDomains.deleteOne({_id:'${domain}',token:'${token}'})`);
    }
    if (process.env.RUST_RECOVERY_CASE === 'login-providers') {
      const {verifyAccountLinking} = await import('./account-linking.mjs');
      await verifyAccountLinking(viewer, origin, smtp, email, address => mongo(directory,
        `db.users.updateOne({'services.email.email':${JSON.stringify(address)}},
          {$set:{'services.email.tokens.0.createdAt':new Date(Date.now()-7200000)}})`));
    }
    console.log('Verified Meteor stopped: native email sign-in, existing-account selection, new-account creation, CSRF admission, fragment confirmation and replay rejection');
  } finally {
    if(viewer)await viewer.close();await smtp.close();
    await mongo(directory,`const credential=db.users.findOne({'services.email.email':${JSON.stringify(email)}});
      if(credential){db.users.updateOne({_id:${JSON.stringify(ownerId)}},{$pull:{loginCredentials:{id:credential._id},nonloginCredentials:{id:credential._id}}});db.users.deleteOne({_id:credential._id});}
      db.settings.deleteMany({_id:{$in:${JSON.stringify(ids)}}});`);
    await mongo(directory,`const credential=db.users.findOne({'services.email.email':'native-new-login@example.test'});
      if(credential){const account=db.users.findOne({'loginCredentials.id':credential._id});if(account){db.userActions.deleteMany({userId:account._id});db.rustShellLinkedSessions.deleteMany({accountId:account._id});db.users.deleteOne({_id:account._id});}db.users.deleteOne({_id:credential._id});}`);
    if(saved.length)await mongo(directory,`db.settings.insertMany(${JSON.stringify(saved)});`);
  }
}

async function nativeLoginHandoff(directory, context, meteorToken) {
  const client = await context.browser().newContext({ignoreHTTPSErrors:true});
  const source = randomBytes(32).toString('hex');
  const loginHash = token => createHash('sha256').update(token).digest('base64');
  const sourceHash = loginHash(source);
  const accountId = await mongoValue(directory,`db.users.findOne({"services.resume.loginTokens.hashedToken":${JSON.stringify(loginHash(meteorToken))}})._id`);
  const removeSource = () => mongo(directory,`db.users.updateOne({_id:${JSON.stringify(accountId)}},{$pull:{"services.resume.loginTokens":{hashedToken:${JSON.stringify(sourceHash)}}}})`);
  try {
    // Use a separate Meteor login for this account so the fixture can revoke
    // its source token without affecting the rest of the recovery suite.
    await mongo(directory,`db.users.updateOne({_id:${JSON.stringify(accountId)}},{$push:{"services.resume.loginTokens":{hashedToken:${JSON.stringify(sourceHash)},when:new Date()}}})`);
    const legacy = await client.newPage();
    await legacy.goto(mainOrigin);
    await legacy.waitForFunction(()=>globalThis.Meteor?.loginWithToken);
    await legacy.evaluate(token=>new Promise((resolve,reject)=>Meteor.loginWithToken(token,err=>err?reject(err):resolve())),source);
    await client.request.get(origin+'/auth/options');
    const oldLogin = await client.request.post(origin+'/auth/native',{headers:{Origin:origin},data:{operation:'dev',data:{name:'Bob'}}});
    assert.equal(oldLogin.status(),200);
    const oldToken = (await client.cookies()).find(c=>c.name==='__Host-sandstorm-rust-session').value;
    await client.request.get(origin+'/auth/options');
    const nativeFlow = (await client.cookies()).find(c=>c.name==='__Host-sandstorm-rust-flow').value;
    const approval = randomBytes(32).toString('hex');
    const start = await client.request.get(origin+'/auth/start?standalone='+approval,{maxRedirects:0});
    const handoff = (await client.cookies()).find(c=>c.name==='__Host-sandstorm-rust-handoff').value;
    assert.equal((await client.cookies()).find(c=>c.name==='__Host-sandstorm-rust-flow').value,nativeFlow);
    const state = new URL(start.headers().location).searchParams.get('state');
    const issue = () => legacy.evaluate(s=>Meteor.callAsync('createRustShellGrant',s),state);
    const code = await issue(), expired = await issue(), revoked = await issue();
    await mongo(directory,`db.rustShellLoginGrants.updateOne({_id:${JSON.stringify(createHash('sha256').update(expired).digest('hex'))}},{$set:{expires:new Date(0)}})`);
    const post = (code, requestOrigin=mainOrigin) => client.request.post(origin+'/auth/login',{
      headers:{Origin:requestOrigin,Cookie:`__Host-sandstorm-rust-handoff=${handoff}; __Host-sandstorm-rust-session=${oldToken}`},
      form:{code,state},maxRedirects:0,
    });
    const pid = await isolatedProcess(directory);
    process.kill(pid,'SIGSTOP');
    try {
      assert.equal((await post(code,origin)).status(),403);
      assert.equal((await post(expired)).status(),401);
      const results = await Promise.all([post(code),post(code)]);
      assert.deepEqual(results.map(r=>r.status()).sort(),[303,401]);
      assert.equal(results.find(r=>r.status()===303).headers().location,'/_sandstorm/standalone/authorize?id='+approval);
      assert.equal((await client.cookies()).find(c=>c.name==='__Host-sandstorm-rust-flow').value,nativeFlow);
      assert.equal((await rpcSession(client, origin)).account.key,createHash('sha256').update(accountId).digest('hex'));
      assert.equal((await rpcSession(client, origin, oldToken)).account, null);
      await removeSource();
      assert.equal((await post(revoked)).status(),401);
      assert.equal((await rpcSession(client, origin)).account, null);
      console.log('Verified native main-shell handoff with Meteor paused, single redemption, account switching and source revocation');
    } finally { process.kill(pid,'SIGCONT'); }
  } finally {
    await client.close();
    await removeSource();
  }
}

async function nativeLoginOptions(directory,context) {
  const ids=['devAccounts','emailToken','ldap','github','google','oidc','saml'];
  const saved=await mongoValue(directory,`db.settings.find({_id:{$in:${JSON.stringify(ids)}}}).toArray()`);
  const anonymous=await context.browser().newContext({ignoreHTTPSErrors:true});
  try {
    await mongo(directory,`db.settings.deleteMany({_id:{$in:${JSON.stringify(ids)}}});`);
    const response=await anonymous.request.get(origin+'/auth/options');
    assert.equal(response.status(),200);
    assert.equal(response.headers()['cache-control'],'no-store');
    assert.deepEqual(await response.json(),{hasMainShell:true,email:false,dev:true,ldap:false,github:false,google:false,oidc:false,saml:false});
    const flow=(await anonymous.cookies()).find(cookie=>cookie.name==='__Host-sandstorm-rust-flow');
    assert.ok(flow && flow.secure && flow.httpOnly && flow.sameSite==='Lax');
    assert.match(flow.value,/^[a-f0-9]{64}$/);
    assert.ok(!(await anonymous.cookies()).some(cookie=>cookie.name==='__Host-sandstorm-rust-session'));
    for (const operation of ['oauthStart','oauthFinish','oauthCancel']) {
      for (const [data,message] of [[{},'Invalid OAuth request.'],[{provider:'unknown'},'Invalid provider.']]) {
        const invalid = await anonymous.request.post(origin+'/auth/native',{headers:{Origin:origin},data:{operation,data}});
        assert.equal(invalid.status(),400);
        assert.deepEqual(await invalid.json(),{error:message});
      }
    }
    await mongo(directory,`db.settings.insertMany(${JSON.stringify(ids)}.map(id=>({_id:id,value:id!=='devAccounts',private:'not-public'})));`);
    const changed=await anonymous.request.get(origin+'/auth/options');
    assert.deepEqual(await changed.json(),{hasMainShell:true,email:true,dev:false,ldap:true,github:true,google:true,oidc:true,saml:true});
    assert.equal((await anonymous.cookies()).find(cookie=>cookie.name===flow.name).value,flow.value);
    console.log('Verified Meteor stopped: anonymous native login options, bundled dev-account fallback, live overrides and private flow cookie');
  } finally {
    await anonymous.close();
    await mongo(directory,`db.settings.deleteMany({_id:{$in:${JSON.stringify(ids)}}});`);
    if(saved.length) await mongo(directory,`db.settings.insertMany(${JSON.stringify(saved)});`);
  }
}

async function nativeOAuthLogin(directory, context, page, provider) {
  const saved = await mongoValue(directory, `db.settings.findOne({_id:${JSON.stringify(provider)}})`);
  const configs = await mongoValue(directory, `db.meteor_accounts_loginServiceConfiguration.find({service:${JSON.stringify(provider)}}).toArray()`);
  const browser = await context.browser().newContext({ignoreHTTPSErrors:true});
  const stranger = await context.browser().newContext({ignoreHTTPSErrors:true});
  const post = (client, operation, request) => client.request.post(origin+'/auth/native', {
    headers:{Origin:origin}, data:{operation, data:{provider, ...(request ? {request} : {})}},
  });
  const callback = (request, extra) => browser.request.get(mainOrigin+'/_oauth/'+provider+'?'+new URLSearchParams({state:request,...extra}), {maxRedirects:0});
  try {
    await mongo(directory, `db.settings.updateOne({_id:${JSON.stringify(provider)}},{$set:{value:true}},{upsert:true});
      db.meteor_accounts_loginServiceConfiguration.deleteMany({service:${JSON.stringify(provider)}});
      db.meteor_accounts_loginServiceConfiguration.insertOne({service:${JSON.stringify(provider)},clientId:"native-test",secret:"private-test-secret"});`);
    await browser.request.get(origin+'/auth/options');
    await stranger.request.get(origin+'/auth/options');
    const start = async () => {
      const response = await post(browser,'oauthStart');
      assert.equal(response.status(),200);
      const value = await response.json();
      const url = new URL(value.url);
      assert.equal(url.origin,provider === 'github' ? 'https://github.com' : 'https://accounts.google.com');
      assert.equal(url.searchParams.get('redirect_uri'),mainOrigin+'/_oauth/'+provider);
      assert.equal(url.searchParams.get('code_challenge_method'),'S256');
      assert.equal(url.searchParams.get('scope'),provider === 'github' ? 'user:email' : 'email profile');
      assert.equal(url.searchParams.get('state'),value.request);
      assert.ok(!JSON.stringify(value).includes('private-test-secret'));
      return value.request;
    };
    const canceled = await start();
    assert.equal((await post(stranger,'oauthFinish',canceled)).status(),403);
    assert.equal((await post(browser,'oauthCancel',canceled)).status(),200);
    assert.equal((await callback(canceled,{code:'must-not-exchange'})).status(),410);
    const denied = await start();
    const response = await callback(denied,{error:'access_denied'});
    assert.equal(response.status(),303);
    assert.equal(response.headers().location,origin+'/oauth-complete');
    assert.equal((await post(browser,'oauthFinish',denied)).status(),424);
    assert.equal((await callback(denied,{error:'access_denied'})).status(),410);
    await serveProbe(page,'./account-probe.ts','oauth-probe.js');
    const accountAttempt = (operation, request = '') => page.evaluate(async ({operation, request, provider}) =>
      (await import('/oauth-probe.js')).oauthAttempt(operation, request, provider), {operation, request, provider});
    const linked = await accountAttempt('start');
    assert.equal(linked.ok,true);
    assert.equal((await post(browser,'oauthFinish',linked.request)).status(),403,'Login cannot consume account-link attempt');
    assert.equal((await callback(linked.request,{error:'access_denied'})).status(),303);
    assert.equal((await accountAttempt('finish',linked.request)).ok,false);
    const linkCanceled = await accountAttempt('start');
    assert.equal((await accountAttempt('cancel',linkCanceled.request)).ok,true);
    assert.equal((await callback(linkCanceled.request,{code:'must-not-exchange'})).status(),410);
    const disabled = await start();
    await mongo(directory,`db.settings.updateOne({_id:${JSON.stringify(provider)}},{$set:{value:false}});`);
    assert.deepEqual(await (await post(browser,'oauthFinish',disabled)).json(),{pending:true});
    assert.equal((await callback(disabled,{code:'must-not-exchange'})).status(),303);
    assert.equal((await post(browser,'oauthFinish',disabled)).status(),424);
    console.log(`Verified Meteor stopped: native ${provider} start, PKCE, original callback gateway routing, browser binding, cancellation, denial, replay and provider disablement`);
  } finally {
    await browser.close(); await stranger.close();
    await mongo(directory,`db.settings.deleteOne({_id:${JSON.stringify(provider)}}); db.meteor_accounts_loginServiceConfiguration.deleteMany({service:${JSON.stringify(provider)}});`);
    if(saved) await mongo(directory,`db.settings.insertOne(${JSON.stringify(saved)});`);
    if(configs.length) await mongo(directory,`db.meteor_accounts_loginServiceConfiguration.insertMany(${JSON.stringify(configs)});`);
  }
}

async function nativeOidcLogin(directory, context, page) {
  const saved = await mongoValue(directory,'db.settings.findOne({_id:"oidc"})');
  const configs = await mongoValue(directory,'db.meteor_accounts_loginServiceConfiguration.find({service:"oidc"}).toArray()');
  const anonymous = await context.browser().newContext({ignoreHTTPSErrors:true});
  const key = createPrivateKey(await readFile(new URL('../../server/tests/fixtures/oidc-test-key.pem',import.meta.url)));
  const jwk = {...createPublicKey(key).export({format:'jwk'}),kid:'fixture',use:'sig',alg:'RS256'};
  let issuer, nonce, challenge, exchanges = 0;
  const errors = [];
  const provider = createServer(async (request,response) => {
    try {
      let body;
      if(request.url==='/keys') body={keys:[jwk]};
      else if(request.url==='/token') {
        const chunks=[];for await(const chunk of request) chunks.push(chunk);
        const form=new URLSearchParams(Buffer.concat(chunks).toString());
        assert.equal(request.headers.authorization,'Basic '+Buffer.from('native-test:private-test-secret').toString('base64'));
        assert.equal(form.get('grant_type'),'authorization_code');
        assert.equal(form.get('code'),'fixture-proof');
        assert.equal(form.get('redirect_uri'),mainOrigin+'/_oauth/oidc');
        assert.equal(createHash('sha256').update(form.get('code_verifier')).digest('base64url'),challenge);
        const now=Math.floor(Date.now()/1000);
        const header=Buffer.from(JSON.stringify({alg:'RS256',kid:'fixture'})).toString('base64url');
        const claims=Buffer.from(JSON.stringify({iss:issuer,sub:'native-oidc-subject',aud:'native-test',exp:now+600,iat:now,nonce,
          at_hash:createHash('sha256').update('native-access').digest().subarray(0,16).toString('base64url')})).toString('base64url');
        const content=header+'.'+claims;
        body={access_token:'native-access',token_type:'Bearer',expires_in:600,id_token:content+'.'+sign('RSA-SHA256',Buffer.from(content),key).toString('base64url')};
        exchanges++;
      } else if(request.url==='/userinfo') {
        assert.equal(request.headers.authorization,'Bearer native-access');
        body={sub:'native-oidc-subject',name:'Native OIDC Person',email:'native-oidc@example.test',preferred_username:'native-oidc'};
      } else {response.writeHead(404);response.end();return;}
      response.writeHead(200,{'Content-Type':'application/json'});response.end(JSON.stringify(body));
    } catch(error) {errors.push(String(error));response.writeHead(500);response.end();}
  });
  await new Promise(resolve=>provider.listen(0,'127.0.0.1',resolve));
  issuer='http://127.0.0.1:'+provider.address().port;
  const post=(operation,request)=>anonymous.request.post(origin+'/auth/native',{headers:{Origin:origin},data:{operation,data:{provider:'oidc',...(request?{request}:{})}}});
  const callback=(request, popup=anonymous)=>popup.request.get(mainOrigin+'/_oauth/oidc?'+new URLSearchParams({state:request,code:'fixture-proof'}),{maxRedirects:0});
  const confirmed = async (request, popup) => {
    const returned = await callback(request,popup);
    assert.equal(returned.status(),303);
    const destination = new URL(returned.headers().location);
    assert.equal(destination.origin,origin);
    assert.equal(destination.pathname,'/auth/oauth/confirm/oidc');
    return popup.request.get(destination.href,{maxRedirects:0});
  };
  const prepare=value=>{
    const url=new URL(value.url);
    assert.equal(url.origin + url.pathname, issuer + '/authorize');
    assert.equal(url.searchParams.get('client_id'), 'native-test');
    assert.equal(url.searchParams.get('scope'), 'openid email profile groups');
    assert.equal(url.searchParams.get('redirect_uri'),mainOrigin+'/_oauth/oidc');
    assert.equal(url.searchParams.get('state'),value.request);
    assert.equal(url.searchParams.get('code_challenge_method'),'S256');
    nonce=url.searchParams.get('nonce');challenge=url.searchParams.get('code_challenge');assert.ok(nonce && challenge);
  };
  try {
    const metadata={issuer,authorization_endpoint:issuer+'/authorize',token_endpoint:issuer+'/token',userinfo_endpoint:issuer+'/userinfo',jwks_uri:issuer+'/keys',response_types_supported:['code'],subject_types_supported:['public'],id_token_signing_alg_values_supported:['RS256']};
    await mongo(directory,`db.settings.updateOne({_id:'oidc'},{$set:{value:true}},{upsert:true});db.meteor_accounts_loginServiceConfiguration.deleteMany({service:'oidc'});
      db.meteor_accounts_loginServiceConfiguration.insertOne({service:'oidc',clientId:'native-test',secret:'private-test-secret',requestPermissions:['email','profile','groups'],issuer:${JSON.stringify(metadata)}});`);
    await anonymous.request.get(origin+'/auth/options');
    const start=await post('oauthStart');assert.equal(start.status(),200);const attempt=await start.json();prepare(attempt);
    assert.equal((await confirmed(attempt.request,anonymous)).status(),303);
    const finish=await post('oauthFinish',attempt.request);assert.equal(finish.status(),200);assert.deepEqual(await finish.json(),{signedIn:true});
    const account=(await rpcSession(anonymous, origin)).account;
    assert.equal(account.name,'Native OIDC Person');
    assert.equal((await callback(attempt.request)).status(),410);assert.equal(exchanges,1);
    await serveProbe(page,'./account-probe.ts','oidc-probe.js');
    const accountAttempt=(operation,request='')=>page.evaluate(async ({operation,request})=>(await import('/oidc-probe.js')).oauthAttempt(operation,request,'oidc'),{operation,request});
    const mismatched=await accountAttempt('start');assert.equal(mismatched.ok,true);prepare(mismatched);
    assert.equal((await confirmed(mismatched.request,anonymous)).status(),403);
    assert.equal((await accountAttempt('finish',mismatched.request)).ok,false);
    const link=await accountAttempt('start');assert.equal(link.ok,true);prepare(link);
    assert.equal((await confirmed(link.request,context)).status(),303);
    assert.equal((await accountAttempt('finish',link.request)).ok,true);
    assert.equal((await rpcSession(anonymous, origin)).account, null,'Linking retires the unused new account and revokes its session');
    await anonymous.request.get(origin+'/auth/options');
    const reopen=await (await post('oauthStart')).json();prepare(reopen);assert.equal((await confirmed(reopen.request,anonymous)).status(),303);
    assert.equal((await post('oauthFinish',reopen.request)).status(),200);
    const owner=(await rpcSession(context, origin)).account;
    assert.equal((await rpcSession(anonymous, origin)).account.key,owner.key,'OIDC must reopen the linked existing account');
    await anonymous.request.get(origin+'/auth/options');
    const disabled=await (await post('oauthStart')).json();
    await mongo(directory,"db.settings.updateOne({_id:'oidc'},{$set:{value:false}});");
    assert.deepEqual(await (await post('oauthFinish',disabled.request)).json(),{pending:true});
    assert.equal((await callback(disabled.request)).status(),303);
    assert.equal((await post('oauthFinish',disabled.request)).status(),424);assert.equal(exchanges,4);assert.deepEqual(errors,[]);
    await mongo(directory, `db.meteor_accounts_loginServiceConfiguration.deleteMany({service:'oidc'});
      db.settings.updateOne({_id:'oidc'},{$set:{value:true}});`);
    const missing = await post('oauthStart');
    assert.equal(missing.status(), 400);
    assert.match(await missing.text(), /not configured/i);
    console.log('Verified Meteor stopped: signed OIDC login via original gateway callback, native cookie/session, one-use exchange, account-link RPC, existing-account reuse, and provider disablement');
  } finally {
    await anonymous.request.post(origin+'/auth/logout',{headers:{Origin:origin}});
    await anonymous.close();await new Promise(resolve=>provider.close(resolve));
    await mongo(directory,`const credential=db.users.findOne({'services.oidc.subject':'native-oidc-subject'});
      if(credential){db.users.updateMany({},{$pull:{loginCredentials:{id:credential._id},nonloginCredentials:{id:credential._id}}});db.users.deleteOne({_id:credential._id});}
      db.settings.deleteOne({_id:'oidc'});db.meteor_accounts_loginServiceConfiguration.deleteMany({service:'oidc'});`);
    if(saved) await mongo(directory,`db.settings.insertOne(${JSON.stringify(saved)});`);
    if(configs.length) await mongo(directory,`db.meteor_accounts_loginServiceConfiguration.insertMany(${JSON.stringify(configs)});`);
  }
}

async function signedSamlLogin(directory, context) {
  const {SignedXml} = createRequire(new URL('../../../shell/package.json', import.meta.url))('xml-crypto');
  const privateKey = await readFile(join(directory,'recovery-key.pem'));
  const otherKey = generateKeyPairSync('rsa',{modulusLength:2048}).privateKey.export({format:'pem',type:'pkcs8'});
  const cert = await readFile(join(directory,'recovery-cert.pem'),'utf8');
  const settings = {saml:true, samlEntryPoint:'https://idp.example.test/sso', samlEntityId:'sandstorm-test', samlPublicCert:cert, samlLogout:'https://idp.example.test/logout?tenant=test'};
  const ids = JSON.stringify(Object.keys(settings));
  const saved = await mongoValue(directory,`db.settings.find({_id:{$in:${ids}}}).toArray()`);
  const browser = await context.browser().newContext({ignoreHTTPSErrors:true});
  const otherSession = await context.browser().newContext({ignoreHTTPSErrors:true});
  const call = (operation,data={},client=browser) => client.request.post(origin+'/auth/native',{headers:{Origin:origin},data:{operation,data}});
  const email = 'saml-user@example.test';
  try {
    for (const [key,value] of Object.entries(settings)) {
      await mongo(directory,`db.settings.updateOne({_id:${JSON.stringify(key)}},{$set:{value:${JSON.stringify(value)}}},{upsert:true})`);
    }
    const metadata = await browser.request.get(origin+'/auth/saml/metadata');
    assert.equal(metadata.status(),200);
    assert.equal(metadata.headers()['content-type'],'application/samlmetadata+xml');
    const {DOMParser} = createRequire(new URL('../../../shell/package.json',import.meta.url))('@xmldom/xmldom');
    const xml = new DOMParser().parseFromString(await metadata.text(),'application/xml');
    const ns = 'urn:oasis:names:tc:SAML:2.0:metadata';
    assert.equal(xml.documentElement.namespaceURI,ns);
    assert.equal(xml.documentElement.getAttribute('entityID'),settings.samlEntityId);
    const consumers = Array.from(xml.getElementsByTagNameNS(ns,'AssertionConsumerService'));
    assert.deepEqual(consumers.map(el=>[el.getAttribute('Location'),el.getAttribute('index')]),[
      [mainOrigin+'/_saml/validate/default','1'],[origin+'/auth/saml/callback','2'],
    ]);
    assert.equal(consumers[0].getAttribute('isDefault'),'true');
    const logoutServices = Array.from(xml.getElementsByTagNameNS(ns,'SingleLogoutService'));
    assert.ok(logoutServices.some(el=>el.getAttribute('Location')===origin+'/auth/saml/logout' &&
        el.getAttribute('ResponseLocation')===origin+'/auth/saml/logout/response'));
    const publicKey = xml.getElementsByTagNameNS('http://www.w3.org/2000/09/xmldsig#','X509Certificate');
    assert.equal(publicKey.length,1);
    const spCert = await readFile(join(directory,'saml-sp.pem'));
    assert.equal(publicKey[0].textContent,new X509Certificate(spCert).raw.toString('base64'));
    await browser.request.get(origin+'/auth/options');
    async function signedCallback(url, signedElement, email, options={}) {
      const authn = inflateRawSync(Buffer.from(new URL(url).searchParams.get('SAMLRequest'),'base64')).toString();
      const id = authn.match(/ ID="([^"]+)"/)[1];
      const callback = authn.match(/ AssertionConsumerServiceURL="([^"]+)"/)[1];
      assert.equal(callback,origin+'/auth/saml/callback');
      const xml = `<samlp:Response xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol" ID="_response" Version="2.0" IssueInstant="${new Date().toISOString()}" InResponseTo="${id}" Destination="${callback}"><samlp:Status><samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Success"/></samlp:Status><saml:Assertion xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" ID="_assertion" Version="2.0" IssueInstant="${new Date().toISOString()}"><saml:Issuer>${options.issuer || 'test-idp'}</saml:Issuer><saml:Subject><saml:NameID ${options.qualifier ? 'NameQualifier="'+options.qualifier+'"' : ''} Format="urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress">${email}</saml:NameID><saml:SubjectConfirmation Method="urn:oasis:names:tc:SAML:2.0:cm:bearer"><saml:SubjectConfirmationData NotOnOrAfter="${new Date(Date.now()+(options.expired ? -1000 : 300000)).toISOString()}" InResponseTo="${id}" Recipient="${options.recipient || callback}"/></saml:SubjectConfirmation></saml:Subject><saml:Conditions><saml:AudienceRestriction><saml:Audience>${options.audience || 'sandstorm-test'}</saml:Audience></saml:AudienceRestriction></saml:Conditions><saml:AuthnStatement ${options.deadline ? 'SessionNotOnOrAfter="'+options.deadline+'"' : ''} SessionIndex="${options.index || id}" AuthnInstant="${new Date().toISOString()}"/></saml:Assertion></samlp:Response>`;
      const c14n='http://www.w3.org/2001/10/xml-exc-c14n#';
      const postSigned = async payload => {
        const signer=new SignedXml({privateKey:options.key || privateKey,signatureAlgorithm:options.signatureAlgorithm || 'http://www.w3.org/2001/04/xmldsig-more#rsa-sha256',canonicalizationAlgorithm:c14n});
        const xpath=`//*[local-name()='${signedElement}']`;
        signer.addReference({xpath,digestAlgorithm:options.digestAlgorithm || 'http://www.w3.org/2001/04/xmlenc#sha256',transforms:['http://www.w3.org/2000/09/xmldsig#enveloped-signature',c14n]});
        signer.computeSignature(payload,{location:{reference:xpath,action:'prepend'}});
        const client = options.client || browser;
        if (options.browserPost) {
          const tab = await client.newPage();
          try {
            await tab.route('https://fixture-idp.test/sso', route => route.fulfill({
              contentType:'text/html', body:'<form method="post"><input name="SAMLResponse"></form>',
            }));
            await tab.goto('https://fixture-idp.test/sso');
            const confirmed = tab.waitForResponse(r => r.url().startsWith(origin+'/auth/saml/confirm?'));
            await tab.locator('form').evaluate((form, args) => {
              form.action = args.callback;
              form.elements.SAMLResponse.value = args.response;
              form.submit();
            },{callback,response:Buffer.from(signer.getSignedXml()).toString('base64')});
            return await confirmed;
          } finally { await tab.close(); }
        }
        const posted = await client.request.post(callback,{form:{SAMLResponse:Buffer.from(signer.getSignedXml()).toString('base64')},maxRedirects:0});
        if (posted.status() !== 303) return posted;
        assert.ok(posted.headers().location.startsWith('/auth/saml/confirm?id='));
        return client.request.get(origin+posted.headers().location,{maxRedirects:0});
      };
      return postSigned(xml);
    }
    let first;
    for (const signedElement of ['Response','Assertion']) {
      let start;
      await expect.poll(async () => {start=await call('samlStart');return start.status();}).toBe(200);
      const {request,url} = await start.json();
      for (const invalid of [{audience:'other-service'},{recipient:origin+'/wrong'},{expired:true},{key:otherKey},{deadline:new Date(Date.now()-1000).toISOString()},{signatureAlgorithm:'http://www.w3.org/2000/09/xmldsig#rsa-sha1'},{digestAlgorithm:'http://www.w3.org/2000/09/xmldsig#sha1'}]) {
        assert.equal((await signedCallback(url,signedElement,email,invalid)).status(),400);
      }
      assert.deepEqual(await (await call('samlFinish',{request})).json(),{pending:true});
      const response = await signedCallback(url,signedElement,email,{browserPost:true});
      assert.equal(response.status(),303);
      assert.deepEqual(await (await call('samlFinish',{request})).json(),{signedIn:true});
      const session = await rpcSession(browser, origin);
      if (first) assert.equal(session.account.key,first);
      first=session.account.key;
      await browser.request.get(origin+'/auth/options');
      assert.ok((await call('samlFinish',{request})).status()>=400);
    }
    const canceled = await (await call('samlStart')).json();
    assert.equal((await call('samlCancel',{request:canceled.request})).status(),200);
    assert.equal((await signedCallback(canceled.url,'Assertion',email)).status(),400);
    const expired = await (await call('samlStart')).json();
    const expiredId = '_rust_'+createHash('sha256').update(expired.request).digest('hex');
    await mongo(directory,`db.rustShellSamlAttempts.updateOne({_id:${JSON.stringify(expiredId)}},{$set:{expires:new Date(0)}})`);
    assert.equal((await signedCallback(expired.url,'Assertion',email)).status(),400);
    const disabled = await (await call('samlStart')).json();
    assert.equal((await signedCallback(disabled.url,'Response',email)).status(),303);
    await mongo(directory,"db.settings.updateOne({_id:'saml'},{$set:{value:false}})");
    assert.equal((await call('samlFinish',{request:disabled.request})).status(),400);
    await mongo(directory,"db.settings.updateOne({_id:'saml'},{$set:{value:true}})");
    const page = await browser.newPage();
    await page.goto(origin+'/account');
    await otherSession.request.get(origin+'/auth/options');
    const otherLogin = await (await call('samlStart',{},otherSession)).json();
    assert.equal((await signedCallback(otherLogin.url,'Response',email)).status(),400);
    assert.deepEqual(await (await call('samlFinish',{request:otherLogin.request},otherSession)).json(),{pending:true});
    const deadline = new Date(Date.now()+240000);
    assert.equal((await signedCallback(otherLogin.url,'Response',email,{index:'idp-session',client:otherSession,deadline:deadline.toISOString()})).status(),303);
    assert.deepEqual(await (await call('samlFinish',{request:otherLogin.request},otherSession)).json(),{signedIn:true});
    assert.equal((await rpcSession(otherSession, origin)).account.key,first);
    assert.equal(await mongoValue(directory,`db.rustShellLinkedSessions.findOne({"saml.sessionIndexes":"idp-session"}).expires.toNumber()`),deadline.getTime());
    const foreign = await otherSession.newPage();
    await foreign.goto(origin+'/account');
    const attempt = (page,operation,request='') => page.evaluate(async ({operation,request}) =>
      (await import('/saml-probe.js')).oauthAttempt(operation,request,'saml'),{operation,request});
    for (const tab of [page,foreign]) await serveProbe(tab,'./account-probe.ts','saml-probe.js');
    const link = await attempt(page,'start');
    assert.equal(link.ok,true);
    const linkedEmail = 'linked-saml-user@example.test';
    assert.equal((await signedCallback(link.url,'Assertion',linkedEmail,{client:otherSession})).status(),400);
    assert.equal((await signedCallback(link.url,'Assertion',linkedEmail)).status(),303);
    assert.equal((await attempt(foreign,'finish',link.request)).ok,false);
    assert.equal((await attempt(page,'finish',link.request)).ok,true);
    assert.equal((await attempt(page,'finish',link.request)).ok,false);
    await foreign.close();
    const reopen = await (await call('samlStart')).json();
    assert.equal((await signedCallback(reopen.url,'Response',linkedEmail,{index:'linked-index'})).status(),303);
    assert.deepEqual(await (await call('samlFinish',{request:reopen.request})).json(),{signedIn:true});
    assert.equal((await rpcSession(browser, origin)).account.key,first);
    const endpoint = origin+'/auth/saml/logout';
    const logoutRequest = (id,{index, key=privateKey, age=0, destination=endpoint}={}) => {
      const xml = `<p:LogoutRequest xmlns:p="urn:oasis:names:tc:SAML:2.0:protocol" xmlns:a="urn:oasis:names:tc:SAML:2.0:assertion" ID="${id}" Version="2.0" IssueInstant="${new Date(Date.now()-age).toISOString()}" Destination="${destination}"><a:Issuer>test-idp</a:Issuer><a:NameID Format="urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress">${email}</a:NameID>${index ? '<p:SessionIndex>'+index+'</p:SessionIndex>' : ''}</p:LogoutRequest>`;
      const query = new URLSearchParams({SAMLRequest:deflateRawSync(xml).toString('base64'),RelayState:'next + /',SigAlg:'http://www.w3.org/2001/04/xmldsig-more#rsa-sha256'});
      query.append('Signature',sign('sha256',Buffer.from(query.toString()),key).toString('base64'));
      return endpoint+'?'+query;
    };
    // Deliver through an unrelated signed-in browser. Authority comes from the IdP.
    const deliver = url => browser.request.get(url,{maxRedirects:0});
    const active = async client => !!(await rpcSession(client, origin)).account;
    for (const options of [{key:otherKey},{age:600000},{destination:origin+'/wrong'}]) {
      assert.equal((await deliver(logoutRequest('_invalid',options))).status(),400);
    }
    assert.equal((await deliver(logoutRequest('_other',{index:'other-index'}))).status(),303);
    assert.equal(await active(otherSession), true);
    const signedLogout = logoutRequest('_valid',{index:'idp-session'});
    const ack = await deliver(signedLogout);
    assert.equal(ack.status(),303);
    function verifyRedirect(url) {
      const fields = new URLSearchParams(url.search);
      fields.delete('tenant');
      const signature = Buffer.from(fields.get('Signature'),'base64');
      fields.delete('Signature');
      assert.ok(verify('sha256',Buffer.from(fields.toString()),spCert,signature));
    }
    const answer = new URL(ack.headers().location);
    verifyRedirect(answer);
    assert.equal(answer.origin+answer.pathname,'https://idp.example.test/logout');
    assert.equal(answer.searchParams.get('RelayState'),'next + /');
    const reply = inflateRawSync(Buffer.from(answer.searchParams.get('SAMLResponse'),'base64')).toString();
    assert.ok(reply.includes('InResponseTo="_valid"') && reply.includes('urn:oasis:names:tc:SAML:2.0:status:Success'));
    assert.equal(await active(otherSession), false);
    assert.equal(await active(browser), true);
    await otherSession.request.get(origin+'/auth/options');
    const delayed = await (await call('samlStart',{},otherSession)).json();
    assert.equal((await signedCallback(delayed.url,'Response',email,{index:'idp-session',client:otherSession})).status(),303);
    assert.equal((await call('samlFinish',{request:delayed.request},otherSession)).status(),400);
    const fresh = await (await call('samlStart',{},otherSession)).json();
    assert.equal((await signedCallback(fresh.url,'Response',email,{index:'new-idp-session',client:otherSession})).status(),303);
    assert.deepEqual(await (await call('samlFinish',{request:fresh.request},otherSession)).json(),{signedIn:true});
    assert.equal((await deliver(signedLogout)).status(),303);
    assert.equal(await active(otherSession), true);
    assert.equal((await deliver(logoutRequest('_all'))).status(),303);
    assert.equal(await active(otherSession), false);
    assert.equal(await active(browser), true);
    const signedOut = await browser.request.post(origin+'/auth/logout',{headers:{Origin:origin}});
    const outgoing = new URL((await signedOut.json()).redirectUrl);
    verifyRedirect(outgoing);
    const requestXml = inflateRawSync(Buffer.from(outgoing.searchParams.get('SAMLRequest'),'base64')).toString();
    assert.ok(requestXml.includes(linkedEmail) && requestXml.includes('<samlp:SessionIndex>linked-index</samlp:SessionIndex>'));
    const requestId = requestXml.match(/ ID="([^"]+)"/)[1];
    const responseEndpoint = endpoint+'/response';
    async function acknowledge(id,status,key=privateKey) {
      const xml = `<p:LogoutResponse xmlns:p="urn:oasis:names:tc:SAML:2.0:protocol" ID="_reply" Version="2.0" IssueInstant="${new Date().toISOString()}" Destination="${responseEndpoint}" InResponseTo="${id}"><a:Issuer xmlns:a="urn:oasis:names:tc:SAML:2.0:assertion">test-idp</a:Issuer><p:Status><p:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:${status === 'PartialLogout' ? 'Success' : status}">${status === 'PartialLogout' ? '<p:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:PartialLogout"/>' : ''}</p:StatusCode></p:Status></p:LogoutResponse>`;
      const query = new URLSearchParams({SAMLResponse:deflateRawSync(xml).toString('base64'),SigAlg:'http://www.w3.org/2001/04/xmldsig-more#rsa-sha256'});
      query.append('Signature',sign('sha256',Buffer.from(query.toString()),key).toString('base64'));
      return deliver(responseEndpoint+'?'+query);
    }
    assert.equal((await acknowledge('_unknown','Success')).status(),400);
    assert.equal((await acknowledge(requestId,'Success',otherKey)).status(),400);
    assert.equal((await acknowledge(requestId,'Success')).status(),303);
    assert.equal((await acknowledge(requestId,'Success')).status(),400);

    async function loginSubject(subject,options) {
      await browser.request.get(origin+'/auth/options');
      const start = await (await call('samlStart')).json();
      assert.equal((await signedCallback(start.url,'Assertion',subject,options)).status(),303);
      return call('samlFinish',{request:start.request});
    }
    for (const options of [{issuer:'other-issuer'}, {qualifier:'other-scope'}]) {
      assert.equal((await loginSubject(email,options)).status(),200);
      assert.notEqual((await rpcSession(browser, origin)).account.key,first);
    }
    const finalLogout = await browser.request.post(origin+'/auth/logout',{headers:{Origin:origin}});
    const finalUrl = new URL((await finalLogout.json()).redirectUrl);
    const finalXml = inflateRawSync(Buffer.from(finalUrl.searchParams.get('SAMLRequest'),'base64')).toString();
    assert.ok(finalXml.includes('NameQualifier="other-scope"'));
    assert.equal((await acknowledge(finalXml.match(/ ID="([^"]+)"/)[1],'PartialLogout')).status(),400);
    await mongo(directory,`db.users.insertOne({_id:'old-saml',type:'credential',services:{saml:{id:'legacy@example.test'}}})`);
    assert.equal((await loginSubject('legacy@example.test',{})).status(),400);
    // The original account holder can authorize a scoped credential from account settings.
    assert.equal((await loginSubject(linkedEmail,{})).status(),200);
    await page.reload();
    const migration = await attempt(page,'start');
    assert.ok(migration.ok);
    assert.equal((await signedCallback(migration.url,'Assertion','legacy@example.test')).status(),303);
    assert.ok((await attempt(page,'finish',migration.request)).ok);
    assert.equal((await loginSubject('legacy@example.test',{})).status(),200);
    assert.equal((await rpcSession(browser, origin)).account.key,first);
    await browser.request.get(origin+'/auth/options');
    const pending = await (await call('samlStart')).json();
    const shortDeadline = Date.now()+2500;
    assert.equal((await signedCallback(pending.url,'Assertion',linkedEmail,{deadline:new Date(shortDeadline).toISOString()})).status(),303);
    await new Promise(resolve=>setTimeout(resolve,Math.max(0,shortDeadline-Date.now()+10)));
    assert.equal((await call('samlFinish',{request:pending.request})).status(),400);
    console.log('Verified native IdP logout, session-index and subject isolation, response correlation and replay');
    console.log('Verified signed SAML login and linking over account RPC, foreign-session rejection, account reuse and single-use completion');
  } finally {
    await otherSession.close();
    await browser.close();
    await mongo(directory,`db.settings.deleteMany({_id:{$in:${ids}}});`);
    if(saved.length) await mongo(directory,`db.settings.insertMany(${JSON.stringify(saved)});`);
  }
}

async function nativeDirectoryLogin(directory, context) {
  const ca=await readFile(join(directory,'recovery-cert.pem'),'utf8');
  const key=join(directory,'ldap-key.pem'), csr=join(directory,'ldap.csr'), cert=join(directory,'ldap-cert.pem');
  const extensions=join(directory,'ldap-extensions.cnf');
  await writeFile(extensions,'subjectAltName=IP:127.0.0.1\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n');
  await exec('openssl',['req','-new','-newkey','rsa:2048','-nodes','-subj','/CN=LDAP fixture','-keyout',key,'-out',csr]);
  await exec('openssl',['x509','-req','-in',csr,'-CA',join(directory,'recovery-cert.pem'),'-CAkey',join(directory,'recovery-key.pem'),'-set_serial','2','-days','1','-extfile',extensions,'-out',cert]);
  const fixture=await ldapFixture({key:await readFile(key),cert:await readFile(cert)});
  const settings={ldap:true,ldapNamespace:'',ldapUrl:'ldaps://127.0.0.1:'+fixture.port,ldapBase:'dc=test',ldapSearchUsername:'uid',
    ldapFilter:'(objectClass=person)',ldapSearchBindDn:'cn=reader',ldapSearchBindPassword:'reader-password',
    ldapNameField:'cn',ldapEmailField:'mail',ldapCaCert:ca,quotaLdapAttribute:'storage',quotaLdapEnabled:true,quotaEnabled:true};
  const ids=JSON.stringify(Object.keys(settings));
  const saved=await mongoValue(directory,`db.settings.find({_id:{$in:${ids}}}).toArray()`);
  const browser=await context.browser().newContext({ignoreHTTPSErrors:true});
  const login=async(password,username='alice')=>{
    await browser.request.get(origin+'/auth/options');
    return browser.request.post(origin+'/auth/native',{headers:{Origin:origin},data:{operation:'ldap',data:{username,password}}});
  };
  try {
    await mongo(directory,`db.settings.deleteMany({_id:{$in:${ids}}});db.settings.insertMany(${JSON.stringify(Object.entries(settings).map(([_id,value])=>({_id,value})))});`);
    for (const [key,value] of [['ldapSearchBindDn',''],['ldapSearchBindPassword',''],['ldapUrl','ldap://127.0.0.1:'+fixture.port]]) {
      const set=value=>mongo(directory,`db.settings.updateOne({_id:${JSON.stringify(key)}},{$set:{value:${JSON.stringify(value)}}});`);
      await set(value);
      assert.ok((await login('directory-password')).status()>=400);
      await set(settings[key]);
    }
    assert.equal((await login('')).status(),401);
    assert.deepEqual(fixture.binds,[]);
    assert.deepEqual(fixture.searches,[]);
    await mongo(directory,"db.settings.updateOne({_id:'ldapSearchBindPassword'},{$set:{value:'incorrect'}});");
    assert.ok((await login('directory-password')).status()>=400);
    assert.deepEqual(fixture.binds,['cn=reader']);
    assert.deepEqual(fixture.searches,[]);
    await mongo(directory,"db.settings.updateOne({_id:'ldapSearchBindPassword'},{$set:{value:'reader-password'}});");
    assert.equal((await login('incorrect')).status(),401);
    assert.deepEqual(fixture.binds,['cn=reader','cn=reader','uid=alice,dc=test']);
    assert.equal((await rpcSession(browser, origin)).account, null);
    assert.equal(await mongoValue(directory,"db.users.countDocuments({'services.ldap.dn':'uid=alice,dc=test'})"),0);
    assert.equal((await login('directory-password')).status(),200);
    const first=(await rpcSession(browser, origin)).account;
    assert.equal(first.name,'Directory Alice');
    const record=()=>mongoValue(directory,`(()=>{const c=db.users.findOne({'services.ldap.dn':'uid=alice,dc=test'});const a=db.users.findOne({'loginCredentials.id':c._id});return {quota:a.cachedStorageQuota,attrs:c.services.ldap.rawAttrs,admin:!!a.isAdmin,invited:!!a.signupKey};})()`);
    assert.equal((await record()).quota,12345);
    assert.equal((await record()).admin,false);
    assert.equal((await record()).invited,false);
    assert.ok(!Object.hasOwn((await record()).attrs,'userPassword'));
    fixture.directory.storage='23456';
    assert.equal((await login('directory-password')).status(),200);
    assert.equal((await record()).quota,23456);
    fixture.directory.storage='invalid';
    assert.equal((await login('directory-password')).status(),200);
    assert.equal((await rpcSession(browser, origin)).account.key,first.key);
    assert.equal((await record()).quota,23456);
    // Keep the same address, but stop treating it as verified by the directory.
    const quotaLookups = () => fixture.searches.filter(filter => filter.includes('alice@directory.test')).length;
    const verifiedLookups = quotaLookups();
    assert.ok(verifiedLookups > 0);
    await mongo(directory, `db.users.updateOne({'services.ldap.dn':'uid=alice,dc=test'},
      {$set:{unverifiedEmail:'alice@directory.test'}});
      db.settings.updateOne({_id:'ldapEmailField'},{$set:{value:'missingMail'}});`);
    fixture.directory.storage='99999';
    assert.equal((await login('directory-password')).status(),200);
    assert.equal(quotaLookups(), verifiedLookups);
    assert.equal((await record()).quota,23456);
    await mongo(directory, "db.settings.updateOne({_id:'ldapEmailField'},{$set:{value:'mail'}})");
    assert.ok(fixture.binds.includes('cn=reader') && fixture.binds.includes('uid=alice,dc=test'));

    await mongo(directory,"db.settings.updateOne({_id:'ldapNamespace'},{$set:{value:'link-directory-fixture'}});");
    const account = (await rpcSession(context, origin)).account;
    const page = await context.newPage();
    try {
      await page.goto(origin+'/account');
      await page.getByLabel('Directory username').fill('alice');
      await page.getByLabel('Directory password').fill('directory-password');
      await page.getByRole('button',{name:'Link directory account',exact:true}).click();
      const credential = page.getByRole('region',{name:'Login methods'}).getByRole('listitem')
        .filter({has:page.getByText('ldap',{exact:true})});
      await expect(credential.getByRole('checkbox')).toBeChecked();
      await expect(page.getByLabel('Directory password')).toHaveValue('');
      assert.equal((await login('directory-password')).status(),200);
      assert.equal((await rpcSession(browser, origin)).account.key,account.key);
      await credential.getByRole('button',{name:'Remove',exact:true}).click();
      await credential.getByRole('button',{name:'Confirm removal'}).click();
      await expect(credential).toHaveCount(0);
    } finally { await page.close(); }
    await mongo(directory,"db.settings.updateOne({_id:'ldapCaCert'},{$set:{value:''}});");
    assert.notEqual((await login('directory-password')).status(),200);
    assert.deepEqual(fixture.errors,[]);
    console.log('Verified native LDAPS bind, account reuse, custom CA verification and cached directory quota with Meteor paused');
  } finally {
    await browser.close();await fixture.close();
    await mongo(directory,`db.settings.deleteMany({_id:{$in:${ids}}});`);
    if(saved.length)await mongo(directory,`db.settings.insertMany(${JSON.stringify(saved)});`);
  }
}

async function nativeDevLogin(directory, context, grainId) {
  const saved=await mongoValue(directory,'db.settings.findOne({_id:"devAccounts"})');
  const anonymous=await context.browser().newContext({ignoreHTTPSErrors:true});
  const original=(await rpcSession(context, origin)).account.key;
  const post=data=>anonymous.request.post(origin+'/auth/native',{headers:{Origin:origin},data:{operation:'dev',data}});
  try {
    assert.equal((await post({name:'Alice'})).status(),403,'Dev sign-in requires a flow cookie');
    await mongo(directory,'db.settings.deleteOne({_id:"devAccounts"});');
    const page=await anonymous.newPage();await page.goto(origin+'/login');
    await page.getByRole('button',{name:'Alice (admin)',exact:true}).click();
    await expect.poll(async()=>new URL(page.url()).pathname).toBe('/grains');
    assert.equal((await rpcSession(anonymous, origin)).account.key,original,'Dev Alice must reopen the existing account');
    await page.goto(origin+'/grains');
    await expect(page.locator(`a[href="/grain/${grainId}"]`).first()).toBeVisible();
    const aliceCookie=(await anonymous.cookies()).find(cookie=>cookie.name==='__Host-sandstorm-rust-session').value;
    await anonymous.request.get(origin+'/auth/options');
    for(const data of [{name:'Alice Dev Admin'},{name:'Eve'},{name:'Bob',isAdmin:true}]) {
      assert.equal((await post(data)).status(),400,'Dev identities and authority are server-selected');
    }
    await mongo(directory,'db.settings.insertOne({_id:"devAccounts",value:false});');
    assert.equal((await post({name:'Alice'})).status(),400,'Explicit disable overrides bundled default');
    await mongo(directory,'db.settings.updateOne({_id:"devAccounts"},{$set:{value:true}});');
    for(const name of ['Bob','Carol','Dave']) {
      await anonymous.request.get(origin+'/auth/options');
      const response=await post({name});assert.equal(response.status(),200);assert.deepEqual(await response.json(),{signedIn:true});
      assert.notEqual((await rpcSession(anonymous, origin)).account.key,original);
      await mongo(directory,`const credential=db.users.findOne({'services.dev.name':${JSON.stringify(name+' Dev User')}});
        const account=db.users.findOne({'loginCredentials.id':credential._id});
        if(account.isAdmin||account.signupKey!=='devAccounts')throw new Error('Incorrect dev account privileges');`);
    }
    assert.equal((await rpcSession(anonymous, origin, aliceCookie)).account, null,'Previous Rust session is revoked');
    await anonymous.request.get(origin+'/auth/options');
    const alice = await post({name:'Alice'});
    assert.equal(alice.status(), 200);
    assert.deepEqual(await alice.json(), {signedIn:true}, 'Sign-in must keep session credentials private');
    assert.equal((await rpcSession(anonymous, origin)).account.key,original);
    console.log('Verified Meteor stopped: native dev sign-in, existing Alice grains, all named dev accounts, server-owned privileges, enablement overrides and previous-session revocation');
  } finally {
    await anonymous.close();
    await mongo(directory,'db.settings.deleteOne({_id:"devAccounts"});');
    if(saved)await mongo(directory,`db.settings.insertOne(${JSON.stringify(saved)});`);
  }
}

async function nativeProviderLogins(directory, context, page) {
  for (const provider of ['github','google']) await nativeOAuthLogin(directory,context,page,provider);
  await nativeOidcLogin(directory,context,page);
  await signedSamlLogin(directory,context);
  await nativeDirectoryLogin(directory,context);
}

async function saveTestProfile(page) {
  await page.goto(origin + '/account');
  await expect(page.getByLabel('Display name', {exact:true})).toHaveValue(/Alice/);
  await page.getByLabel('Display name', {exact:true}).fill('Alice Native');
  await page.getByLabel('Handle', {exact:true}).fill('alice_native');
  await page.getByLabel('Pronouns', {exact:true}).selectOption('robot');
  await page.getByRole('button', {name:'Save profile', exact:true}).click();
  await page.getByText('Profile saved.', {exact:true}).waitFor();
}

async function uploadTestAvatar(page) {
  const image = Buffer.from(await page.evaluate(() => {
    const canvas = document.createElement('canvas'); canvas.width=canvas.height=32;
    const ctx=canvas.getContext('2d'); ctx.fillStyle='#1286ab'; ctx.fillRect(0,0,32,32);
    return canvas.toDataURL('image/png').split(',')[1];
  }), 'base64');
  await page.getByLabel('Choose an image', {exact:true}).setInputFiles({name:'native.png',mimeType:'image/png',buffer:image});
  const uploadRequest = page.waitForRequest(request => new URL(request.url()).pathname==='/profile-picture' && request.method()==='POST');
  await page.getByRole('button', {name:'Upload picture', exact:true}).click();
  const uploadUrl = (await uploadRequest).url();
  await page.getByText('Profile picture updated.', {exact:true}).waitFor();
  return {image, uploadUrl};
}

const meteorTestApp = process.env.SANDSTORM_METEOR_TESTAPP_PATH ||
  fileURLToPath(new URL('../../../build/dev/packages/meteor-testapp.spk', import.meta.url));

async function createSeededGrain(directory, page, title, fixture) {
  const {packageId} = await seedTestPackage(directory, mongoValue, fixture);
  await page.goto(mainOrigin + '/login');
  await page.getByRole('button', {name:'Alice (admin)', exact:true}).click();
  await expect(page.locator('.account-name')).toHaveText(/Alice/);
  await page.goto(mainOrigin + '/install/' + packageId);
  return installAndCreateGrain(page, title);
}

async function installAndCreateGrain(page, title) {
  await page.getByRole('button', {name:'Install app', exact:true}).click({timeout:90000});
  await page.getByRole('button', {name:'Open app', exact:true}).click();
  await page.getByRole('button', {name:'New grain', exact:true}).click();
  await page.getByLabel('Grain title').fill(title);
  await page.getByRole('button', {name:'Create grain', exact:true}).click();
  return page.frameLocator('.frame-stage iframe:visible');
}

async function verifyProfileInApp(page) {
  await saveTestProfile(page);
  await uploadTestAvatar(page);
  await page.goto(origin + '/apps');
  const chooser = page.waitForEvent('filechooser');
  await page.getByRole('button', {name:'Upload an SPK', exact:true}).click();
  await (await chooser).setFiles(meteorTestApp);
  const app = await installAndCreateGrain(page, 'Profile test');
  await expect(app.locator('#name')).toHaveText('name: Alice Native', {timeout:60000});
  await expect(app.locator('#preferredHandle')).toHaveText('preferredHandle: alice_native');
  await expect(app.locator('#pronouns')).toHaveText('pronouns: robot');
  await expect(app.locator('#picture')).toContainText('local.sandstorm.io');
  await expect(app.locator('#serverRuntime')).toHaveText('serverRuntime: ' + (process.env.EXPECTED_SERVER_RUNTIME ?? 'classic'));
}

async function verifyBackgrounding(page, grainId) {
  await page.goto(origin + '/grain/' + grainId);
  const app = page.frameLocator('.frame-stage iframe');
  await expect(app.getByRole('heading', {name:'Test App'})).toBeVisible({timeout:30000});
  const post = path => app.locator('body').evaluate(async (_, path) =>
    (await doPost(path, '')).responseText, path);
  const bell = page.getByRole('button', {name:'Notifications', exact:true});
  const unread = bell.getByLabel('Unread notifications');
  const log = page.getByRole('region', {name:'Grain debug log'});
  for (const release of ['dismiss', 'drop']) {
    await expect(unread).toHaveCount(0);
    await post('/hold-wake-lock');
    await expect(unread).toBeVisible({timeout:15000});
    if (release === 'dismiss') {
      await bell.click();
      const preview = page.getByRole('dialog', {name:'Notifications'});
      page.once('dialog', dialog => dialog.accept());
      await preview.getByRole('button', {name:/Cancel activity for/}).click();
      await expect(preview.getByText('No unread notifications.')).toBeVisible();
      await preview.getByRole('button', {name:'Close notifications'}).click();
    } else {
      await post('/schedule-wake-release');
    }
    await expect(unread).toHaveCount(0, {timeout:15000});
    await page.getByRole('button', {name:'Open debug log'}).click();
    const runs = release === 'dismiss' ? 1 : 2;
    await expect.poll(() => log.evaluate(el => [
      el.textContent.split('Grain has enabled backgrounding').length - 1,
      el.textContent.split("Grain's backgrounding has been disabled").length - 1,
    ]), {timeout:15000}).toEqual([runs, runs]);
    await page.getByRole('button', {name:'Close debug log'}).click();
    // Only an explicit dismissal should invoke the cancellation callback.
    await expect.poll(() => post('/wake-cancellations')).toBe('1');
  }
}

async function verifyResharing(directory, browser, owner, grainId, withRole) {
  const url = origin + '/grain/' + grainId;
  const bob = await browser.newPage({ignoreHTTPSErrors:true});
  const carol = await browser.newPage({ignoreHTTPSErrors:true});
  const dialog = page => page.getByRole('dialog', {name:'Sharing'});
  const app = page => page.frameLocator('.frame-stage iframe:visible');
  const loaded = page => expect(app(page).getByRole('heading', {name:'Test App'})).toBeVisible({timeout:30000});
  async function share(page, label) {
    await page.getByRole('button', {name:'Share', exact:true}).click();
    const popup = dialog(page);
    await expect(popup.getByLabel('Permissions', {exact:true})).toHaveValue(withRole ? '0' : 'none');
    if (withRole) await expect(popup.getByRole('option', {name:'Can read and write'})).toHaveCount(1);
    await popup.getByLabel('Link label').fill(label);
    await popup.getByRole('button', {name:'Create link'}).click();
    return popup.getByLabel('New sharing link').inputValue();
  }
  const identity = page => app(page).locator('body').evaluate(async () =>
    (await doPost('/session-identity-id', '')).responseText);
  async function accept(page, name) {
    await page.getByRole('button', {name:new RegExp('Open as ' + name)}).click();
    await expect(page).toHaveURL(url);
    await loaded(page);
    await expect(page.getByRole('button', {name:'Clone grain'})).toHaveCount(0);
    const profile = await app(page).locator('body').evaluate(async () => (await doGet('/identity-profile')).responseText);
    assert.ok(profile.startsWith(name));
    const permission = await app(page).locator('body').evaluate(async () => (await doGet('/editing-permission')).responseText);
    assert.equal(permission, withRole ? 'editor' : 'viewer');
    const id = await identity(page);
    assert.match(id, /^[a-f0-9]{64}$/);
    return id;
  }
  try {
    await owner.goto(url);
    await loaded(owner);
    const first = await share(owner, 'For Bob');
    await owner.goto(first);
    await expect(owner).toHaveURL(url);
    await loaded(owner);
    const parent = idOf(new URL(first).pathname.split('/')[2]);
    const grants = () => mongoValue(directory, `db.apiTokens.find({parentToken:${JSON.stringify(parent)},
      "owner.user":{$exists:true}}).toArray().map(t => t.owner.user.identityId)`);
    assert.deepEqual(await grants(), []);
    async function signInAtLink(destination) {
      await bob.goto(first);
      await loaded(bob);
      await bob.getByRole('button', {name:'Account: Account'}).click();
      await bob.getByRole('link', {name:'Sign in with Sandstorm'}).click();
      await bob.getByRole('button', {name:'Bob', exact:true}).click();
      await expect(bob).toHaveURL(destination);
    }
    await signInAtLink(first);
    await bob.getByRole('button', {name:'Open anonymously'}).click();
    await loaded(bob);
    assert.equal(await app(bob).locator('body').evaluate(async () =>
      (await doGet('/visitor')).responseText), 'Anonymous User');
    assert.deepEqual(await grants(), []);
    await bob.getByRole('button', {name:'Reveal identity'}).click();
    const bobId = await accept(bob, 'Bob');
    assert.deepEqual(await grants(), [bobId]);
    await bob.getByRole('button', {name:/^Account: Bob/}).click();
    await bob.getByRole('button', {name:'Sign out', exact:true}).click();
    await expect(bob).toHaveURL(origin + '/login');
    await signInAtLink(url);
    await loaded(bob);
    assert.equal(await identity(bob), bobId);
    assert.deepEqual(await grants(), [bobId]);
    const second = await share(bob, 'For Carol');
    await bob.goto(second);
    await expect(bob).toHaveURL(url);
    await loaded(bob);
    assert.equal(await identity(bob), bobId);
    await carol.goto(origin + '/login');
    await carol.getByRole('button', {name:'Carol', exact:true}).click();
    await expect(carol.locator('.account-name')).toHaveText(/Carol/);
    const carolLink = JSON.stringify({_id:idOf(new URL(second).pathname.split('/')[2])});
    await mongo(directory, `db.apiTokens.updateOne(${carolLink}, {$set:{expiresIfUnused:new Date(Date.now()+60000)}})`);
    await carol.goto(second);
    await accept(carol, 'Carol');
    assert.equal(await mongoValue(directory, `db.apiTokens.findOne(${carolLink}).expiresIfUnused == null`), true);
    const third = await share(carol, 'From Carol');
    await owner.goto(third);
    await expect(owner).toHaveURL(url);
    await loaded(owner);
    await owner.getByRole('button', {name:'Who has access', exact:true}).click();
    await expect(dialog(owner).getByRole('table')).toContainText('Bob');
    await expect(dialog(owner).getByRole('table')).toContainText('Carol');
    const row = dialog(owner).getByRole('row').filter({hasText:'For Bob'});
    await row.getByRole('button', {name:'Revoke'}).click();
    await dialog(owner).getByRole('button', {name:'Confirm revoke'}).click();
    await expect(row).toHaveCount(0);
    for (const recipient of [bob, carol]) {
      await recipient.goto(url);
      await expect(recipient.getByRole('alert')).toContainText('This grain is no longer in your list.');
      await expect(recipient.locator('.frame-stage iframe')).toHaveCount(0);
    }
    await carol.goto(second);
    await expect(carol.getByRole('alert')).toContainText('This sharing link is no longer available.');
  } finally {
    await Promise.all([bob.close(), carol.close()]);
  }
}

async function grantToBob(directory, grainId, title) {
  const key = randomBytes(32).toString('base64url');
  const link = origin + '/shared/' + key;
  const id = idOf(key);
  const recipient = await mongoValue(directory, `db.users.findOne({"loginCredentials.id":
    db.users.findOne({"services.dev.name":"Bob Dev User"})._id})._id`);
  await mongo(directory, `const grain = db.grains.findOne({_id:${JSON.stringify(grainId)}});
    const existing = db.apiTokens.findOne({grainId:grain._id, "owner.user.accountId":${JSON.stringify(recipient)},
      "owner.user.identityId":{$exists:true}});
    db.apiTokens.insertOne({_id:${JSON.stringify(id)}, grainId:grain._id, accountId:grain.userId, created:new Date(),
      roleAssignment:{allAccess:null}, owner:{user:{accountId:${JSON.stringify(recipient)},
      identityId:existing ? existing.owner.user.identityId : ${JSON.stringify(randomBytes(32).toString('hex'))}, title:${JSON.stringify(title)},
      denormalizedGrainMetadata:{appId:grain.appId, appTitle:{defaultText:'Test App'}}}}})`);
  return {link, id, recipient};
}

// A direct link identifies a grant already in Bob's list. It must never open
// an anonymous frame or add another copy of the grain on sign-in.
async function verifyDirectShare(directory, page, grainId) {
  const title = 'Bob’s personal title';
  const {link, id, recipient} = await grantToBob(directory, grainId, title);
  const frame = page.frameLocator('.frame-stage iframe:visible');
  async function checkOpen(path = '') {
    await expect(page).toHaveURL(origin + '/grain/' + grainId + path);
    if (path) {
      // The fixture serves its document only at the root. Check the actual
      // frame destination before reopening the root to exercise editor access.
      await expect.poll(() => page.frames().some(frame =>
        frame.parentFrame() === page.mainFrame() && frame.url().endsWith(path))).toBe(true);
      await page.goto(link);
      await expect(page).toHaveURL(origin + '/grain/' + grainId);
    }
    await expect(page.getByRole('heading', {name:title, exact:true})).toBeVisible();
    await expect(frame.getByRole('heading', {name:'Test App'})).toBeVisible({timeout:30000});
    assert.equal(await frame.locator('body').evaluate(async () =>
      (await doGet('/editing-permission')).responseText), 'editor');
  }
  async function signOut() {
    await page.getByRole('button', {name:/^Account: Bob/}).click();
    await page.getByRole('button', {name:'Sign out', exact:true}).click();
    await expect(page).toHaveURL(origin + '/login');
  }
  async function loginAsCarol() {
    await page.getByRole('button', {name:'Carol', exact:true}).click();
    await expect(page.locator('.account-name')).toHaveText(/Carol/);
    await expect(page.locator(`a[href^="${new URL(link).pathname}"]`)).toHaveCount(0);
  }
  const switchAccount = page.getByRole('button', {name:'Sign out and switch accounts'});
  async function checkFailedSwitch() {
    const pending = Promise.withResolvers();
    await page.route(origin + '/auth/logout', async route => {
      await pending.promise;
      await route.fulfill({status:503});
    }, {times:1});
    await switchAccount.click();
    try { await expect(switchAccount).toBeDisabled(); }
    finally { pending.resolve(); }
    await expect(switchAccount).toBeEnabled();
    await page.goto(origin + '/grains');
    await expect(page.locator('.account-name')).toHaveText(/Carol/);
    await expect(page).toHaveURL(origin + '/grains');
  }
  try {
    await page.goto(link);
    await checkOpen();
    for (const wrongAccount of [false, true]) {
      await signOut();
      const path = wrongAccount ? '/docs/one?mode=edit#part' : '';
      if (wrongAccount) {
        await loginAsCarol();
        await page.goto(link);
        await checkFailedSwitch();
      }
      await page.goto(link + path);
      await expect(page.getByText('This grain was shared with a specific account.')).toBeVisible();
      await expect(page.locator('.frame-stage iframe')).toHaveCount(0);
      await expect(page.getByText(title, {exact:true})).toHaveCount(0);
      if (wrongAccount) await switchAccount.click();
      else await page.getByRole('link', {name:'Sign in with Sandstorm'}).click();
      await page.getByRole('button', {name:'Bob', exact:true}).click();
      await checkOpen(path);
    }
    await signOut();
    await loginAsCarol();
    assert.deepEqual(await mongoValue(directory, `db.apiTokens.distinct("_id", {
      grainId:${JSON.stringify(grainId)}, "owner.user.accountId":${JSON.stringify(recipient)}})`), [id]);
    await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(id)}}, {$set:{revoked:true}})`);
    await page.goto(link);
    await expect(page.getByRole('alert')).toContainText('This sharing link is no longer available.');
  } finally {
    await mongo(directory, `db.apiTokens.deleteOne({_id:${JSON.stringify(id)}})`);
  }
}

async function verifyGrainTrash(directory, owner, bob, source) {
  // Use a fresh grain so earlier resharing grants cannot affect the list.
  const owned = 'Copy of Copy of Installed test grain';
  const toolbarTrash = page => page.locator('header').getByRole('button', {name:'Move to Trash', exact:true});
  const restore = page => page.getByRole('button', {name:'Restore from Trash'});
  const select = (page, title) => page.getByRole('checkbox', {name:'Select ' + title, exact:true});
  const loaded = page => expect(page.frameLocator('.frame-stage iframe:visible')
    .getByRole('heading', {name:'Test App'})).toBeVisible({timeout:30000});
  await owner.goto(origin + '/grain/' + source);
  await loaded(owner);
  await owner.getByRole('button', {name:'Clone grain', exact:true}).click();
  await expect(owner.getByRole('heading', {name:owned, exact:true})).toBeVisible({timeout:30000});
  const url = owner.url();
  const grain = new URL(url).pathname.split('/')[2];
  async function openGrant(title) {
    const {link} = await grantToBob(directory, grain, title);
    await bob.goto(link);
    await expect(bob).toHaveURL(url);
    await expect(bob.getByRole('heading', {name:title, exact:true})).toBeVisible();
    await loaded(bob);
    await expect(toolbarTrash(bob)).toBeVisible();
  }
  async function inTrash(page) {
    await page.goto(url);
    await expect(page.getByText('This grain is in your Trash.')).toBeVisible();
    await expect(toolbarTrash(page)).toHaveCount(0);
    await expect(restore(page)).toBeVisible();
  }
  async function move(page, title) {
    await page.goto(origin + '/grains');
    await select(page, title).check();
    await page.getByRole('main').getByRole('button', {name:'Move to Trash', exact:true}).click();
    await expect(page.getByText('1 grain moved to Trash.')).toBeVisible();
    await expect(select(page, title)).toHaveCount(0);
    await page.goto(origin + '/trash');
    await expect(select(page, title)).toBeVisible();
  }
  await bob.goto(origin + '/login');
  await bob.getByRole('button', {name:'Bob', exact:true}).click();
  await expect(bob.locator('.account-name')).toHaveText(/Bob/);
  const identity = () => bob.frameLocator('.frame-stage iframe:visible').locator('body').evaluate(async () =>
    (await doPost('/session-identity-id', '')).responseText);
  await openGrant('First grant');
  const originalIdentity = await identity();
  assert.match(originalIdentity, /^[a-f0-9]{64}$/);
  await move(bob, 'First grant');
  await inTrash(bob);
  await restore(bob).click();
  await loaded(bob);
  await toolbarTrash(bob).click();
  await bob.getByRole('dialog').getByRole('button', {name:'Move to Trash'}).click();
  await expect(bob).toHaveURL(origin + '/grains');
  await bob.goto(origin + '/trash');
  await expect(select(bob, 'First grant')).toBeVisible();
  await inTrash(bob);
  await openGrant('New grant');
  assert.equal(await identity(), originalIdentity);
  await move(owner, owned);
  await inTrash(owner);
  await bob.goto(url);
  await expect(bob.getByText(/The owner moved this grain to the Trash/)).toBeVisible();
  await expect(restore(bob)).toHaveCount(0);
  await expect(toolbarTrash(bob)).toHaveCount(0);
  await restore(owner).click();
  await loaded(owner);
  await bob.getByRole('button', {name:'Reopen grain'}).click();
  await loaded(bob);
}

async function verifyGrainLinks(directory, browser, owner, grainId) {
  const url = origin + '/grain/' + grainId;
  const share = {name:'Share', exact:true};
  const visitor = await browser.newPage({ignoreHTTPSErrors:true});
  const guest = await browser.newPage({ignoreHTTPSErrors:true});
  const app = visitor.frameLocator('.frame-stage iframe').getByRole('heading', {name:'Test App'});
  try {
    await visitor.goto(url);
    await expect(visitor.getByText('Sign in to open this grain.')).toBeVisible();
    await expect(visitor.getByRole('button', share)).toHaveCount(0);
    await expect(visitor.getByRole('dialog', {name:'Sharing'})).toHaveCount(0);
    await visitor.getByRole('button', {name:'Alice (admin)', exact:true}).click();
    await expect(app).toBeVisible({timeout:30000});
    await expect(visitor).toHaveURL(url);
    await visitor.getByRole('button', {name:/^Account: Alice/}).click();
    await visitor.getByRole('button', {name:'Sign out', exact:true}).click();
    await expect(visitor.locator('.frame-stage iframe')).toHaveCount(0);

    // Signed-out navigation should not disclose whether a grain exists.
    const missing = origin + '/grain/BogusGrainId';
    await visitor.goto(missing);
    await expect(visitor.getByText('Sign in to open this grain.')).toBeVisible();
    await visitor.getByRole('button', {name:'Bob', exact:true}).click();
    async function verifyNoAccess() {
      await expect(visitor.getByRole('alert')).toContainText('This grain is no longer in your list.');
      await expect(visitor.locator('.frame-stage iframe')).toHaveCount(0);
      await expect(visitor.getByRole('button', share)).toHaveCount(0);
      await expect(visitor.getByRole('dialog', {name:'Sharing'})).toHaveCount(0);
    }

    await verifyNoAccess();
    await visitor.goto(url);
    await verifyNoAccess();

    await owner.goto(url);
    const original = 'Installed test grain';
    await expect(owner.frameLocator('.frame-stage iframe:visible').getByRole('heading', {name:'Test App'})).toBeVisible({timeout:30000});
    await expect(owner.getByRole('heading', {name:original, exact:true})).toBeVisible();
    // The copy starts with a named role, while the original stays roleless.
    // This also verifies that the clone has its own copy of the app's files.
    const marker = join(directory, 'var/sandstorm/grains', grainId, 'sandbox/enable-sharing-roles');
    await writeFile(marker, '', {flag:'wx'});
    try {
      await owner.getByRole('button', {name:'Clone grain', exact:true}).click();
      await expect(owner.getByRole('heading', {name:'Copy of ' + original, exact:true})).toBeVisible({timeout:30000});
    } finally {
      await unlink(marker);
    }
    const copy = new URL(owner.url()).pathname.split('/')[2];
    assert.ok(copy && copy !== grainId);
    await expect(owner.frameLocator('.frame-stage iframe:visible').getByRole('heading', {name:'Test App'}))
      .toBeVisible({timeout:30000});
    await owner.reload();
    await expect(owner.getByRole('heading', {name:'Copy of ' + original, exact:true})).toBeVisible();
    await owner.goto(url);
    await expect(owner.getByRole('heading', {name:original, exact:true})).toBeVisible();
    await owner.getByRole('button', share).click();
    const dialog = owner.getByRole('dialog', {name:'Sharing'});
    await dialog.getByLabel('Link label').fill('Temporary visitor');
    await dialog.getByRole('button', {name:'Create link'}).click();
    const link = await dialog.getByLabel('New sharing link').inputValue();
    await guest.goto(link);
    await expect(guest.frameLocator('.frame-stage iframe').getByRole('heading', {name:'Test App'}))
      .toBeVisible({timeout:30000});
    await guest.goto('about:blank');
    await visitor.goto(link);
    await visitor.getByRole('button', {name:'Open anonymously'}).click();
    await expect(app).toBeVisible({timeout:30000});
    await visitor.goto('about:blank');
    await dialog.getByRole('tab', {name:'Who has access'}).click();
    const row = dialog.getByRole('row').filter({hasText:'Temporary visitor'});
    await row.getByRole('button', {name:'Revoke'}).click();
    await dialog.getByRole('button', {name:'Confirm revoke'}).click();
    await expect(row).toHaveCount(0);
    for (const page of [guest, visitor]) {
      await page.goto(link);
      await expect(page.getByRole('alert')).toContainText('This sharing link is no longer available.');
      await expect(page.locator('.frame-stage iframe')).toHaveCount(0);
    }
    await verifyDirectShare(directory, visitor, grainId);
    await verifyResharing(directory, browser, owner, grainId, false);
    await verifyResharing(directory, browser, owner, copy, true);
    await verifyGrainTrash(directory, owner, guest, copy);
  } finally {
    await Promise.all([guest.close(), visitor.close()]);
  }
}

async function verifyNotifications(directory, page, grainId) {
  // Both packages are held solely by the same update notice. Dismissing it
  // must release both, even when the Meteor cleanup worker is paused.
  const updates = {
    'notice-writer': {name:'Notice Writer', packageId:'a'.repeat(32)},
    'notice-reader': {name:'Notice Reader', packageId:'b'.repeat(32)},
  };
  const packages = Object.entries(updates).map(([appId, {packageId}]) =>
    ({_id:packageId, appId, status:'ready', manifest:{}}));
  const paths = packages.map(pkg => join(directory, 'var/sandstorm/apps', pkg._id));
  for (const path of paths) await mkdir(path);
  await mongo(directory, `
    const grain = db.grains.findOne({_id:${JSON.stringify(grainId)}});
    const notice = {userId:grain.userId, isUnread:true, timestamp:new Date()};
    db.users.insertMany([
      {_id:'notice-sender', type:'account', profile:{name:'Activity sender'}},
      {_id:'notice-other', type:'account', profile:{name:'Other sender'}}
    ]);
    db.packages.insertMany(${JSON.stringify(packages)});
    db.notifications.insertMany([
      {...notice, _id:'notice-normal', referral:true},
      {...notice, _id:'notice-updates', appUpdates:${JSON.stringify(updates)}},
      {...notice, _id:'notice-activity', grainId:grain._id, initiatingAccount:'notice-sender'},
      {...notice, _id:'notice-foreign', userId:'notice-other', grainId:grain._id, initiatingAccount:'notice-other'}
    ]);`);
  await page.goto(origin + '/notifications');
  const table = page.getByRole('table', {name:'Notifications'});
  await expect(table.getByText('From Activity sender')).toBeVisible();
  await expect(table.getByText('From Other sender')).toHaveCount(0);
  const update = table.getByRole('row').filter({hasText:'Notice Writer'});
  await expect(update).toContainText('Notice Reader');

  await table.getByRole('button', {name:'Dismiss Referral update'}).click();
  await expect(table.getByRole('button', {name:'Dismiss Referral update'})).toHaveCount(0);
  assert.equal(await mongoValue(directory, "db.notifications.countDocuments({_id:'notice-normal'})"), 0);
  await update.getByRole('button', {name:'Dismiss App updates available'}).click();
  await expect(update).toHaveCount(0);
  await expect.poll(() => mongoValue(directory, `db.packages.countDocuments({appId:{$in:${JSON.stringify(Object.keys(updates))}}})
    + db.notifications.countDocuments({_id:'notice-updates'})`), {timeout:30000}).toBe(0);
  for (const path of paths) await assert.rejects(stat(path), {code:'ENOENT'});
}

async function verifyScheduledJobs(directory, page, grainId) {
  await page.goto(origin + '/grain/' + grainId);
  const app = page.frameLocator('.frame-stage iframe');
  const names = ['hourly', 'hourly-cancel', 'oneshot'];
  for (const [index, name] of names.entries()) {
    await app.locator('#do-schedule-' + name).click();
    await expect(app.locator('#sched-response').nth(index)).toHaveText('Success: true');
  }
  await page.getByRole('button', {name:'Open debug log'}).click();
  const log = page.getByRole('region', {name:'Grain debug log'});
  const grain = JSON.stringify(grainId);
  // Advance only this grain's deadlines. Let the real scheduler claim and
  // finish each callback before advancing the next period.
  for (const round of [1, 2]) {
    const due = await mongoValue(directory, `db.scheduledJobs.updateMany(
      {grainId:${grain},rustJobLease:{$exists:false}},
      {$set:{nextPeriodStart:new Date(0),rustClaimableAt:new Date(0)}}).modifiedCount`);
    assert.equal(due, round === 1 ? names.length : 1);
    await expect.poll(() => log.evaluate((pane, names) => {
      const lines = pane.textContent.split(/\r?\n/);
      return names.map(name => lines.filter(line => line.endsWith('Running job ' + name)).length);
    }, names), {timeout:60000}).toEqual([round, 1, 1]);
    await expect.poll(() => mongoValue(directory, `db.scheduledJobs.find({grainId:${grain}})
      .toArray().map(job => [job.name.defaultText, !job.rustJobLease && job.rustClaimableAt > new Date()])`))
      .toEqual([['hourly', true]]);
  }
}

async function stopGrain(directory, page, grainId) {
  await page.goto('about:blank');
  const pid = await isolatedProcess(directory, 'grain', grainId);
  process.kill(pid, 'SIGTERM');
  await expect.poll(async () => {
    try { await isolatedProcess(directory, 'grain', grainId, 0); return true; }
    catch { return false; }
  }, {timeout:30000}).toBe(true);
}

async function verifyAppHooks(directory, page) {
  const app = await createSeededGrain(directory, page, 'AppHooks test', meteorTestApp);
  await expect(app.locator('#serverRuntime')).toHaveText(
    'serverRuntime: ' + (process.env.EXPECTED_SERVER_RUNTIME ?? 'classic'), {timeout:60000});
  const grainId = new URL(page.url()).pathname.split('/')[2];
  const objectId = 'someObjectId-' + randomBytes(8).toString('hex');
  await app.locator('body').evaluate((_, id) => Meteor.callAsync('schedule', id), objectId);
  const row = `{grainId:${JSON.stringify(grainId)},"name.defaultText":"test job"}`;
  const count = () => mongoValue(directory, `db.scheduledJobs.countDocuments(${row})`);
  await expect.poll(count, {timeout:30000}).toBe(1);

  // Let the scheduler start a new grain process with only the saved capability.
  await stopGrain(directory, page, grainId);
  assert.equal(await mongoValue(directory, `db.scheduledJobs.updateOne(
    {...${row},rustJobLease:{$exists:false}},
    {$set:{nextPeriodStart:new Date(0),rustClaimableAt:new Date(0)}}).modifiedCount`), 1);
  await expect.poll(count, {timeout:90000}).toBe(0);
  await page.goto(mainOrigin + '/grainlog/' + grainId);
  const log = page.getByRole('region', {name:'Grain debug log'});
  await expect(log).toContainText('Restoring callback: ' + objectId, {timeout:30000});
  await expect(log).toContainText('Running callback: ' + objectId);
}

// The first app action after this simulated upgrade comes from a restored
// scheduler capability. No browser opens a view to populate the new schema.
async function verifyColdScheduledActivity(directory, page, grainId) {
  await page.goto(origin + '/grain/' + grainId);
  const frame = page.frameLocator('.frame-stage iframe');
  await expect(frame.getByRole('heading', {name:'Test App'})).toBeVisible({timeout:30000});
  await frame.locator('body').evaluate(() => postScheduledJob({
    shouldCancel:true, refStr:'cold-activity',
  }));
  await expect(frame.locator('#sched-response')).toContainText('Success: true');
  await stopGrain(directory, page, grainId);
  const grain = JSON.stringify(grainId);
  const row = `{grainId:${grain},"name.defaultText":"cold-activity"}`;
  const generation = await mongoValue(directory, `Number(db.grains.findOneAndUpdate(
    {_id:${grain}}, {$inc:{rustUpgradeGeneration:NumberInt(1)}, $unset:{cachedViewInfo:1}},
    {returnDocument:"after"}).rustUpgradeGeneration)`);
  assert.equal(await mongoValue(directory,
    `db.notifications.countDocuments({grainId:${grain},path:"scheduled/activity"})`), 0);
  assert.equal(await mongoValue(directory, `db.scheduledJobs.updateOne(
    {...${row},rustJobLease:{$exists:false},rustClaimableAt:{$gt:new Date()}},
    {$set:{nextPeriodStart:new Date(0),rustClaimableAt:new Date(0)}}).modifiedCount`), 1);
  await expect.poll(() => mongoValue(directory,
    `db.notifications.countDocuments({userId:db.grains.findOne({_id:${grain}}).userId,
      grainId:${grain},path:"scheduled/activity","text.defaultText":"posted a message"})`),
    {timeout:60000}).toBe(1);
  assert.equal(await mongoValue(directory,
    `Number(db.grains.findOne({_id:${grain}}).cachedViewInfo.rustBackgroundActivity.generation)`), generation);
  await expect.poll(() => mongoValue(directory, `db.scheduledJobs.countDocuments(${row})`)).toBe(0);
}

async function withoutMeteor(directory, page, context, grainId, login) {
  await isolated(directory);
  const pid = await isolatedProcess(directory);
  // Prepare the dialog while the grain lease is live, then prove the save does
  // not need Meteor. The lease's existing renewal/expiry rules still apply.
  await page.getByRole('button', {name:'Rename grain', exact:true}).click();
  await page.locator('#rename-grain-title').fill('Native rename with Meteor stopped');
  process.kill(pid, 'SIGSTOP');
  try {
    await page.getByRole('dialog').getByRole('button', {name:'Save title', exact:true}).click();
    await expect(page.getByRole('dialog')).toHaveCount(0);
    await mongo(directory, `if(db.grains.findOne({_id:${JSON.stringify(grainId)}}).title !== 'Native rename with Meteor stopped') throw new Error('Rename did not persist');`);
    console.log('Verified Meteor stopped: native grain rename through the live browser capability');
    await nativeLoginOptions(directory,context);
    await nativeDevLogin(directory,context,grainId);
    await nativeProviderLogins(directory, context, page);
    await nativeCredentialLink(directory,page,grainId);
    await nativeEmailDelivery(directory,page,context,await mongoValue(directory,`db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId`));
    await serveProbe(page,'./installation-probe.ts','installation-probe.js');
    const packageProbeId = 'e'.repeat(32);
    await mongo(directory, `db.packages.insertOne({_id:${JSON.stringify(packageProbeId)},appId:'native-install-probe',status:'download',progress:0.2,manifest:{appVersion:1,appTitle:{defaultText:'Native progress'}}})`);
    try {
      const state = await page.evaluate(async id => (await import('/installation-probe.js')).begin(id),packageProbeId);
      assert.deepEqual(state,{canInstall:true,downloading:true,title:'Native progress'});
      await expect.poll(() => page.evaluate(async () => (await import('/installation-probe.js')).status()?.progress)).toBe(0.2);
      await mongo(directory, `db.packages.updateOne({_id:${JSON.stringify(packageProbeId)}},{$set:{status:'verify',progress:0.8}})`);
      await expect.poll(() => page.evaluate(async () => (await import('/installation-probe.js')).status()?.progress)).toBe(0.8);
      console.log('Verified Meteor stopped: native installation catalog, status, and live progress');
      await assert.rejects(page.evaluate(async id => (await import('/installation-probe.js')).confirm(id),packageProbeId), /not ready/);
      await mongo(directory, `db.packages.updateOne({_id:${JSON.stringify(packageProbeId)}},{$set:{status:'ready','manifest.actions':[{input:{none:null},title:{defaultText:'Create native'},command:{argv:['/test','--new']}}]}})`);
      assert.equal(await page.evaluate(async id => (await import('/installation-probe.js')).confirm(id),packageProbeId),true);
      await mongo(directory, `const owner=db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId; const action=db.userActions.findOne({userId:owner,packageId:${JSON.stringify(packageProbeId)}}); if(!action || action.command.argv[1]!=='--new' || action.title.defaultText!=='Create native') throw new Error('Native confirmation did not publish actions');`);
      console.log('Verified Meteor stopped: native ready-package confirmation and action publication');
      await mongo(directory, `const owner=db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId; db.grains.insertOne({_id:'nativeUpgradeProbe',userId:owner,appId:'native-install-probe',appVersion:0,packageId:'old-probe',packageSalt:'old'}); db.sessions.insertOne({_id:'nativeUpgradeProbeSession',grainId:'nativeUpgradeProbe'});`);
      const upgradePid = await isolatedProcess(directory, 'grain', grainId);
      // Temporarily put the running test grain in this app's upgrade selection.
      // Restore its real package metadata before Meteor can reopen it.
      await mongo(directory, `const grain=db.grains.findOne({_id:${JSON.stringify(grainId)}}); db.grains.updateOne({_id:grain._id},{$set:{nativeUpgradeOriginal:{appId:grain.appId,appVersion:grain.appVersion,packageId:grain.packageId,packageSalt:grain.packageSalt},appId:'native-install-probe',appVersion:0}});`);
      assert.equal(await page.evaluate(async id => (await import('/installation-probe.js')).upgrade(id),packageProbeId),true);
      await expect.poll(async () => {
        try { await readFile(`/proc/${upgradePid}/status`); return false; } catch { return true; }
      }).toBe(true);
      await mongo(directory, `const grain=db.grains.findOne({_id:'nativeUpgradeProbe'}); if(grain.packageId!==${JSON.stringify(packageProbeId)} || grain.appVersion!==1 || grain.packageSalt==='old' || db.sessions.countDocuments({grainId:'nativeUpgradeProbe'})) throw new Error('Native upgrade failed');`);
      console.log('Verified Meteor stopped: native grain upgrade, session invalidation, and running supervisor shutdown');

    } finally {
      await page.evaluate(async () => (await import('/installation-probe.js')).close());
      await mongo(directory, `const grain=db.grains.findOne({_id:${JSON.stringify(grainId)}}); if(grain.nativeUpgradeOriginal) db.grains.updateOne({_id:grain._id},{$set:grain.nativeUpgradeOriginal,$unset:{nativeUpgradeOriginal:''}}); db.grains.deleteOne({_id:'nativeUpgradeProbe'}); db.sessions.deleteMany({grainId:'nativeUpgradeProbe'}); db.userActions.deleteMany({packageId:${JSON.stringify(packageProbeId)}}); db.packages.deleteOne({_id:${JSON.stringify(packageProbeId)}})`);
    }

    await nativeInstaller(directory,page,context);
    await nativeMaintenance(directory,page,context,grainId);

    process.kill(pid, 'SIGCONT');
    await page.reload();
    await page.frameLocator('iframe').locator('#do-test-system-api').waitFor({timeout:30000});
    process.kill(pid, 'SIGSTOP');

    assert.equal((await stat(join(directory, 'var/sandstorm/socket/rust-shell-backend'))).mode & 0o777, 0o600);
    await serveProbe(page,'./grain-management-probe.ts','grain-management-probe.js');
    const grainPid = await isolatedProcess(directory, 'grain', grainId);
    await mongo(directory, `db.sessions.updateMany({grainId:${JSON.stringify(grainId)}},{$set:{nativeRestartGate:true}}); if(!db.sessions.countDocuments({nativeRestartGate:true})) throw new Error('Expected live grain sessions');`);
    const restart = id => page.evaluate(async id => (await import('/grain-management-probe.js')).restart(id), id);
    await restart(grainId);
    await expect.poll(async () => {
      try { await readFile(`/proc/${grainPid}/status`); return false; } catch { return true; }
    }).toBe(true);
    await restart(grainId); // Already stopped is success.
    await assert.rejects(restart('missing-grain'), /Only the owner/);
    await mongo(directory, `if(!db.sessions.countDocuments({nativeRestartGate:true})) throw new Error('Restart deleted sessions'); db.sessions.updateMany({nativeRestartGate:true},{$unset:{nativeRestartGate:''}});`);
    console.log('Verified Meteor stopped: native restart, owner-only access, already-stopped success, preserved sessions');
    await nativeBackups(directory, page, context, grainId);
    // Reopen while Meteor is available, then freeze it again before trashing.
    process.kill(pid, 'SIGCONT');
    await page.reload();
    await page.frameLocator('iframe').locator('#do-test-system-api').waitFor({timeout:30000});
    process.kill(pid, 'SIGSTOP');
    const trashPid = await isolatedProcess(directory, 'grain', grainId);
    await page.evaluate(async id => (await import('/grain-management-probe.js')).trash(id), grainId);
    await expect.poll(async () => {
      try { await readFile(`/proc/${trashPid}/status`); return false; } catch { return true; }
    }).toBe(true);
    await mongo(directory, `if(!db.grains.findOne({_id:${JSON.stringify(grainId)}}).trashed || db.sessions.countDocuments({grainId:${JSON.stringify(grainId)}})) throw new Error('Owned trash failed to mark grain and remove sessions');`);
    await page.evaluate(async id => (await import('/grain-management-probe.js')).restore(id), grainId);
    console.log('Verified Meteor stopped: native owner trash shuts down a running grain and removes its sessions');

    // Start the following list tests with no restored tabs.
    await page.evaluate(() => sessionStorage.clear());
    await page.goto(origin + '/grains');
    await page.locator('.grain-name').first().waitFor();
    await nativeTls(directory, context);
    await nativeImages(directory, page, context, grainId);
    await page.reload();
    await page.locator('.grain-name').first().waitFor({timeout:30000});
    assert.ok((await rpcSession(context, origin)).account);
    await mongo(directory, `db.grains.updateOne({_id:${JSON.stringify(grainId)}},{$set:{title:'Written while Meteor stopped'}})`);
    await expect(page.locator('.grain-name').filter({hasText:'Written while Meteor stopped'})).toBeVisible();
    await page.getByRole('link', {name:'Apps', exact:true}).click();
    await page.locator('.app-tile[href^="/apps/"]').first().waitFor();
    await mongo(directory, `const account=db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId; db.userActions.updateMany({userId:account},{$set:{appTitle:{defaultText:'Updated while Meteor stopped'}}})`);
    await page.locator('.app-tile').filter({hasText:'Updated while Meteor stopped'}).first().waitFor();
    // Ordinary notification mutations must also work without the bridge.
    await mongo(directory, `const account=db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId; db.notifications.insertMany([
      {_id:'native-read-gate',text:{defaultText:'Native read test'},userId:account,grainId:${JSON.stringify(grainId)},isUnread:true,timestamp:new Date()},
      {_id:'native-dismiss-gate',userId:account,text:{defaultText:'Native dismiss test'},isUnread:true,timestamp:new Date()},
      {_id:'native-foreign-gate',userId:'other-test-account',isUnread:true,timestamp:new Date()}
    ])`);
    await page.goto(origin+'/notifications');
    await page.getByText('Native read test',{exact:true}).waitFor();
    await page.getByRole('checkbox',{name:'Select all shown notifications'}).check();
    await page.getByRole('button',{name:'Mark as read',exact:true}).click();
    await expect(page.locator('.notification-item [aria-label="Unread"]')).toHaveCount(0);
    await mongo(directory, `const account=db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId; if(db.notifications.countDocuments({userId:account,isUnread:true})!==0 || !db.notifications.findOne({_id:'native-foreign-gate'}).isUnread) throw new Error('Mark as read crossed account scope'); db.notifications.updateOne({_id:'native-read-gate'},{$set:{isUnread:true}})`);
    const readRow = page.locator('.notification-item').filter({hasText:'Native read test'});
    await readRow.getByLabel('Unread',{exact:true}).waitFor();
    await expect(readRow.locator('.message p a')).toHaveAttribute('href', '/grain/' + grainId);
    await readRow.getByRole('link',{name:'Native read test'}).dispatchEvent('auxclick',{button:1});
    await expect(readRow.getByLabel('Unread',{exact:true})).toHaveCount(0);
    await mongo(directory, `if(db.notifications.findOne({_id:'native-read-gate'}).isUnread) throw new Error('Click did not mark notification read')`);
    await page.goto(origin+'/notifications');
    await page.locator('.notification-item').filter({hasText:'Native dismiss test'}).getByRole('checkbox').check();
    await page.getByRole('button',{name:'Dismiss',exact:true}).click();
    await expect(page.getByText('Native dismiss test',{exact:true})).toHaveCount(0);
    await mongo(directory, `if(db.notifications.findOne({_id:'native-dismiss-gate'})) throw new Error('Dismiss did not persist')`);
    console.log('Verified Meteor stopped: account-scoped bulk read, individual read, ordinary dismiss');
    await mongo(directory, `const account=db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId;
      if(!db.users.findOne({_id:account}).isAdmin) throw new Error('Admin fixture required');
      db.notifications.insertMany([
        {_id:'native-stats-detail',userId:account,admin:{type:'reportStats'},timestamp:new Date()},
        {_id:'native-referral-detail',userId:account,referral:true,timestamp:new Date()},
        {_id:'native-identity-detail',userId:account,identityChanges:true,timestamp:new Date()}
      ]);
      db.users.insertOne({_id:'native-referral-person',type:'account',referredBy:account,profile:{name:'Native Referral Person'}});
      db.activityStats.insertOne({timestamp:new Date(),daily:{activeUsers:17}});
    `);
    await page.goto(origin+'/notifications');
    await page.getByRole('button',{name:'Referral update',exact:true}).first().click();
    await expect(page.getByRole('dialog').getByText('Native Referral Person',{exact:true})).toBeVisible();
    await page.getByRole('dialog').getByRole('button',{name:'Close',exact:true}).click();
    await page.getByRole('button',{name:'Account identities have changed',exact:true}).first().click();
    await expect(page.getByRole('dialog')).toContainText('No action is required');
    await page.getByRole('dialog').getByRole('button',{name:'Close',exact:true}).click();
    await page.getByRole('button',{name:'Administration',exact:true}).first().click();
    await page.getByText('Preview collected statistics',{exact:true}).click();
    await expect(page.getByRole('dialog').locator('pre')).toContainText('"activeUsers": 17');
    await page.getByRole('button',{name:'Disable reporting',exact:true}).click();
    await expect(page.getByRole('dialog')).toContainText('Reporting preference saved.');
    await mongo(directory, "if(db.settings.findOne({_id:'reportStats'}).value!==false || db.notifications.countDocuments({'admin.type':'reportStats'})!==0) throw new Error('Reporting preference/notice cleanup failed')");
    await page.getByRole('dialog').getByRole('button',{name:'Close',exact:true}).click();
    console.log('Verified Meteor stopped: referral/identity details, admin statistics preview and atomic reporting preference');
    await mongo(directory, `const account=db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId;
      db.grains.insertMany([
        {_id:'native-restore-owned',userId:account,title:'Native owned restore',trashed:new Date()},
        {_id:'native-restore-shared',userId:'other-test-account',title:'Owner title',trashed:new Date()}
      ]);
      for(const [id,recipient] of [['native-restore-mine',account],['native-restore-other','another-test-account']])
        db.apiTokens.insertOne({_id:id,grainId:'native-restore-shared',accountId:'other-test-account',trashed:new Date(),created:new Date(),owner:{user:{accountId:recipient,title:'Native shared restore',denormalizedGrainMetadata:{appId:'test',appTitle:{defaultText:'Test'}}}}});
    `);
    await page.goto(origin+'/trash');
    await serveProbe(page,'./grain-management-probe.ts','grain-management-probe.js');
    const states = () => page.evaluate(async () => (await import('/grain-management-probe.js')).states(['native-restore-owned','native-restore-shared','missing-grain']));
    assert.deepEqual(await states(),{'native-restore-owned':'trashed','native-restore-shared':'trashed','missing-grain':'unavailable'});
    for(const title of ['Native owned restore','Native shared restore']) await page.getByRole('checkbox',{name:'Select '+title,exact:true}).check();
    await page.getByRole('button',{name:'Restore',exact:true}).click();
    await expect(page.getByText('2 grains restored.',{exact:true})).toBeVisible();
    assert.deepEqual(await states(),{'native-restore-owned':'active','native-restore-shared':'ownerTrashed','missing-grain':'unavailable'});
    await mongo(directory, "if(db.grains.findOne({_id:'native-restore-owned'}).trashed || db.apiTokens.findOne({_id:'native-restore-mine'}).trashed || !db.grains.findOne({_id:'native-restore-shared'}).trashed || !db.apiTokens.findOne({_id:'native-restore-other'}).trashed) throw new Error('Restore crossed owner or recipient scope')");
    await page.getByRole('link',{name:'Grains',exact:true}).click();
    await expect(page.getByRole('checkbox',{name:'Select Native owned restore',exact:true})).toBeVisible();
    await expect(page.getByRole('checkbox',{name:'Select Native shared restore',exact:true})).toBeVisible();
    console.log('Verified Meteor stopped: grain state RPC, owned/shared restoration and live list updates');
    await mongo(directory, `const account=db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId;
      db.sessions.insertMany([
        {_id:'native-trash-mine',grainId:'native-restore-shared',userId:account,rustShellSession:true},
        {_id:'native-trash-other',grainId:'native-restore-shared',userId:'another-test-account',rustShellSession:true},
        {_id:'native-trash-legacy',grainId:'native-restore-shared',userId:account},
      ]);`);
    for(const title of ['Native owned restore','Native shared restore']) await page.getByRole('checkbox',{name:'Select '+title,exact:true}).check();
    await page.getByRole('button',{name:'Move to Trash',exact:true}).click();
    await expect(page.getByText('2 grains moved to Trash.',{exact:true})).toBeVisible();
    assert.deepEqual(await states(),{'native-restore-owned':'trashed','native-restore-shared':'trashed','missing-grain':'unavailable'});
    await mongo(directory, "if(db.sessions.findOne({_id:'native-trash-mine'}) || !db.sessions.findOne({_id:'native-trash-other'}) || !db.sessions.findOne({_id:'native-trash-legacy'}) || !db.apiTokens.findOne({_id:'native-restore-mine'}).trashed) throw new Error('Recipient trash crossed session scope'); db.sessions.deleteMany({_id:{$in:['native-trash-other','native-trash-legacy']}})");
    await expect(page.getByRole('checkbox',{name:'Select Native owned restore',exact:true})).toHaveCount(0);
    await expect(page.getByRole('checkbox',{name:'Select Native shared restore',exact:true})).toHaveCount(0);
    console.log('Verified Meteor stopped: bulk native trash, live list removal, recipient session isolation');
    await page.goto(origin+'/trash');
    for(const title of ['Native owned restore','Native shared restore']) await page.getByRole('checkbox',{name:'Select '+title,exact:true}).check();
    await page.getByRole('button',{name:'Delete permanently',exact:true}).click();
    await page.getByRole('dialog').getByRole('button',{name:'Confirm permanent deletion',exact:true}).click();
    await expect(page.getByText('2 grains permanently removed.',{exact:true})).toBeVisible();
    assert.deepEqual(await states(),{'native-restore-owned':'unavailable','native-restore-shared':'unavailable','missing-grain':'unavailable'});
    await mongo(directory, "if(db.grains.findOne({_id:'native-restore-owned'}) || !db.grains.findOne({_id:'native-restore-shared'}) || db.apiTokens.findOne({_id:'native-restore-mine'}) || !db.apiTokens.findOne({_id:'native-restore-other'})) throw new Error('Permanent removal crossed account scope')");
    console.log('Verified Meteor stopped: native permanent deletion and recipient-only forgetting');




    // Account display and verified primary-email selection also run without Meteor.
    await mongo(directory, `const user=db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId;
      db.users.insertOne({_id:'native-account-email',services:{email:{email:'native@example.test'}}});
      db.users.updateOne({_id:user},{$push:{nonloginCredentials:{id:'native-account-email'}}});`);
    try {
      await serveProbe(page, './account-probe.ts', 'account-probe.js');
      assert.deepEqual(await page.evaluate(async () => {
        const probe = await import('/account-probe.js');
        return probe.checkSettings('native@example.test');
      }), {read:true,rejected:true,updated:true,promoted:true,demoted:true,lastLogin:true,foreign:true,unlinked:true});
      await mongo(directory, `const user=db.users.findOne({_id:db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId});
        if(user.primaryEmail!=='native@example.test') throw new Error('Native primary email not persisted');`);
      console.log('Verified Meteor stopped: native account settings, primary email, credential promotion/demotion/unlink, last-login and foreign-credential rejection');
    } finally {
      await mongo(directory, `const user=db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId;
        db.users.updateOne({_id:user},{$pull:{nonloginCredentials:{id:'native-account-email'}},$unset:{primaryEmail:1}});
        db.users.deleteOne({_id:'native-account-email'});`);
    }

    // Native profile reads and writes must remain usable with Meteor stopped.
    await saveTestProfile(page);
    await mongo(directory, `const user=db.users.findOne({_id:db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId}); if(user.profile.name!=='Alice Native'||user.profile.handle!=='alice_native'||user.profile.pronoun!=='robot'||!user.hasCompletedSignup) throw new Error('Native profile not persisted'); db.users.updateOne({_id:user._id},{$set:{'profile.name':'Alice External'}})`);
    await page.getByText('The profile was updated by someone else.', {exact:true}).waitFor();
    await expect(page.getByLabel('Display name', {exact:true})).toHaveValue('Alice Native');
    await page.locator('.profile-update').getByRole('button', {name:'Refresh', exact:true}).click();
    await expect(page.getByLabel('Display name', {exact:true})).toHaveValue('Alice External');
    const {image, uploadUrl} = await uploadTestAvatar(page);
    const avatar = page.getByAltText('Current avatar', {exact:true});
    const src = await avatar.getAttribute('src');
    assert.ok(src.startsWith('/profile-picture/'));
    await expect.poll(() => avatar.evaluate(img => img.naturalWidth)).toBe(512);
    const fetched=await context.request.get(origin+src);
    assert.equal(fetched.status(),200); assert.equal(fetched.headers()['content-type'],'image/jpeg');
    assert.match(fetched.headers()['cache-control'],/immutable/);
    assert.equal((await context.request.get(origin+src,{headers:{Cookie:''}})).status(),200);
    assert.ok((await fetched.body()).length<=65536);
    // A prepared upload cannot cross accounts or bypass same-origin admission.
    const wrong = new URL(uploadUrl); wrong.searchParams.set('account','wrong');
    assert.equal((await context.request.post(wrong.href,{headers:{Origin:origin},data:image})).status(),403);
    assert.equal((await context.request.post(uploadUrl,{headers:{Origin:'https://other.invalid'},data:image})).status(),403);
    assert.equal((await context.request.post(uploadUrl,{headers:{Origin:origin},data:Buffer.alloc(65537)})).status(),400);
    assert.equal((await context.request.post(uploadUrl,{headers:{Origin:origin},data:Buffer.from('<svg/>')})).status(),400);
    await page.reload();
    await expect(page.getByLabel('Display name', {exact:true})).toHaveValue('Alice External');
    await expect.poll(() => page.getByAltText('Current avatar',{exact:true}).evaluate(img => img.naturalWidth)).toBe(512);
    console.log('Verified Meteor stopped: native profile edits, external-change banner, cropped avatar upload/serving, upload admission');
    // Invalidate an already-open root RPC, not just the next HTTP request.
    await mongo(directory, `db.users.updateOne({_id:db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId},{$set:{suspended:{reason:'isolated test'}}})`);
    await expect.poll(async () => (await rpcSession(context, origin)).account).toBeNull();
    assert.equal((await context.request.post(uploadUrl,{headers:{Origin:origin},data:image})).status(),401);
    await expect(page.getByRole('link', {name:'Sign in with Sandstorm', exact:true})).toBeVisible({timeout:15000});
    await mongo(directory, `db.users.updateOne({_id:db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId},{$unset:{suspended:''}})`);
    await page.reload();
    await expect(page.locator('.account-name')).toHaveText(/Alice/);

    // Force an unconfirmed backend deletion, then restart Rust. The committed
    // cleanup record must survive and remove the real grain's data afterward.
    await serveProbe(page,'./grain-management-probe.ts','grain-management-probe.js');
    await assert.rejects(page.evaluate(async id => (await import('/grain-management-probe.js')).remove(id), grainId), /Move the grain to Trash/);
    await page.evaluate(async id => (await import('/grain-management-probe.js')).trash(id), grainId);
    const backendSocket = join(directory,'var/sandstorm/socket/rust-shell-backend');
    const parkedSocket = backendSocket+'.recovery-test';
    const grainDirectory = join(directory,'var/sandstorm/grains',grainId);
    assert.ok((await stat(grainDirectory)).isDirectory());
    await rename(backendSocket,parkedSocket);
    try {
      await assert.rejects(page.evaluate(async id => (await import('/grain-management-probe.js')).remove(id), grainId));
      await mongo(directory, `if(db.grains.findOne({_id:${JSON.stringify(grainId)}}) || !db.rustShellPendingGrainDeletes.findOne({_id:${JSON.stringify(grainId)}})) throw new Error('Unconfirmed deletion lost durable cleanup');`);
      assert.ok((await stat(grainDirectory)).isDirectory());
      process.kill(await isolatedProcess(directory,'rust'),'SIGKILL');
    } finally { await rename(parkedSocket,backendSocket); }
    await expect.poll(async () => {
      try { await stat(grainDirectory); return false; } catch(error) { if(error.code==='ENOENT') return true; throw error; }
    },{timeout:30000}).toBe(true);
    await expect.poll(() => rpcSession(context, origin).then(s => !!s.account, () => false), {timeout:30000}).toBe(true);
    await mongo(directory, `if(db.rustShellPendingGrainDeletes.findOne({_id:${JSON.stringify(grainId)}})) throw new Error('Acknowledged deletion was not retired');`);
    await page.reload();
    await expect(page.locator('.account-name')).toHaveText(/Alice/);
    console.log('Verified Meteor stopped: interrupted file deletion recovered after Rust restart');
    const sessionKey = createHash('sha256').update(login).digest('hex');
    const endpoint = 'https://idp.example.test/logout?tenant=one';
    await mongo(directory,`
      const account = db.rustShellLinkedSessions.findOne({_id:${JSON.stringify(sessionKey)}}).accountId;
      db.users.insertOne({_id:'recovery-saml',services:{saml:{id:'Alice & Bob'}}});
      db.users.updateOne({_id:account},{$push:{loginCredentials:{id:'recovery-saml'}}});
      db.settings.replaceOne({_id:'samlLogout'},{value:${JSON.stringify(endpoint)}},{upsert:true});
    `);
    const logout = await context.request.post(origin+'/auth/logout',{headers:{Origin:origin}});
    assert.equal(logout.status(),200);
    assert.equal((await logout.json()).redirectUrl,undefined, 'a development-account session signs out locally');
    assert.equal((await rpcSession(context, origin)).account, null);
    // Replaying the old cookie must fail too: logout revoked durable authority.
    assert.equal((await rpcSession(context, origin, login)).account, null);
    console.log('Verified Meteor stopped: authenticated reload, live grain/app reads, live suspension, native logout');
  } finally { process.kill(pid, 'SIGCONT'); }
}

async function verifyClaimedNotificationHandle(directory, context, appOrigin, grainId, recipient) {
  const secret = () => randomBytes(32).toString('base64url');
  const digest = value => createHash('sha256').update(value).digest('base64');
  const source = secret();
  const request = secret();
  const notice = secret();
  const sourceId = digest(source);
  const requestId = digest(request);
  const post = (path, data) => context.request.post(appOrigin + path, {data, timeout:15000});
  // Claim in a separate tab and keep the live handle in the grain across sessions.
  const claimant = await context.newPage();
  try {
    await claimant.goto(origin + '/grain/' + grainId);
    await expect(claimant.frameLocator('.frame-stage iframe').getByRole('heading', {name:'Test App'})).toBeVisible();
    const iframe = claimant.locator('.frame-stage iframe');
    const init = new URL(await iframe.getAttribute('src'));
    const sessionId = init.searchParams.get('sessionid');
    assert.ok(sessionId);
    assert.notEqual(init.origin, appOrigin);
    await mongo(directory, `db.notifications.insertOne({ _id:${JSON.stringify(notice)}, grainId:${JSON.stringify(grainId)}, userId:${JSON.stringify(recipient)} });
      db.apiTokens.insertMany(${JSON.stringify([
        {_id:sourceId, frontendRef:{notificationHandle:notice}, owner:{grain:{grainId}}},
        {_id:requestId, parentToken:sourceId, owner:{clientPowerboxRequest:{grainId,sessionId}}},
      ])}.map(row => ({...row, created:new Date()})));`);
    assert.ok((await context.request.post(init.origin + '/claim-handle', {data:request, timeout:15000})).ok());
    await mongo(directory, `db.apiTokens.deleteOne({_id:${JSON.stringify(requestId)}})`);
    const close = claimant.getByRole('button', {name:'Close ' + await iframe.getAttribute('title'), exact:true});
    await claimant.locator('li').filter({has:close}).hover();
    await close.click();
    await expect.poll(() => mongoValue(directory, `db.sessions.countDocuments({_id:${JSON.stringify(sessionId)}})`)).toBe(0);
  } finally {
    await claimant.close();
  }
  const saved = await post('/save-held-handle', '');
  assert.equal(saved.status(), 200, 'Saving the live handle after closing the claiming session');
  const child = await saved.text();
  const row = await mongoValue(directory, `db.apiTokens.findOne({_id:${JSON.stringify(digest(child))}})`);
  assert.equal(row.parentToken, sourceId);
  assert.equal(row.owner.grain.grainId, grainId);
  assert.ok(row.requirements.some(({permissionsHeld}) =>
    permissionsHeld?.grainId === grainId && permissionsHeld.accountId === recipient));
  const derived = await post('/resave-grant', child);
  assert.equal(derived.status(), 200);
  await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(sourceId)}}, {$set:{revoked:true}})`);
  assert.ok(!(await post('/save-held-handle', '')).ok());
  assert.equal(await mongoValue(directory, `db.apiTokens.countDocuments({parentToken:${JSON.stringify(sourceId)}})`), 1);
  assert.ok(!(await post('/resave-grant', child)).ok());
  for (const token of [await derived.text(), child]) {
    assert.ok((await post('/drop-grant', token)).ok());
  }
  assert.equal(await mongoValue(directory, `db.notifications.countDocuments({_id:${JSON.stringify(notice)}})`), 1);
  assert.ok((await post('/drop-grant', source)).ok());
  assert.equal(await mongoValue(directory, `db.notifications.countDocuments({_id:${JSON.stringify(notice)}})`), 0);
}

async function verifyDirectNotificationHandles(directory, context, appOrigin, grainId, sessionId, recipient) {
  const post = (path, data = '') => context.request.post(appOrigin + path, {data, timeout:15000});
  for (const action of ['release', 'save', 'failed-save']) {
    const request = randomBytes(32).toString('base64url');
    const requestId = createHash('sha256').update(request).digest('base64');
    const notice = 'direct-' + requestId;
    const dependency = 'condition-' + requestId;
    const noticeCount = () => mongoValue(directory, `db.notifications.countDocuments({_id:${JSON.stringify(notice)}})`);
    await mongo(directory, `db.notifications.insertOne(${JSON.stringify({_id:notice, grainId, userId:recipient})});
      db.apiTokens.insertMany(${JSON.stringify([
        {_id:dependency, owner:{grain:{grainId}}, frontendRef:{identity:recipient}},
        {_id:requestId, frontendRef:{notificationHandle:notice}, owner:{clientPowerboxRequest:{sessionId,grainId}},
          requirements:[{tokenValid:dependency}]},
      ])}.map(row => ({...row, created:new Date()})));`);
    assert.ok((await post('/claim-handle', request)).ok());
    let saved;
    if (action === 'save') {
      const response = await post('/save-held-handle');
      assert.equal(response.status(), 200);
      saved = await response.text();
      // A second live claim of the same request has never been saved.
      assert.ok((await post('/claim-handle', request)).ok());
    } else if (action === 'failed-save') {
      await mongo(directory, `db.apiTokens.deleteOne({_id:${JSON.stringify(dependency)}})`);
      assert.ok(!(await post('/save-held-handle')).ok());
    }
    assert.equal(await noticeCount(), 1);
    const revision = () => mongoValue(directory, `db.notifications.findOne({_id:${JSON.stringify(notice)}})?.handleDropRevision ?? 0`);
    const before = await revision();
    assert.ok((await post('/release-held-handle')).ok());
    if (saved) {
      await expect.poll(revision).toBeGreaterThan(before);
      assert.equal(await noticeCount(), 1);
      assert.ok((await post('/drop-grant', saved)).ok());
    }
    // The requester token is still present when the last durable reference goes away.
    await expect.poll(noticeCount).toBe(0);
    await mongo(directory, `db.apiTokens.deleteOne({_id:${JSON.stringify(requestId)}})`);
    await mongo(directory, `db.apiTokens.deleteOne({_id:${JSON.stringify(dependency)}})`);
  }
}

async function verifyApiHostDiscovery(directory, context) {
  const id = randomBytes(16).toString('hex');
  const url = mainOrigin.replace('local.sandstorm.io', 'api-' + id + '.local.sandstorm.io');
  // Binary bodies predate the current string-only discovery issuer.
  await mongo(directory, `db.apiHosts.insertOne({_id:${JSON.stringify(id)},
    resources:{'/binary':{type:'application/octet-stream', body:BinData(0, 'AP8=')},
      '/malformed':{type:'bad\\r\\nheader',body:'invalid'}}, options:{dav:[5]}})`);
  const request = (method, path) => context.request.fetch(url + path, {method, timeout:5000});
  try {
    assert.deepEqual(await (await request('GET', '/binary')).body(), Buffer.from([0,255]));
    for (const [method, path] of [['GET','/malformed'], ['OPTIONS','/']]) {
      const bad = await request(method, path);
      assert.equal(bad.status(), 500);
      assert.equal(await bad.text(), 'Discovery lookup failed.');
    }
  } finally {
    await mongo(directory, `db.apiHosts.deleteOne({_id:${JSON.stringify(id)}})`);
  }
  assert.equal((await request('GET', '/binary')).status(), 401);
  const missing = await request('OPTIONS', '/');
  assert.equal(missing.status(), 200);
  assert.equal(missing.headers().dav, undefined);
}

async function verifyOfferRenewal(browser, url, token, revoke) {
  const page = await browser.newPage({ignoreHTTPSErrors:true});
  const key = 'rustOfferTemplate:recovery';
  try {
    await page.clock.install();
    await page.route(origin + '/test-offer', route => route.fulfill({contentType:'text/html', body:'<body></body>'}));
    await page.goto(origin + '/test-offer');
    const initial = await page.evaluate(({url, token, key}) => {
      const expires = Date.now() + 300000;
      sessionStorage.setItem(key, JSON.stringify({host:new URL(url).host, token, expires,
        renderedTemplate:'Connect your client'}));
      const iframe = document.createElement('iframe');
      iframe.src = '/offer-template.html#recovery';
      document.body.appendChild(iframe);
      return expires;
    }, {url, token, key});
    const offer = page.frameLocator('iframe').locator('#text');
    const deadline = () => page.evaluate(key => JSON.parse(sessionStorage.getItem(key))?.expires, key);
    await expect(offer).toHaveText('Connect your client');
    const tick = async status => {
      const reply = page.waitForResponse(r => r.url() === url + '/' && r.request().method() === 'POST');
      await page.clock.fastForward(60000);
      assert.equal((await reply).status(), status);
    };
    await page.route(url + '/', route => route.fulfill({
      status:503, headers:{'Access-Control-Allow-Origin':'*'}, body:'Temporarily unavailable',
    }), {times:1});
    await tick(503);
    assert.equal(await deadline(), initial);
    await tick(200);
    await expect.poll(deadline).toBeGreaterThan(initial);
    await revoke();
    await tick(403);
    await expect(offer).toContainText('expired');
    assert.equal(await deadline(), undefined);
  } finally {
    await page.close();
  }
}

async function verifyApiSessions(directory, context, grainId, meteorToken, shellOrigin = mainOrigin) {
  const issuer = await context.newPage();
  try {
    await issuer.goto(shellOrigin);
    await issuer.waitForFunction(() => globalThis.Meteor?.status?.().connected);
    await issuer.evaluate(token => new Promise((resolve, reject) =>
      Meteor.loginWithToken(token, error => error ? reject(error) : resolve())), meteorToken);
    if (shellOrigin === mainOrigin) {
      await issuer.goto(shellOrigin + '/grain/' + grainId);
      await issuer.frameLocator('iframe.grain-frame').getByRole('heading', {name:'Test App'}).waitFor();
    }
    for (const forSharing of [true, false]) {
      const issued = await issuer.evaluate(({grainId, forSharing}) => Meteor.callAsync('newApiToken',
        {accountId:Meteor.userId()}, grainId, 'API session test',
        forSharing ? {allAccess:null} : {none:null}, {webkey:{forSharing, expiresIfUnusedDuration:60000}}),
        {grainId, forSharing});
      const host = forSharing ? 'api-' + createHash('sha256').update('x' + issued.token).digest('hex').slice(0,32) : 'api';
      const url = shellOrigin.replace('local.sandstorm.io', host + '.local.sandstorm.io');
      const headers = {Authorization:'Bearer ' + issued.token};
      if (!forSharing) Object.assign(headers, {'X-Sandstorm-Passthrough':'address', 'X-Real-Ip':'192.0.2.1'});
      const get = path => context.request.get(url + path, {headers, timeout:10000});
      assert.equal((await context.request.get(url + '/visitor', {headers:{Authorization:'Bearer invalid-test-credential'}})).status(), 403);
      const websocket = authorization => context.request.get(url + '/visitor', {headers:{
        ...headers, Authorization:authorization, Connection:'Upgrade', Upgrade:'websocket',
        'Sec-WebSocket-Version':'13', 'Sec-WebSocket-Key':randomBytes(16).toString('base64'),
      }});
      assert.equal((await websocket('Bearer invalid-test-credential')).status(), 403);
      const row = `db.apiTokens.findOne({_id:${JSON.stringify(issued.id)}})`;
      const setTokenFields = fields => mongo(directory,
        `db.apiTokens.updateOne({_id:${JSON.stringify(issued.id)}},{$set:${fields}})`);
      const meteor = shellOrigin === mainOrigin ? await isolatedProcess(directory) : undefined;
      if (meteor) process.kill(meteor, 'SIGSTOP');
      try {
        await setTokenFields('{expiresIfUnused:new Date(1)}');
        assert.equal((await get('/visitor')).status(), 403);
        assert.equal(await mongoValue(directory, `Number(${row}.expiresIfUnused)`), 1);
        if (meteor) {
          await setTokenFields('{expiresIfUnused:null,parentToken:"absent-api-session-parent"}');
          assert.equal((await get('/visitor')).status(), 403, 'unprovable grant is denied with Meteor paused');
          await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(issued.id)}},{$unset:{parentToken:1}})`);
        }
        await setTokenFields('{expiresIfUnused:new Date(Date.now()+60000),expires:new Date(Date.now()+30*86400000)}');
        if (meteor) {
          const barrier = join(directory, 'var/sandstorm/grains', grainId, 'sandbox/stall-next-view-info');
          const unusedDeadline = await mongoValue(directory, `Number(${row}.expiresIfUnused)`);
          await writeFile(barrier, '', {flag:'wx'});
          try {
            const [pending] = await Promise.all([
              get('/visitor'),
              (async () => {
                await expect.poll(async () => {
                  try { await stat(barrier); return false; }
                  catch (error) { if (error.code === 'ENOENT') return true; throw error; }
                }).toBe(true);
                assert.ok(await mongoValue(directory, `Number(${row}.expiresIfUnused) > Date.now()`));
                await setTokenFields('{revoked:true}');
              })(),
            ]);
            assert.equal(pending.status(), 403, 'stalled open ends before the backend replies');
          } finally {
            await unlink(barrier).catch(error => { if (error.code !== 'ENOENT') throw error; });
          }
          assert.equal(await mongoValue(directory, `Number(${row}.expiresIfUnused)`), unusedDeadline);
          assert.equal((await get('/visitor')).status(), 403, 'fresh open must observe revocation');
          await setTokenFields('{revoked:false}');
          const native = await get('/visitor');
          assert.equal(native.status(), 200, 'authorized session opens with Meteor paused');
          assert.match(await native.text(), forSharing ? /^Anonymous User$/ : /^Alice.*\/id\/cap$/);
        }
      } finally {
        if (meteor) process.kill(meteor, 'SIGCONT');
      }
      const visitor = await get('/visitor');
      assert.equal(visitor.status(), 200, 'open authenticated API session: ' + await visitor.text());
      assert.match(await visitor.text(), forSharing ? /^Anonymous User$/ : /^Alice.*\/id\/cap$/);
      const tab = createHash('sha256').update('tab:' + issued.id).digest('hex').slice(0, 32);
      assert.equal(await (await get('/api-details')).text(), forSharing ? '' : '0/' + 0xffffc0000201 + '/' + tab);
      assert.equal(await (await get('/editing-permission')).text(), forSharing ? 'editor' : 'viewer');
      assert.equal(await mongoValue(directory,
        `Object.prototype.hasOwnProperty.call(${row}, "expiresIfUnused")`), false);
      const post = path => context.request.post(url + path, {headers});
      assert.ok((await post('/retain-session-context')).ok());
      assert.equal(await (await post('/check-retained-context')).text(), 'live');
      await issuer.evaluate(id => Meteor.callAsync('updateApiToken', id, {revoked:true}), issued.id);
      await expect.poll(async () => (await get('/visitor')).status()).toBe(403);
      assert.equal((await websocket(headers.Authorization)).status(), 403);
      await issuer.evaluate(id => Meteor.callAsync('updateApiToken', id, {revoked:false}), issued.id);
      assert.equal((await get('/visitor')).status(), 200);
      assert.equal(await (await post('/check-retained-context')).text(), 'revoked');
      if (meteor) {
        assert.ok((await post('/retain-session-context')).ok());
        const rust = await isolatedProcess(directory, 'rust');
        process.kill(rust, 'SIGSTOP');
        try {
          await setTokenFields('{revoked:true}');
          await setTokenFields('{revoked:false}');
        } finally {
          process.kill(rust, 'SIGCONT');
        }
        await expect.poll(async () => (await post('/check-retained-context')).text()).toBe('revoked');
      }
    }
  } finally {
    await issuer.close();
  }
}

async function verifyIssuedDiscovery(directory, legacy, page, grainId) {
  const path = '/client.status.json?$v=$next';
  const body = '{"client":"café"}';
  const result = await legacy.evaluate(async ({grainId, path, body}) => {
    return Meteor.callAsync('newApiToken', {accountId:Meteor.userId()}, grainId,
      'Discovery lifecycle', {allAccess:null}, {webkey:{forSharing:true, expiresIfUnusedDuration:60000}},
      {resources:{[path]:{type:'application/json', language:'fr', body}}, options:{dav:['1','calendar-access']}});
  }, {grainId,path,body});
  const hostId = createHash('sha256').update('x' + result.token).digest('hex').slice(0, 32);
  const url = mainOrigin.replace('local.sandstorm.io', 'api-' + hostId + '.local.sandstorm.io');
  const request = (method, path, headers) => page.request.fetch(url + path, {method, headers, timeout:5000});
  const check = async active => {
    const get = await request('GET', path);
    assert.equal(get.status(), active ? 200 : 401);
    const options = await request('OPTIONS', '/');
    assert.equal(options.status(), 200);
    assert.equal(options.headers().dav, active ? '1, calendar-access' : undefined);
    if (active) {
      assert.equal(await get.text(), body);
      assert.equal(get.headers()['content-type'], 'application/json');
      assert.equal(get.headers()['content-language'], 'fr');
      assert.equal(get.headers()['access-control-allow-origin'], '*');
    }
  };
  const keepalive = duration => request('POST', '/', {
    Authorization:'Bearer ' + result.token, 'X-Sandstorm-Token-Keepalive':duration,
  });
  const meteor = await isolatedProcess(directory);
  process.kill(meteor, 'SIGSTOP');
  try {
    const invalid = await keepalive('4294967296');
    assert.equal(invalid.status(), 400);
    assert.equal(invalid.headers()['access-control-allow-origin'], '*');
    assert.equal((await keepalive('300000')).status(), 200);
    const remaining = await mongoValue(directory,
      `db.apiTokens.findOne({_id:${JSON.stringify(result.id)}}).expiresIfUnused - Date.now()`);
    assert.ok(remaining > 240000 && remaining <= 300000);
  } finally {
    process.kill(meteor, 'SIGCONT');
  }
  await check(true);
  const head = await request('HEAD', path);
  assert.equal(head.status(), 200);
  assert.equal(Number(head.headers()['content-length']), Buffer.byteLength(body));
  assert.equal((await head.body()).length, 0);
  assert.equal((await request('GET','/client.status.json')).status(), 401);
  // The authenticated API handler can close the connection when token restoration fails.
  const authenticated = await request('GET', path, {Authorization:'Bearer invalid-test-credential'})
    .catch(error => { assert.match(error.message, /socket hang up/); return undefined; });
  if (authenticated) assert.ok(authenticated.status() >= 400);
  const recipient = await request('GET', '/visitor', {Authorization:'Bearer ' + result.token});
  assert.equal(recipient.status(), 200);
  assert.equal(await recipient.text(), 'Anonymous User');
  const toggle = revoked => legacy.evaluate(({id,revoked}) => Meteor.callAsync('updateApiToken', id, {revoked}),
    {id:result.id,revoked});
  await verifyOfferRenewal(page.context().browser(), url, result.token, () => toggle(true));
  assert.equal((await keepalive('300000')).status(), 403);
  await check(false);
  await toggle(false);
  await check(true);

  await page.getByRole('button',{name:'Share',exact:true}).click();
  const dialog = page.getByRole('dialog',{name:'Sharing'});
  await dialog.getByRole('tab',{name:'Who has access'}).click();
  await dialog.getByRole('row').filter({hasText:'Discovery lifecycle'}).getByRole('button',{name:'Revoke'}).click();
  await dialog.getByRole('button',{name:'Confirm revoke'}).click();
  await expect(dialog.getByText('Discovery lifecycle')).toHaveCount(0);
  await check(false);
  await dialog.getByRole('button',{name:'Done'}).click();
}

function discoveryUrl(token) {
  const hostId = createHash('sha256').update('x' + token).digest('hex').slice(0,32);
  return mainOrigin.replace('local.sandstorm.io', 'api-' + hostId + '.local.sandstorm.io') + '/';
}

async function verifyDiscoveryRestart(directory, context) {
  const token = 'restart-check';
  const url = discoveryUrl(token);
  const request = method => context.request.fetch(url, {method, timeout:5000});
  process.kill(await isolatedProcess(directory, 'rust'), 'SIGKILL');
  const [keepalive, ...discovery] = await Promise.all([context.request.post(url, {headers:{
    Authorization:'Bearer ' + token, 'X-Sandstorm-Token-Keepalive':'300000',
  }}), request('GET'), request('OPTIONS')]);
  assert.equal(keepalive.status(), 503);
  assert.equal(keepalive.headers()['access-control-allow-origin'], '*');
  for (const response of discovery) {
    assert.equal(response.status(), 503);
    assert.equal(await response.text(), 'Discovery temporarily unavailable.');
  }
  await expect.poll(async () => (await request('GET')).status(), {timeout:30000}).toBe(401);
}

async function verifySessionMail(directory, context, appOrigin, grainId) {
  const saved = await mongoValue(directory, 'db.settings.findOne({_id:"smtpConfig"})');
  const grain = `db.grains.findOne({_id:${JSON.stringify(grainId)}})`;
  const quota = () => mongoValue(directory, `db.users.findOne({_id:${grain}.userId}).dailySentMailCount ?? 0`);
  const before = await quota();
  const smtp = await smtpFixture({});
  try {
    await mongo(directory, `db.settings.replaceOne({_id:"smtpConfig"},{_id:"smtpConfig",value:{
      hostname:"127.0.0.1",port:${smtp.port},returnAddress:"sandstorm@example.test"}},{upsert:true})`);
    const rejected = await context.request.post(appOrigin + '/session-mail-recipient-limit');
    assert.match(await rejected.text(), /only allows you to send an e-mail to 20 recipients/);
    assert.equal(await quota(), before);
    const attachment = randomBytes(512 * 1024);
    const send = () => context.request.post(appOrigin + '/session-mail', {data:attachment});
    const started = performance.now();
    const sending = send();
    const probe = await context.request.get(appOrigin + '/editing-permission');
    const probeMs = Math.round(performance.now() - started);
    assert.ok(probe.ok());
    const delivered = await sending;
    console.log(`512 KiB grain mail took ${Math.round(performance.now() - started)} ms; concurrent grain request took ${probeMs} ms`);
    assert.ok(delivered.ok(), await delivered.text());
    assert.equal(await delivered.text(), '');
    assert.equal(smtp.messages.length, 1);
    const {raw, accepted} = smtp.messages[0];
    assert.ok(accepted);
    const publicId = await mongoValue(directory, `${grain}.publicId`);
    const sender = publicId + '@' + new URL(mainOrigin).hostname;
    assert.equal(raw.match(/^From: (.+)\r?$/mi)?.[1].trim(), sender);
    assert.match(raw, /^To: recipient@example\.test\r?$/mi);
    assert.match(raw, /^Content-Type: application\/octet-stream/mi);
    const encoded = raw.match(/Content-Transfer-Encoding: base64[^]*?\r\n\r\n([A-Za-z0-9+/=\r\n]+)\r\n--/i);
    assert.ok(encoded, 'Binary attachment has a base64 MIME part');
    assert.deepEqual(Buffer.from(encoded[1], 'base64'), attachment);
    assert.match(raw, /^Message-ID: <[^>]+>/mi);
    assert.equal(smtp.rejectedRecipients, 1, 'Remaining recipients receive the message');
    assert.equal(await quota(), before + 1);

    await mongo(directory, `db.users.updateOne({_id:${grain}.userId},[{$set:{
      dailySentMailCount:49,dailySentMailDay:{$dateTrunc:{date:"$$NOW",unit:"day"}}}}])`);
    const outcomes = await Promise.all([send(), send()].map(async response => (await response).text()));
    assert.equal(outcomes.filter(text => text === '').length, 1);
    assert.equal(outcomes.filter(text => text.includes('e-mail sending limit for today')).length, 1);
    assert.equal(await quota(), 50);
    assert.equal(smtp.connections, 1, 'Successful deliveries reuse the SMTP connection');

    // Even if Meteor misses midnight, the native sender starts a new UTC day.
    await mongo(directory, `db.users.updateOne({_id:${grain}.userId},{$set:{dailySentMailDay:new Date(0)}})`);
    smtp.reject = true;
    assert.match(await (await send()).text(), /Could not send the email/i);
    assert.equal(smtp.messages.at(-1).accepted, false);
    assert.equal(await quota(), 1);
    smtp.reject = false;
    smtp.disconnectAfterData = true;
    const uncertain = await send();
    assert.match(await uncertain.text(), /delivery could not be confirmed/i);
    assert.equal(smtp.messages.length, 4, 'A disconnected send must not be replayed');
    assert.equal(await quota(), 2);
  } finally {
    await smtp.close();
    if (saved) await mongo(directory, `db.settings.replaceOne({_id:"smtpConfig"},${JSON.stringify(saved)},{upsert:true})`);
    else await mongo(directory, 'db.settings.deleteOne({_id:"smtpConfig"})');
  }
}

// Alice owns the grain. Bob manages downstream shares while Meteor is paused.
async function recipientListOpen(directory, browser, grainId, alice) {
  const context = await browser.newContext({ignoreHTTPSErrors:true});
  const carol = await browser.newContext({ignoreHTTPSErrors:true});
  const grant = randomBytes(32).toString('hex');
  const identity = randomBytes(32).toString('hex');
  try {
    await context.request.get(origin + '/auth/options');
    const signIn = await context.request.post(origin + '/auth/native', {
      headers:{Origin:origin}, data:{operation:'dev',data:{name:'Bob'}},
    });
    assert.equal(signIn.status(), 200);
    const recipient = await mongoValue(directory, `db.users.findOne({"loginCredentials.id":
      db.users.findOne({"services.dev.name":"Bob Dev User"})._id})._id`);
    await mongo(directory, `const grain = db.grains.findOne({_id:${JSON.stringify(grainId)}});
      if (!grain.private || grain.userId === ${JSON.stringify(recipient)}) throw new Error('Expected private grain owned by another account');
      db.apiTokens.insertOne({_id:${JSON.stringify(grant)},grainId:grain._id,accountId:grain.userId,created:new Date(),
        petname:'Access for Bob',roleAssignment:{allAccess:null},owner:{user:{accountId:${JSON.stringify(recipient)},identityId:${JSON.stringify(identity)},
        title:'Recipient list test',denormalizedGrainMetadata:{appId:grain.appId,appTitle:{defaultText:'Test App'}}}}})`);
    const page = await context.newPage();
    const meteor = await isolatedProcess(directory);
    let sessionId, shareUrl, appOrigin;
    process.kill(meteor,'SIGSTOP');
    try {
      await page.goto(origin + '/grains');
      const recipientLink = page.getByRole('table').getByRole('link')
        .and(page.getByTitle('Recipient list test', {exact:true}));
      await expect(recipientLink.getByLabel('Unread activity')).toBeVisible();
      await recipientLink.click();
      const iframe = page.locator('.frame-stage iframe');
      await expect(iframe).toBeAttached();
      const init = new URL(await iframe.getAttribute('src'));
      sessionId = init.searchParams.get('sessionid');
      assert.match(sessionId, /^rr-/);
      appOrigin = init.origin;
      await expect(page.frameLocator('.frame-stage iframe').getByRole('heading',{name:'Test App'})).toBeVisible({timeout:30000});
      assert.equal(await (await context.request.get(appOrigin + '/editing-permission')).text(),'editor');
      const appText = async path => {
        const response = await context.request.get(appOrigin + path);
        assert.equal(response.status(), 200);
        return response.text();
      };
      const owner = await mongoValue(directory,`db.users.findOne({_id:db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId},{'profile.name':1,primaryEmail:1})`);
      const actor = JSON.stringify(recipient);
      const gid = JSON.stringify(grainId);
      const emptyThread = await context.request.post(appOrigin + '/empty-thread-event');
      assert.ok(emptyThread.ok(), await emptyThread.text());
      assert.equal(await mongoValue(directory, `db.activitySubscriptions.countDocuments({grainId:${gid},accountId:${actor}})`), 0);
      await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(grant)}},{$set:{"owner.user.seenAllActivity":true}});
        db.activitySubscriptions.insertOne({grainId:${gid},accountId:${actor},threadPath:"messages",mute:true})`);
      for (const response of await Promise.all([1,2].map(() => context.request.post(appOrigin + '/session-event')))) {
        assert.ok(response.ok(), await response.text());
      }
      const notice = await mongoValue(directory, `db.notifications.findOne({grainId:${gid},userId:${JSON.stringify(owner._id)},initiatingAccount:${actor},threadPath:"messages"})`);
      assert.equal(notice.count, 2);
      assert.equal(await mongoValue(directory, `db.desktopNotifications.countDocuments({notificationId:${JSON.stringify(notice._id)},"appActivity.user.accountId":${actor}})`), 2);
      assert.equal(await mongoValue(directory, `db.activitySubscriptions.countDocuments({grainId:${gid},accountId:${actor}})`), 2);
      assert.equal(await mongoValue(directory, `db.activitySubscriptions.countDocuments({grainId:${gid},accountId:${actor},threadPath:"messages",mute:true})`), 1);
      assert.equal(await mongoValue(directory, `db.apiTokens.findOne({_id:${JSON.stringify(grant)}}).owner.user.seenAllActivity`), true);
      assert.equal(await mongoValue(directory, `db.notifications.countDocuments({grainId:${gid},userId:${actor},initiatingAccount:${actor}})`), 0);
      const credential = randomBytes(32).toString('hex');
      const address = 'owner@example.test';
      try {
        await mongo(directory,`db.users.insertOne({_id:${JSON.stringify(credential)},type:'credential',services:{email:{email:${JSON.stringify(address)}}}});
          db.users.updateOne({_id:${JSON.stringify(owner._id)}},{$push:{nonloginCredentials:{id:${JSON.stringify(credential)}}},$set:{primaryEmail:${JSON.stringify(address)}}})`);
        assert.equal(await appText('/owner-address'),owner.profile.name + '\n' + address);
      } finally {
        const restorePrimary = owner.primaryEmail === undefined ? {$unset:{primaryEmail:1}} : {$set:{primaryEmail:owner.primaryEmail}};
        await mongo(directory,`db.users.updateOne({_id:${JSON.stringify(owner._id)}},${JSON.stringify({...restorePrimary,$pull:{nonloginCredentials:{id:credential}}})});
          db.users.deleteOne({_id:${JSON.stringify(credential)}})`);
      }
      const [visitorName,picture] = (await appText('/identity-profile')).split('\n');
      assert.match(visitorName,/Bob/);
      assert.equal(new URL(picture).searchParams.get('s'),'24');
      try {
        await mongo(directory,`db.users.updateOne({_id:${JSON.stringify(recipient)}},{$set:{'profile.name':'Updated Bob'}})`);
        assert.equal((await appText('/identity-profile')).split('\n')[0],'Updated Bob');
        const renamedEvent = await context.request.post(appOrigin + '/session-event');
        assert.ok(renamedEvent.ok(), await renamedEvent.text());
        assert.equal(await mongoValue(directory, `db.desktopNotifications.countDocuments({notificationId:${JSON.stringify(notice._id)},"appActivity.user.name":"Updated Bob"})`), 1);
      } finally {
        await mongo(directory,`db.users.updateOne({_id:${JSON.stringify(recipient)}},{$set:{'profile.name':${JSON.stringify(visitorName)}}})`);
      }
      const row = () => mongoValue(directory, `(() => {
        const r = db.sessions.findOne({_id:${JSON.stringify(sessionId)}},
          {userId:1,identityId:1,rustRecipientLogin:1,rustOwnerLogin:1,hashedToken:1,rustShellLeaseExpires:1});
        return r && {...r, expires:Number(r.rustShellLeaseExpires)};
      })()`);
      const initial = await row();
      assert.equal(initial.userId, recipient);
      assert.equal(initial.identityId, identity);
      assert.match(initial.rustRecipientLogin, /^[0-9a-f]{64}$/);
      assert.equal(initial.rustOwnerLogin, undefined);
      assert.equal(initial.hashedToken, undefined);
      await expect.poll(async () => (await row())?.expires, {timeout:20000})
        .toBeGreaterThan(initial.expires);
      await page.getByRole('button',{name:'Share',exact:true}).click();
      const dialog = page.getByRole('dialog',{name:'Sharing'});
      const create = async label => {
        await dialog.getByRole('tab',{name:'Create link'}).click();
        await dialog.getByLabel('Link label').fill(label);
        await dialog.getByRole('button',{name:'Create link'}).click();
        return dialog.getByLabel('New sharing link',{exact:true}).inputValue();
      };
      const disposable = await create('Temporary link');
      await dialog.getByRole('tab',{name:'Who has access'}).click();
      const temporary = dialog.getByRole('row').filter({hasText:'Temporary link'});
      await temporary.getByRole('button',{name:'Revoke'}).click();
      await dialog.getByRole('button',{name:'Confirm revoke'}).click();
      await expect(temporary).toHaveCount(0);
      shareUrl = await create('For Carol');
      assert.notEqual(shareUrl, disposable);
      await dialog.getByRole('tab',{name:'Who has access'}).click();
      await expect(dialog.getByText('Access for Bob')).toHaveCount(0);
      await dialog.getByRole('row').filter({hasText:'For Carol'}).getByRole('button',{name:'Edit'}).click();
      await dialog.getByLabel('Edit label').fill('Carol’s link');
      await dialog.getByLabel('Edit permissions').selectOption('all');
      await dialog.getByRole('button',{name:'Save changes'}).click();
      await expect(dialog.getByRole('row').filter({hasText:'Carol’s link'})).toContainText('All permissions from sharer');
      await dialog.getByRole('button',{name:'Done'}).click();
      await verifyClaimedNotificationHandle(directory, context, appOrigin, grainId, recipient);
      await verifyDirectNotificationHandles(directory, context, appOrigin, grainId, sessionId, recipient);
      await verifyApiHostDiscovery(directory, context);
      await verifySessionMail(directory, context, appOrigin, grainId);
    } finally {
      process.kill(meteor,'SIGCONT');
    }
    await expect(page.frameLocator('.frame-stage iframe').getByRole('heading',{name:'Test App'})).toBeVisible({timeout:30000});
    // Bob's threaded native bell and his unthreaded Meteor bell must stay independent.
    const legacy = await context.newPage();
    try {
      await legacy.goto(mainOrigin);
      await legacy.waitForFunction(() => typeof window.loginDevAccountFast === 'function');
      await legacy.evaluate(() => window.loginDevAccountFast('Bob Dev User', false));
      await legacy.waitForFunction(id => Meteor.userId() === id, recipient);
      await verifyIssuedDiscovery(directory, legacy, page, grainId);
      await legacy.goto(mainOrigin + '/grain/' + grainId);
      const frame = legacy.frameLocator('iframe.grain-frame');
      await expect(frame.getByRole('heading',{name:'Test App'})).toBeVisible();
      const response = await frame.locator('body').evaluate(async () => (await doPost('/unthreaded-event', '')).status);
      assert.ok(response >= 200 && response < 300);
      const native = await context.request.post(appOrigin + '/unthreaded-event');
      assert.ok(native.ok(), await native.text());
      const counts = await mongoValue(directory, `db.notifications.find({grainId:${JSON.stringify(grainId)},
        initiatingAccount:${JSON.stringify(recipient)},eventType:0,path:"messages/1"}).sort({threadPath:1}).toArray().map(n=>[n.threadPath || null,n.count])`);
      assert.deepEqual(counts, [[null,2],['messages',3]]);
    } finally {
      await legacy.close();
    }
    // getIdentityId unwraps a persistent identity through the platform core.
    const persisted = await context.request.get(appOrigin + '/identity-id');
    assert.equal(persisted.status(),200,persisted.ok() ? '' : await persisted.text());
    assert.equal((await persisted.body()).toString('hex'),identity);
    await carol.request.get(origin + '/auth/options');
    const login = await carol.request.post(origin + '/auth/native',{
      headers:{Origin:origin}, data:{operation:'dev',data:{name:'Carol'}},
    });
    assert.equal(login.status(),200);
    const viewer = await carol.newPage();
    const openAsCarol = async (firstVisit) => {
      await viewer.goto(shareUrl);
      if (firstVisit) await viewer.getByRole('button',{name:/Open as Carol/}).click();
      await expect(viewer).toHaveURL(origin + '/grain/' + grainId);
      await expect(viewer.frameLocator('.frame-stage iframe').getByRole('heading',{name:'Test App'})).toBeVisible({timeout:30000});
      const frame = viewer.frames().find(f => f.url().startsWith('https://ui-'));
      return frame.evaluate(async () => (await doGet('/editing-permission')).responseText);
    };
    assert.equal(await openAsCarol(true),'editor');
    await alice.goto(origin + '/grain/' + grainId);
    await alice.getByRole('button',{name:'Who has access',exact:true}).click();
    const access = alice.getByRole('dialog',{name:'Sharing'});
    const upstream = access.getByRole('row').filter({hasText:'Access for Bob'});
    // Exercise the already-open native app cookie, independently of shell lease renewal.
    const bobPermission = async () => {
      const response = await context.request.get(appOrigin + '/editing-permission');
      return response.ok() ? response.text() : 'denied';
    };
    process.kill(meteor,'SIGSTOP');
    try {
      await upstream.getByRole('button',{name:'Edit'}).click();
      await access.getByLabel('Edit permissions').selectOption('none');
      await access.getByRole('button',{name:'Save changes'}).click();
      await expect(upstream.getByText('App default',{exact:true})).toBeVisible();
      await expect.poll(bobPermission,{timeout:15000}).toBe('viewer');
    } finally { process.kill(meteor,'SIGCONT'); }
    await viewer.goto('about:blank');
    assert.equal(await openAsCarol(false),'viewer');
    process.kill(meteor,'SIGSTOP');
    try {
      await upstream.getByRole('button',{name:'Revoke'}).click();
      await access.getByRole('button',{name:'Confirm revoke'}).click();
      await expect(upstream).toHaveCount(0);
      await expect.poll(bobPermission,{timeout:15000}).toBe('denied');
    } finally { process.kill(meteor,'SIGCONT'); }
    await access.getByRole('button',{name:'Done'}).click();
    await viewer.reload();
    await expect(viewer.getByRole('alert')).toContainText('This grain is no longer in your list.');
    await expect.poll(() => mongoValue(directory, `db.sessions.countDocuments({_id:${JSON.stringify(sessionId)}})`), {timeout:20000}).toBe(0);
  } finally {
    await carol.close();
    await context.close();
    await mongo(directory, `db.apiTokens.deleteOne({_id:${JSON.stringify(grant)}})`);
  }
}

// Exercise referral credit in the billing-enabled installation, using an anonymous
// browser and a child share of the test grain. The default flow covers sharing UI.
async function verifyGuestReferral(directory, browser, grainId) {
  const secret = randomBytes(32).toString('base64url');
  const child = createHash('sha256').update(secret).digest('base64');
  const parent = randomBytes(32).toString('base64');
  const owner = await mongoValue(directory, `db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId`);
  const referrer = 'guest-referral-fixture';
  const grant = {grainId, accountId:owner, forSharing:true, roleAssignment:{allAccess:null}};
  await mongo(directory, `
    db.users.insertOne({_id:${JSON.stringify(referrer)}});
    db.users.updateOne({_id:${JSON.stringify(owner)}},{$set:{referredBy:${JSON.stringify(referrer)}}});
    db.settings.updateOne({_id:'quotaEnabled'},{$set:{value:true}},{upsert:true});
    db.apiTokens.insertMany(${JSON.stringify([{...grant,_id:parent},{...grant,_id:child,parentToken:parent}])});
  `);
  const guest = await browser.newContext({ignoreHTTPSErrors:true});
  const meteor = await isolatedProcess(directory);
  process.kill(meteor, 'SIGSTOP');
  try {
    const page = await guest.newPage();
    await page.goto(origin + '/shared/' + secret);
    await expect(page.frameLocator('.frame-stage iframe').getByRole('heading', {name:'Test App'})).toBeVisible();
    assert.deepEqual(await mongoValue(directory, `db.users.findOne({_id:${JSON.stringify(referrer)}}).referredAccountIds`), [owner]);
    assert.equal(await mongoValue(directory, `db.users.findOne({_id:${JSON.stringify(owner)}}).referredByComplete`), referrer);
  } finally {
    process.kill(meteor, 'SIGCONT');
    await guest.close();
  }
}

async function verifyClosedOwnerSession(directory, page, init, closeTab) {
  const replay = await page.context().newPage();
  try {
    // Use Chromium for both requests so they share the wildcard DNS mapping
    // and trust configuration used for the iframe.
    const live = await replay.goto(init.origin + '/', {timeout:10000});
    assert.equal(live?.status(), 200);
    await closeTab();
    await expect.poll(() => mongoValue(directory, `db.sessions.countDocuments({_id:${JSON.stringify(init.searchParams.get('sessionid'))}})`)).toBe(0);
    // Use XMLHttpRequest because the test app defines its own window.fetch.
    const status = await replay.evaluate(() => new Promise((resolve, reject) => {
      const req = new XMLHttpRequest();
      req.open('GET', '/');
      req.setRequestHeader('Cache-Control', 'no-cache');
      req.timeout = 10000;
      req.onload = () => resolve(req.status);
      req.onerror = req.ontimeout = () => reject(new Error('No HTTP response to closed-session request'));
      req.send();
    }));
    assert.ok(status >= 400, 'Closed grain still served the app');
  } finally {
    await replay.close();
  }
}

// Open a fresh browser lease only after the old supervisor has exited. The
// init redirect alone succeeds even when no process can serve the grain.
async function coldOwnerOpen(directory, page, grainId) {
  await page.goto(origin + '/grain/' + grainId);
  const iframe = page.locator('.frame-stage iframe');
  await expect(page.frameLocator('.frame-stage iframe').getByRole('heading', {name:'Test App'})).toBeVisible({timeout:30000});
  // Check the durable result of scheduling from a warm grain.
  await page.frameLocator('.frame-stage iframe').locator('#do-schedule-oneshot').click();
  await expect.poll(() => mongoValue(directory,
    `db.scheduledJobs.countDocuments({grainId:${JSON.stringify(grainId)}, "name.defaultText":"oneshot"})`)).toBe(1);
  const title = await iframe.getAttribute('title');
  const close = page.getByRole('button', {name:'Close ' + title, exact:true});
  const closeTab = async () => {
    await page.locator('li').filter({has:close}).hover();
    await close.click();
    await expect(iframe).toHaveCount(0);
  };
  await closeTab();
  await page.goto(origin + '/grains');
  await serveProbe(page, './grain-management-probe.ts', 'grain-management-probe.js');
  const previous = await isolatedProcess(directory, 'grain', grainId);
  await page.evaluate(async id => (await import('/grain-management-probe.js')).restart(id), grainId);
  await expect.poll(() => stat(`/proc/${previous}`).then(() => true, error => {
    if (error.code === 'ENOENT') return false;
    throw error;
  })).toBe(false);

  let meteor = await isolatedProcess(directory);
  let shareUrl;
  const editedLabel = 'Renamed access check';
  process.kill(meteor, 'SIGSTOP');
  try {
    await page.locator(`.grain-name[href="/grain/${grainId}"]`).click();
    await expect(iframe).toBeAttached({timeout:30000});
    const init = new URL(await iframe.getAttribute('src'));
    assert.match(init.hostname, /^ui-[0-9a-f]{32}\.local\.sandstorm\.io$/);
    assert.equal(init.pathname, '/_sandstorm-init');
    await expect(page.frameLocator('.frame-stage iframe').getByRole('heading', {name:'Test App'})).toBeVisible();
    await expect.poll(() => mongoValue(directory, `db.sessions.findOne({_id:${JSON.stringify(init.searchParams.get('sessionid'))}})?.hasLoaded === true`)).toBe(true);
    await expect(iframe).toHaveAttribute('aria-busy', 'false');
    const frame = page.frames().find(frame => frame.url().startsWith(init.origin + '/'));
    assert.ok(frame);
    assert.equal(await frame.evaluate(async () => (await doGet('/')).status), 200);
    if (process.env.RUST_RECOVERY_CASE === 'cold-owner-open') {
      await verifyClosedOwnerSession(directory, page, init, closeTab);
      return;
    }

    const staticHost = mainOrigin.replace('local.sandstorm.io', 'static.local.sandstorm.io');
    const asset = staticHost + '/native-public-asset';
    await mongo(directory, "db.staticAssets.insertOne({_id:'native-public-asset',refcount:1,mimeType:'text/plain',content:BinData(0,'dGVzdA==')})");
    try {
      const response = await page.request.get(asset,{timeout:5000});
      assert.equal(response.status(),200);
      assert.equal(await response.text(),'test');
      assert.equal(response.headers()['access-control-allow-origin'],'*');
      assert.match(response.headers()['content-security-policy'],/sandbox/);
      assert.equal(response.headers()['x-content-type-options'],'nosniff');
      const head = await page.request.head(asset);
      assert.equal(head.headers()['content-length'],'4');
      assert.equal((await head.body()).length,0);
      assert.equal((await page.request.get(asset,{headers:{'If-None-Match':response.headers().etag}})).status(),304);
      assert.equal((await page.request.get(staticHost+'/auth/options')).status(),404);
      const icon = await page.request.get(staticHost+'/identicon/0123456789abcdef0123456789abcdef?s=24');
      assert.equal(icon.headers()['content-type'],'image/svg+xml');
      assert.match(await icon.text(),/viewBox="0 0 24 24"/);
      const preflight = await page.request.fetch(asset, {method:'OPTIONS',headers:{'Access-Control-Request-Headers':'content-type'}});
      assert.equal(preflight.status(),204);
      assert.equal(preflight.headers()['access-control-allow-headers'],'content-type');
      const token = randomBytes(20).toString('hex');
      const target = 'asset-upload-' + token;
      await mongo(directory,`db.users.insertOne({_id:${JSON.stringify(target)},profile:{}});db.assetUploadTokens.insertOne({_id:${JSON.stringify(token)},purpose:{profilePicture:{userId:${JSON.stringify(target)}}},expires:new Date(Date.now()+60000)})`);
      const bytes = Buffer.concat([Buffer.from([255,216,255]),Buffer.from(token)]);
      const send = () => page.request.post(staticHost + '/' + token, {data:bytes});
      const uploads = await Promise.all([send(),send()]);
      assert.deepEqual(uploads.map(r=>r.status()).sort(),[204,404]);
      const picture = await mongoValue(directory,`db.users.findOne({_id:${JSON.stringify(target)}}).profile.picture`);
      assert.deepEqual(await (await page.request.get(staticHost + '/' + picture)).body(),bytes);
      await mongo(directory,`db.assetUploadTokens.insertOne({_id:${JSON.stringify(token)},purpose:{loginLogo:{}},expires:new Date(1)})`);
      assert.equal((await send()).status(),404);
      await mongo(directory,`db.assetUploadTokens.insertOne({_id:${JSON.stringify(token)},purpose:{loginLogo:{}},expires:new Date(Date.now()+60000)})`);
      assert.equal((await page.request.post(staticHost + '/' + token, {data:'invalid'})).status(),400);
      assert.equal((await send()).status(),404);
      await mongo(directory,`db.users.deleteOne({_id:${JSON.stringify(target)}});db.staticAssets.deleteOne({_id:${JSON.stringify(picture)}})`);
    } finally {
      await mongo(directory,"db.staticAssets.deleteOne({_id:'native-public-asset'})");
    }
    await frame.evaluate(() => postScheduledJob({shouldCancel:true, refStr:'native-schedule'}));
    const scheduled = await mongoValue(directory,
      `db.scheduledJobs.findOneAndUpdate({grainId:${JSON.stringify(grainId)}, "name.defaultText":"native-schedule"},
        {$set:{rustClaimableAt:new Date(Date.now()+86400000)}},{projection:{_id:1}})`);
    assert.ok(scheduled._id);

    // Move a second callback onto a suspended scheduling grain but keep its provider active.
    await frame.evaluate(() => postScheduledJob({shouldCancel:true, refStr:'suspended-scheduler-probe'}));
    const suspended = JSON.stringify(grainId + '-suspended-scheduler');
    await mongo(directory, `db.grains.insertOne({_id:${suspended},suspended:true});
      db.scheduledJobs.updateOne({grainId:${JSON.stringify(grainId)},"name.defaultText":"suspended-scheduler-probe"},
        {$set:{grainId:${suspended},rustClaimableAt:new Date(0)}})`);
    await expect.poll(() => mongoValue(directory,
      `db.scheduledJobs.countDocuments({grainId:${suspended},rustJobStopped:true,callback:{$exists:false}})`),
      {timeout:45000}).toBe(1);
    assert.doesNotMatch(await readFile(join(directory,'var/sandstorm/grains',grainId,'log'),'utf8'),
      /Running job suspended-scheduler-probe/);
    const saves = async () => {
      const response = await page.request.post(init.origin + '/scheduled-callback-saves');
      assert.ok(response.ok());
      return Number(await response.text());
    };
    const beforeRejection = await saves();
    assert.ok(beforeRejection > 0);
    const grainFilter = JSON.stringify(grainId);
    await mongo(directory, `db.scheduledJobs.insertMany(Array.from({length:51}, () => ({
      grainId:${grainFilter}, quotaFixture:true
    })))`);
    try {
      const rejected = await page.request.post(init.origin + '/schedule', {headers:{
        'x-sandstorm-app-test-schedule-oneshot':'false',
        'x-sandstorm-app-test-schedule-period':'hourly',
        'x-sandstorm-app-test-schedule-should-cancel':'true',
        'x-sandstorm-app-test-schedule-refstr':'over-quota',
      }});
      assert.ok(!rejected.ok());
      assert.equal(await saves(), beforeRejection);
    } finally {
      await mongo(directory, `db.scheduledJobs.deleteMany({grainId:${grainFilter},quotaFixture:true})`);
    }

    // Change allocated disk blocks under the running supervisor while Meteor is paused.
    const readSize = () => mongoValue(directory, `Number(db.grains.findOne({_id:${JSON.stringify(grainId)}}).size)`);
    const before = await readSize();
    const probe = join(directory,'var/sandstorm/grains',grainId,'sandbox','size-probe');
    await writeFile(probe, randomBytes(256 * 1024), {flag:'wx'});
    let grown;
    try {
      await expect.poll(readSize).toBeGreaterThan(before + 128 * 1024);
      grown = await readSize();
    } finally {
      await unlink(probe);
    }
    await expect.poll(readSize).toBeLessThan(grown - 128 * 1024);
    const activity = path => page.request.post(init.origin + '/' + path);
    const grain = JSON.stringify(grainId);
    const owner = JSON.stringify(await mongoValue(directory, `db.grains.findOne({_id:${grain}}).userId`));
    const group = `{userId:${owner},grainId:${grain},eventType:0,path:"messages/1",threadPath:"messages"}`;
    await mongo(directory, `db.grains.updateOne({_id:${grain}},{$set:{ownerSeenAllActivity:true}});
      db.activitySubscriptions.insertOne({grainId:${grain},accountId:"former-subscriber",threadPath:"messages"});`);
    // A visible grain acknowledges activity. Keep its session open in the
    // background while checking the unread marker, then return to the grain.
    await page.getByRole('link', {name:'Grains', exact:true}).click();
    await expect(iframe).toBeHidden();
    const posts = await Promise.all([activity('background-event'),activity('background-event')]);
    for (const post of posts) assert.ok(post.ok(), await post.text());
    assert.equal(await mongoValue(directory, `db.notifications.countDocuments(${group})`),1);
    const notice = await mongoValue(directory, `db.notifications.findOne(${group})`);
    assert.equal(notice.count,2);
    assert.equal(notice.text.defaultText,'posted a message');
    assert.equal(notice.initiatingAccount,undefined);
    assert.equal(notice.initiatorAnonymous,undefined);
    assert.equal(await mongoValue(directory, `db.desktopNotifications.countDocuments({notificationId:${JSON.stringify(notice._id)},"appActivity.body.defaultText":"Message body"})`),2);
    assert.equal(await mongoValue(directory, `db.notifications.countDocuments({grainId:${grain},userId:"former-subscriber"})`),0);
    assert.equal(await mongoValue(directory, `db.grains.countDocuments({_id:${grain},ownerSeenAllActivity:{$exists:true}})`),0);
    await page.locator('.grain-name').filter({hasText:title}).click();
    await expect(iframe).toBeVisible();
    await expect.poll(() => mongoValue(directory,
      `db.grains.countDocuments({_id:${grain},ownerSeenAllActivity:true})`)).toBe(1);
    const mention = await activity('background-mention');
    assert.ok(mention.ok(),await mention.text());
    assert.equal(await mongoValue(directory, `db.notifications.countDocuments({grainId:${grain},userId:${owner},eventType:1,count:1})`),1);
    assert.equal(await mongoValue(directory, `db.grains.countDocuments({_id:${grain},ownerSeenAllActivity:true})`),1);
    await mongo(directory, `db.activitySubscriptions.insertOne({grainId:${grain},accountId:${owner},threadPath:"messages",mute:true})`);
    assert.ok((await activity('background-mention')).ok());
    assert.equal(await mongoValue(directory, `db.notifications.countDocuments({grainId:${grain},userId:${owner},eventType:1,count:1})`),1);
    assert.ok(!(await activity('unknown-event')).ok());
    assert.ok((await activity('obsolete-event')).ok());
    assert.equal(await (await activity('activity-proof-saves')).text(), '0');
    await mongo(directory, `db.activitySubscriptions.deleteMany({grainId:${grain},threadPath:"messages"})`);
    const publicUrls = await frame.evaluate(() => Promise.all(Array.from({length:4},async () => (await doGet('/publicId')).responseText)));
    assert.equal(new Set(publicUrls).size,1);
    const publicId = await mongoValue(directory,`db.grains.findOne({_id:${JSON.stringify(grainId)}}).publicId`);
    assert.match(publicId,/^[a-z0-9]{20}$/);
    assert.equal(publicUrls[0],mainOrigin.replace('local.sandstorm.io',publicId + '.local.sandstorm.io'));
    const published = await page.request.get(publicUrls[0] + '/');
    assert.equal(published.status(), 200);
    assert.match(await published.text(), /Success/);
    assert.equal((await page.request.get(publicUrls[0] + '/missing-public-file')).status(), 404);
    await checkPublishedFiles(page.request, publicUrls[0], join(directory,'var/sandstorm/grains',grainId,'sandbox/www'),
      () => mongo(directory, `db.grains.updateOne({_id:${grain},publicId:${JSON.stringify(publicId)}},{$unset:{publicId:1}})`),
      () => mongo(directory, `db.grains.updateOne({_id:${grain},publicId:{$exists:false}},{$set:{publicId:${JSON.stringify(publicId)}}})`));
    const unregistered = await page.request.get(mainOrigin, {
      headers: {Host:'unregistered.invalid'}, timeout:10000,
    });
    assert.equal(unregistered.status(), 404);
    assert.match(await unregistered.text(), /Sandstorm doesn't recognize this host name/);
    await page.getByRole('button', {name:'Share', exact:true}).click();
    const sharing = page.getByRole('dialog', {name:'Sharing'});
    const linkLabel = 'Cold-open access check';
    await sharing.getByLabel('Link label').fill(linkLabel);
    await sharing.getByRole('button', {name:'Create link'}).click();
    const newLink = sharing.getByLabel('New sharing link');
    await expect(newLink).toBeVisible();
    shareUrl = await newLink.inputValue();
    const childKey = randomBytes(32).toString('base64url');
    const digest = value => createHash('sha256').update(value).digest('base64');
    const parentId = digest(new URL(shareUrl).pathname.split('/')[2]);
    const dependency = parentId + '-dependency';
    await mongo(directory, `const parent = db.apiTokens.findOne({_id:${JSON.stringify(parentId)}});
      const offered = parent._id + '-offered-view';
      db.apiTokens.insertOne({_id:offered,grainId:parent.grainId,parentToken:parent._id,
        owner:{clientPowerboxOffer:{sessionId:'offer-session'}},roleAssignment:{allAccess:null}});
      const saved = parent._id + '-saved-view';
      db.apiTokens.insertOne({_id:saved,grainId:parent.grainId,parentToken:offered,
        owner:{grain:{grainId:parent.grainId}},roleAssignment:{allAccess:null}});
      db.apiTokens.insertOne({_id:parent._id+'-recipient',grainId:parent.grainId,parentToken:parent._id,
        owner:{user:{accountId:'recovery-recipient',title:'Shared test app'}},roleAssignment:{none:null},
        expires:new Date(Date.now()+600000),requirements:[{userIsAdmin:parent.accountId},{tokenValid:${JSON.stringify(dependency)}},{permissionsHeld:{grainId:parent.grainId,accountId:parent.accountId}}]});
      db.apiTokens.insertOne({grainId:parent.grainId,accountId:parent.accountId,roleAssignment:{allAccess:null}, _id:${JSON.stringify(digest(childKey))}, parentToken:saved, requirements:[{permissionsHeld:{grainId:parent.grainId,accountId:'recovery-recipient'}},{permissionsHeld:{grainId:parent.grainId,tokenId:saved}},{permissionsHeld:{grainId:parent.grainId,accountId:parent.accountId}},{userIsAdmin:parent.accountId},{tokenValid:${JSON.stringify(dependency)}}], petname:'Derived sharing link'});`);
    const derivedUrl = new URL('/shared/' + childKey, shareUrl).href;
    const preview = await page.context().newPage();
    try {
      await preview.goto(shareUrl);
      await expect(preview).toHaveURL(origin + '/grain/' + grainId);
      await expect(preview.frameLocator('.frame-stage iframe').getByRole('heading',{name:'Test App'})).toBeVisible();
      await serveProbe(preview, './shared-probe.ts', 'shared-probe.js');
      assert.ok(await preview.evaluate(async () => (await import('/shared-probe.js')).probe()));
      assert.ok(await preview.evaluate(async key => (await import('/shared-probe.js')).checkResults(key),
        new URL(shareUrl).pathname.split('/')[2]));
      for (const kind of ['reply', 'flood']) {
        assert.equal(await preview.evaluate(async kind => (await import('/shared-probe.js')).attack(kind), kind), kind === 'reply');
      }
      assert.equal((await preview.request.get(origin + '/healthz')).status(), 200);
      await preview.goto(derivedUrl);
      await expect(preview.locator('.shared-message [role=alert]')).toBeVisible();
      await mongo(directory, `const parent = db.apiTokens.findOne({_id:${JSON.stringify(parentId)}});
        db.apiTokens.insertOne({_id:${JSON.stringify(dependency)},grainId:parent.grainId,
          owner:{grain:{grainId:parent.grainId}},objectId:{wakeLockNotification:1}})`);
      const firstUse = {_id:digest(childKey)};
      await mongo(directory, `db.apiTokens.updateOne(${JSON.stringify(firstUse)},{$set:{expiresIfUnused:new Date(Date.now()+60000)}})`);
      await preview.reload();
      await expect(preview.getByRole('button', {name:/Open as Alice/})).toBeVisible();
      assert.equal(await mongoValue(directory,`db.apiTokens.findOne(${JSON.stringify(firstUse)}).expiresIfUnused instanceof Date`),true);
      await preview.getByRole('button', {name:/Open as Alice/}).click();
      const revealed = preview.locator('.shared-view:not([hidden]) iframe');
      await expect(revealed).toBeAttached();
      const revealedId = new URL(await revealed.getAttribute('src')).searchParams.get('sessionid');
      const restricted = await mongoValue(directory, `(() => {
        const grain = db.grains.findOne({_id:${JSON.stringify(grainId)}});
        const session = db.sessions.findOne({_id:${JSON.stringify(revealedId)}});
        return session?.hashedToken === ${JSON.stringify(digest(childKey))} && session?.userId === grain.userId &&
          session.identityId === grain.identityId && typeof session.rustSharedLogin === 'string';
      })()`);
      assert.equal(restricted, true);
      assert.match(revealedId, /^rs-/);
      const revealedOrigin = new URL(await revealed.getAttribute('src')).origin;
      await expect(preview.frameLocator('.shared-view:not([hidden]) iframe').getByRole('heading',{name:'Test App'})).toBeVisible();
      assert.equal(await mongoValue(directory,`db.apiTokens.findOne(${JSON.stringify(firstUse)}).expiresIfUnused == null`),true);
      assert.match(await (await preview.request.get(revealedOrigin + '/visitor')).text(), /^Alice.*\/id\/cap$/);
      assert.equal(await (await preview.request.get(revealedOrigin + '/editing-permission')).text(),'viewer');
      const reshareKey = randomBytes(32).toString('base64url');
      const reshareId = digest(reshareKey);
      await mongo(directory, `db.apiTokens.insertOne({_id:${JSON.stringify(reshareId + '-grant')},grainId:${JSON.stringify(grainId)},
        accountId:'recovery-recipient',owner:{user:{accountId:'recovery-second-recipient',title:'Second recipient title'}},roleAssignment:{none:null}});
        db.apiTokens.insertOne({_id:${JSON.stringify(reshareId)},grainId:${JSON.stringify(grainId)},
        accountId:'recovery-second-recipient',forSharing:false,owner:{webkey:null},roleAssignment:{none:null}})`);
      try {
        await preview.goto(new URL('/shared/' + reshareKey, shareUrl).href);
        await preview.getByRole('button', {name:/Open as Alice/}).click();
        const getSession = async () => {
          const iframe = preview.locator('.shared-view:not([hidden]) iframe');
          await expect(iframe).toBeAttached();
          const id = new URL(await iframe.getAttribute('src')).searchParams.get('sessionid');
          return mongoValue(directory, `db.sessions.findOne({_id:${JSON.stringify(id)}},{hashedToken:1,sharersTitle:1,userId:1,rustNativeExpiresAt:1})`);
        };
        const identified = await getSession();
        assert.equal(identified.hashedToken, reshareId);
        assert.equal(identified.sharersTitle, 'Second recipient title');
        assert.equal(identified.userId, await mongoValue(directory, `db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId`));
        assert.ok(identified.rustNativeExpiresAt);
        await preview.goto(derivedUrl);
        await preview.goto(new URL('/shared/' + reshareKey, shareUrl).href);
        await preview.getByRole('button', {name:'Open anonymously'}).click();
        const anonymous = await getSession();
        assert.equal(anonymous.hashedToken, reshareId);
        assert.equal(anonymous.userId, undefined);
        assert.ok(anonymous.rustNativeExpiresAt);
        const guestFrame = preview.locator('.shared-view:not([hidden]) iframe');
        await expect(preview.frameLocator('.shared-view:not([hidden]) iframe').getByRole('heading',{name:'Test App'})).toBeVisible();
        const guestOrigin = new URL(await guestFrame.getAttribute('src')).origin;
        const guestEvent = await preview.request.post(guestOrigin + '/session-event');
        assert.ok(guestEvent.ok(), await guestEvent.text());
        const guestNotice = await mongoValue(directory, `db.notifications.findOne({grainId:${grain},userId:${owner},initiatorAnonymous:true})`);
        assert.equal(guestNotice.initiatingAccount, undefined);
        assert.equal(guestNotice.count, 1);
        assert.deepEqual(await mongoValue(directory, `db.desktopNotifications.findOne({notificationId:${JSON.stringify(guestNotice._id)}}).appActivity.user`), {anonymous:true});
      } finally {
        await mongo(directory, `db.apiTokens.deleteMany({_id:{$in:${JSON.stringify([reshareId,reshareId + '-grant'])}}})`);
      }
      shareUrl = derivedUrl;
    } finally {
      await preview.close();
    }
    await sharing.getByRole('button', {name:'Done'}).click();
    await page.getByRole('button', {name:'Who has access', exact:true}).click();
    const grants = sharing.getByRole('table', {name:'Current access'});
    await expect(grants.getByText(linkLabel, {exact:true})).toBeVisible();
    await sharing.getByRole('button', {name:'Refresh sharing'}).click();
    await expect(sharing.getByRole('button', {name:'Refresh sharing'})).toBeEnabled();
    await expect(grants.getByText(linkLabel, {exact:true})).toBeVisible();
    await grants.getByRole('row').filter({hasText:linkLabel}).getByRole('button', {name:'Edit'}).click();
    await sharing.getByLabel('Edit label').fill(editedLabel);
    await sharing.getByLabel('Edit permissions').selectOption('all');
    await sharing.getByRole('button', {name:'Save changes'}).click();
    await expect(grants.getByRole('row').filter({hasText:editedLabel})).toContainText('All permissions from sharer');
    await sharing.getByRole('button', {name:'Done'}).click();
    await verifyClosedOwnerSession(directory, page, init, closeTab);
    // Recreate a pre-Rust queue row and cold-start the worker with Meteor still paused.
    await mongo(directory, `db.scheduledJobs.updateOne({_id:${JSON.stringify(scheduled._id)}},
      {$unset:{rustClaimableAt:1},$set:{nextPeriodStart:new Date(0)}})`);
    process.kill(await isolatedProcess(directory,'rust'),'SIGKILL');
    await expect.poll(() => mongoValue(directory,
      `db.scheduledJobs.countDocuments({_id:${JSON.stringify(scheduled._id)}})`), {timeout:45000}).toBe(0);
    assert.match(await readFile(join(directory,'var/sandstorm/grains',grainId,'log'),'utf8'), /Running job native-schedule/);
    // The worker can finish before the gateway reconnects to the new Rust
    // app router. Wait for it to reject a missing token before opening a grain.
    await expect.poll(async () => (await page.request.get(discoveryUrl('restart-check'))).status(),
      {timeout:30000}).toBe(401);
  } finally {
    process.kill(meteor, 'SIGCONT');
  }
  const guest = await page.context().browser().newContext({ignoreHTTPSErrors:true});
  try {
    const viewer = await guest.newPage();
    // Exercise the derived link with the parent role changed since identity reveal.
    const organization = await mongoValue(directory, "db.settings.findOne({_id:'organizationSettings'})");
    try {
      await mongo(directory, "db.settings.updateOne({_id:'organizationSettings'},{$set:{'value.disallowGuests':true}},{upsert:true})");
      await viewer.goto(shareUrl);
      await expect(viewer.getByText('This server requires you to sign in before viewing shared grains.')).toBeVisible();
      await expect(viewer.locator('iframe')).toHaveCount(0);
      await viewer.goto('about:blank');
    } finally {
      await mongo(directory, organization
        ? `db.settings.replaceOne({_id:'organizationSettings'},${JSON.stringify(organization)})`
        : "db.settings.deleteOne({_id:'organizationSettings'})");
    }
    const previousQuota = await mongoValue(directory, "db.settings.findOne({_id:'quotaEnabled'})");
    await mongo(directory, "db.settings.updateOne({_id:'quotaEnabled'},{$set:{value:true}},{upsert:true})");
    process.kill(meteor, 'SIGSTOP');
    try {
      await viewer.goto(shareUrl);
      const iframe = viewer.locator('.frame-stage iframe');
      await expect(iframe).toBeAttached();
      const guestSessionId = new URL(await iframe.getAttribute('src')).searchParams.get('sessionid');
      assert.match(guestSessionId, /^rs-/);
      const guestOrigin = new URL(await iframe.getAttribute('src')).origin;
      await expect(viewer.frameLocator('.frame-stage iframe').getByRole('heading',{name:'Test App'})).toBeVisible();
      assert.equal(await (await viewer.request.get(guestOrigin + '/visitor')).text(),'Anonymous User');
      assert.equal(await (await viewer.request.get(guestOrigin + '/editing-permission')).text(),'editor');
      const row = await mongoValue(directory, `(() => {const row = db.sessions.findOne({_id:${JSON.stringify(guestSessionId)}},{rustShellLeaseExpires:1,userId:1,identityId:1,hashedToken:1,rustSharedScope:1}); return {...row, expires:Number(row.rustShellLeaseExpires)};})()`);
      assert.equal(row.userId, undefined);
      assert.equal(row.identityId, undefined);
      assert.match(row.rustSharedScope, /^[0-9a-f]{64}$/);
      assert.equal(row.hashedToken, createHash('sha256').update(new URL(shareUrl).pathname.split('/')[2]).digest('base64'));
      await expect.poll(() => mongoValue(directory, `Number(db.sessions.findOne({_id:${JSON.stringify(guestSessionId)}})?.rustShellLeaseExpires)`),
        {timeout:20000, intervals:[1000]}).toBeGreaterThan(row.expires);
    } finally {
      process.kill(meteor, 'SIGCONT');
      if (previousQuota) {
        await mongo(directory, `db.settings.replaceOne({_id:'quotaEnabled'},${JSON.stringify(previousQuota)})`);
      } else {
        await mongo(directory, "db.settings.deleteOne({_id:'quotaEnabled'})");
      }
    }
    await expect(viewer.frameLocator('.frame-stage iframe').getByRole('heading', {name:'Test App'})).toBeVisible({timeout:30000});

    let guestFrame = viewer.frames().find(f => f !== viewer.mainFrame() && f.url().startsWith('https://ui-'));
    assert.equal(await guestFrame.evaluate(async () => (await doGet('/publicId')).status), 200);
    // Preserve the app-selected path when switching away and restoring the shared tab.
    await guestFrame.evaluate(() => parent.postMessage({setPath:'/#document'}, '*'));
    await expect.poll(() => new URL(viewer.url()).hash).toBe('#document');
    const restoredHref = new URL(viewer.url());
    await viewAllNotifications(viewer);
    await viewer.reload();
    await expect(viewer.locator('iframe:visible')).toHaveCount(0);
    const restored = viewer.getByRole('link', {name:/Switch to /}).first();
    await expect(restored).toHaveAttribute('href', restoredHref.pathname + restoredHref.search + restoredHref.hash);
    await restored.click();
    await expect(viewer.frameLocator('.frame-stage iframe').getByRole('heading', {name:'Test App'})).toBeVisible();
    guestFrame = viewer.frames().find(f => f !== viewer.mainFrame() && f.url().startsWith('https://ui-'));
    const appOrigin = new URL(guestFrame.url()).origin;
    await page.goto(origin + '/grain/' + grainId);
    await page.getByRole('button', {name:'Who has access', exact:true}).click();
    const sharing = page.getByRole('dialog', {name:'Sharing'});
    const row = sharing.getByRole('row').filter({hasText:editedLabel});
    await expect(row).toBeVisible();
    const sibling = await guest.newPage();
    await sibling.goto(shareUrl);
    const siblingFrame = sibling.locator('.frame-stage iframe');
    await expect(sibling.frameLocator('.frame-stage iframe').getByRole('heading', {name:'Test App'})).toBeVisible();
    const siblingId = new URL(await siblingFrame.getAttribute('src')).searchParams.get('sessionid');
    const viewerId = new URL(await viewer.locator('.frame-stage iframe').getAttribute('src')).searchParams.get('sessionid');
    assert.ok(siblingId && viewerId && viewerId !== siblingId);
    // Bridge startup removes its orphaned leases. The Rust viewer can still renew its own.
    const orphan = randomBytes(32).toString('hex');
    await mongo(directory, `db.sessions.insertOne({_id:${JSON.stringify(orphan)},grainId:${JSON.stringify(grainId)},
      rustShellSession:true,timestamp:Date.now(),rustShellLeaseExpires:Date.now()+60000})`);
    process.kill(meteor, 'SIGKILL');
    await expect.poll(() => mongoValue(directory, `db.sessions.countDocuments({_id:${JSON.stringify(orphan)}})`),
      {timeout:30000}).toBe(0);
    meteor = await isolatedProcess(directory);
    await expect.poll(() => guestFrame.evaluate(async () => (await fetch('/', {cache:'no-store'})).status),
      {timeout:30000}).toBe(200);
    assert.equal(await mongoValue(directory, `db.sessions.countDocuments({_id:${JSON.stringify(viewerId)},rustNativeExpiresAt:{$gt:new Date()}})`), 1);
    // Verify the app connection is cut while the browser lease is still present.
    const adminGate = randomBytes(32).toString('base64url');
    const gateHash = createHash('sha256').update(adminGate).digest('base64');
    const adminId = 'recovery-gate-admin';
    const sourceAdmin = 'recovery-source-admin';
    const dependency = gateHash + '-dependency';
    const recipientGrant = gateHash + '-recipient';
    const sourceLink = gateHash + '-source';
    const prerequisite = gateHash + '-prerequisite';
    const validityParent = gateHash + '-validity-parent';
    const objectRoot = gateHash + '-object-root';
    const objectChild = gateHash + '-object-child';
    await mongo(directory, `db.users.insertMany(${JSON.stringify([adminId, sourceAdmin].map(_id => ({_id, isAdmin:true})))});
      const source=db.sessions.findOne({_id:${JSON.stringify(viewerId)}}).hashedToken;
      const grant=db.apiTokens.findOne({_id:source});
      db.apiTokens.insertOne({_id:${JSON.stringify(prerequisite)},grainId:grant.grainId,accountId:grant.accountId,
        forSharing:true,owner:{webkey:null},roleAssignment:{allAccess:null}});
      db.apiTokens.insertOne({_id:${JSON.stringify(objectRoot)},grainId:grant.grainId,objectId:{wakeLockNotification:1},owner:{grain:{grainId:grant.grainId}}});
      db.apiTokens.insertOne({_id:${JSON.stringify(objectChild)},parentToken:${JSON.stringify(objectRoot)},owner:{grain:{grainId:grant.grainId}}});
      db.apiTokens.insertOne({_id:${JSON.stringify(validityParent)},grainId:grant.grainId,accountId:grant.accountId,
        forSharing:true,owner:{webkey:null},roleAssignment:{none:null}});
      db.apiTokens.insertOne({_id:${JSON.stringify(dependency)},grainId:grant.grainId,accountId:grant.accountId,
        parentToken:${JSON.stringify(validityParent)},forSharing:true,owner:{webkey:null},roleAssignment:{none:null},requirements:[{userIsAdmin:${JSON.stringify(sourceAdmin)}},
        {tokenValid:${JSON.stringify(prerequisite)}},{permissionsHeld:{grainId:grant.grainId,tokenId:${JSON.stringify(prerequisite)}}}]});
      db.apiTokens.insertOne({_id:${JSON.stringify(sourceLink)},grainId:grant.grainId,accountId:grant.accountId,
        owner:{webkey:null},forSharing:true,roleAssignment:{allAccess:null},requirements:[{tokenValid:${JSON.stringify(dependency)}},{tokenValid:${JSON.stringify(objectChild)}}]});
      db.apiTokens.insertOne({_id:${JSON.stringify(recipientGrant)},parentToken:${JSON.stringify(sourceLink)},grainId:grant.grainId,accountId:grant.accountId,
        owner:{user:{accountId:${JSON.stringify(adminId)},title:'Shared test app'}},roleAssignment:{none:null},requirements:[{userIsAdmin:${JSON.stringify(adminId)}}]});
      db.apiTokens.insertOne({...grant,_id:${JSON.stringify(gateHash)},parentToken:source,
        requirements:[{userIsAdmin:${JSON.stringify(adminId)}},{permissionsHeld:{grainId:grant.grainId,accountId:${JSON.stringify(adminId)}}}]})`);
    const recipientKey = randomBytes(32).toString('base64url');
    const recipientHash = createHash('sha256').update(recipientKey).digest('base64');
    const secondRecipient = recipientHash + '-recipient';
    const intermediateGrant = recipientHash + '-grant';
    await mongo(directory, `db.apiTokens.insertOne({_id:${JSON.stringify(intermediateGrant)},grainId:${JSON.stringify(grainId)},
      accountId:${JSON.stringify(adminId)},owner:{user:{accountId:${JSON.stringify(secondRecipient)},title:'Reshared app'}},roleAssignment:{allAccess:null}});
      db.apiTokens.insertOne({_id:${JSON.stringify(recipientHash)},grainId:${JSON.stringify(grainId)},
      accountId:${JSON.stringify(secondRecipient)},owner:{webkey:null},forSharing:true,roleAssignment:{none:null}})`);
    const gated = await guest.newPage();
    try {
      const gatedUrl = new URL('/shared/' + adminGate, shareUrl).href;
      const checkDenial = async (revoke, url = gatedUrl, expectStillOpen = false) => {
        await gated.goto(url);
        const iframe = gated.locator('.shared-view:not([hidden]) iframe');
        await expect(iframe.contentFrame().getByRole('heading', {name:'Test App'})).toBeVisible({timeout:30000});
        const init = new URL(await iframe.getAttribute('src'));
        const id = init.searchParams.get('sessionid');
        const getStatus = async () => (await guest.request.get(init.origin + '/')).status();
        assert.equal(await getStatus(), 200);
        process.kill(meteor, 'SIGSTOP');
        try {
          await mongo(directory, revoke);
          if (expectStillOpen) assert.equal(await getStatus(), 200);
          await expect.poll(getStatus, {timeout:8000}).toBeGreaterThanOrEqual(400);
          assert.equal(await mongoValue(directory, `db.sessions.countDocuments({_id:${JSON.stringify(id)},rustShellLeaseExpires:{$gt:Date.now()}})`),1);
        } finally { process.kill(meteor, 'SIGCONT'); }
        await gated.goto('about:blank');
      };
      await checkDenial(`db.users.updateOne({_id:${JSON.stringify(adminId)}},{$set:{isAdmin:false}})`);
      await mongo(directory, `db.users.updateOne({_id:${JSON.stringify(adminId)}},{$set:{isAdmin:true}})`);
      await checkDenial(`db.users.updateOne({_id:${JSON.stringify(sourceAdmin)}},{$set:{isAdmin:false}})`);
      await mongo(directory, `db.users.updateOne({_id:${JSON.stringify(sourceAdmin)}},{$set:{isAdmin:true}})`);
      await checkDenial(`db.apiTokens.updateOne({_id:${JSON.stringify(validityParent)}},
        {$set:{expiresIfUnused:new Date(Date.now()+3000)}})`, gatedUrl, true);
      await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(validityParent)}},{$unset:{expiresIfUnused:1}})`);
      await checkDenial(`db.apiTokens.updateOne({_id:${JSON.stringify(validityParent)}},{$set:{revoked:true}})`);
      await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(validityParent)}},{$unset:{revoked:1}})`);
      await checkDenial(`db.apiTokens.updateOne({_id:${JSON.stringify(objectRoot)}},{$set:{revoked:true}})`);
      await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(objectRoot)}},{$unset:{revoked:1}})`);
      await checkDenial(`db.apiTokens.updateOne({_id:${JSON.stringify(prerequisite)}},{$set:{revoked:true}})`);
      await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(prerequisite)}},{$unset:{revoked:1}})`);
      await checkDenial(`db.apiTokens.updateOne({_id:${JSON.stringify(dependency)}},{$set:{revoked:true}})`);
      await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(dependency)}},{$unset:{revoked:1}})`);
      await checkDenial(`db.apiTokens.updateOne({_id:${JSON.stringify(recipientGrant)}},{$set:{revoked:true}})`);
      await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(recipientGrant)}},{$unset:{revoked:1}})`);
      await checkDenial(`db.apiTokens.updateOne({_id:${JSON.stringify(sourceLink)}},{$set:{revoked:true}})`);
      await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(sourceLink)}},{$unset:{revoked:1}})`);
      await checkDenial(`db.apiTokens.updateOne({_id:${JSON.stringify(recipientGrant)}},{$set:{revoked:true}})`,
        new URL('/shared/' + recipientKey, shareUrl).href);
      await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(recipientGrant)}},{$unset:{revoked:1}})`);
      await checkDenial(`db.apiTokens.updateOne({_id:${JSON.stringify(gateHash)}},{$set:{revoked:true}})`);
    } finally {
      await gated.close();
      await mongo(directory, `db.apiTokens.deleteMany({_id:{$in:${JSON.stringify([gateHash,recipientGrant,sourceLink,dependency,prerequisite,validityParent,objectRoot,objectChild,recipientHash,intermediateGrant])}}});
        db.users.deleteMany({_id:{$in:${JSON.stringify([adminId,sourceAdmin])}}})`);
    }
    process.kill(meteor, 'SIGSTOP');
    try {
      // Losing the socket leaves the session resumable. Explicitly close the
      // shared tab to check that only its lease is released immediately.
      const closeSibling = sibling.locator('.close-grain button');
      await sibling.locator('li').filter({has:closeSibling}).hover();
      await closeSibling.click();
      await expect.poll(() => mongoValue(directory, `db.sessions.countDocuments({_id:${JSON.stringify(siblingId)}})`)).toBe(0);
      await sibling.close();
      assert.equal(await mongoValue(directory, `db.sessions.countDocuments({_id:${JSON.stringify(viewerId)}})`), 1);
      await row.getByRole('button', {name:'Edit'}).click();
      await sharing.getByLabel('Edit permissions').selectOption('none');
      await sharing.getByRole('button',{name:'Save changes'}).click();
      await expect.poll(async () => (await guest.request.get(appOrigin + '/editing-permission')).text()).toBe('viewer');
      await row.getByRole('button', {name:'Revoke'}).click();
      await sharing.getByRole('button', {name:'Confirm revoke'}).click();
      await expect(row).toHaveCount(0);
      await expect.poll(async () => (await guest.request.get(appOrigin + '/')).status()).toBeGreaterThanOrEqual(400);
      await expect(sharing.getByRole('table', {name:'Current access'})).toBeVisible();
    } finally {
      process.kill(meteor, 'SIGCONT');
    }
    const existingSession = await guest.newPage();
    await expect.poll(async () => {
      try {
        return (await existingSession.goto(appOrigin + '/'))?.status();
      } catch (error) {
        if (error.message.includes('net::ERR_EMPTY_RESPONSE')) return 0;
        throw error;
      }
    }, {timeout:30000}).toBeGreaterThanOrEqual(400);
    await viewer.reload();
    await expect(viewer.locator('.shared-message [role=alert]')).toBeVisible();
  } finally {
    await guest.close();
  }
}

async function checkHttpConsent(directory,page,button,chooser) {
  const context=page.context();
  const pattern='https://github.com/login/oauth/authorize?**';
  // Intercept the provider popup. No external HTTP request or provider account is needed.
  const intercept=route=>route.fulfill({status:200,contentType:'text/html',body:'Test consent page'});
  await context.route(pattern,intercept);
  try {
    await mongo(directory,`db.settings.find({_id:'github'}).forEach(r=>db.rustHttpConsentSettings.insertOne(r));
      db.meteor_accounts_loginServiceConfiguration.find({service:'github'}).forEach(r=>db.rustHttpConsentConfigs.insertOne(r));
      db.settings.updateOne({_id:'github'},{$set:{value:true}},{upsert:true});
      db.meteor_accounts_loginServiceConfiguration.updateOne({service:'github'},{$set:{clientId:'powerbox-test',secret:'test-only'}},{upsert:true});`);
    // ApiSession.PowerboxTag targeting GitHub with the read:user scope.
    await button.evaluate(() => {
      sendRpc('powerboxRequest',{query:['EBBQAQEAABEBF1EEAQH_x80lxnnjecgAQAMRCboREQ8AAP9odHRwczovLwFhcGkuZ2l0aD91Yi5jb21BBAERAVL_cmVhZDp1c2UAAXI=']}).catch(()=>{});
    });
    await chooser.getByRole('button',{name:/Connect to GitHub.*read:user/}).click();
    const [navigation] = await Promise.all([
      context.waitForEvent('request',{predicate:r=>r.url().startsWith('https://github.com/login/oauth/authorize?'),timeout:10000}),
      chooser.getByRole('button',{name:'Authorize GitHub'}).click(),
    ]);
    const params=new URL(navigation.url()).searchParams;
    assert.equal(params.get('scope'),'read:user');
    assert.equal(params.get('code_challenge_method'),'S256');
    assert.equal(params.get('redirect_uri'),mainOrigin+'/_oauth/github');
    const denied=await page.request.get(params.get('redirect_uri')+'?'+new URLSearchParams({state:params.get('state'),error:'access_denied'}),{maxRedirects:0});
    assert.equal(denied.status(),303);
    await expect(chooser.getByRole('alert')).toBeVisible();
    await chooser.getByRole('button',{name:'Close request'}).click();
  } finally {
    await context.unroute(pattern,intercept);
    await mongo(directory,`db.settings.deleteOne({_id:'github'});db.meteor_accounts_loginServiceConfiguration.deleteMany({service:'github'});
      db.rustHttpConsentSettings.find().forEach(r=>db.settings.insertOne(r));db.rustHttpConsentSettings.drop();
      db.rustHttpConsentConfigs.find().forEach(r=>db.meteor_accounts_loginServiceConfiguration.insertOne(r));db.rustHttpConsentConfigs.drop();`);
  }
}

async function outboundNetwork(directory, page, grainId) {
  const key = join(directory,'network-key.pem'), csr = join(directory,'network.csr');
  const cert = join(directory,'network-cert.pem'), extensions = join(directory,'network.cnf');
  await writeFile(extensions,'subjectAltName=IP:127.0.0.1\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n');
  await exec('openssl',['req','-new','-newkey','rsa:2048','-nodes','-subj','/CN=Network fixture','-keyout',key,'-out',csr]);
  await exec('openssl',['x509','-req','-in',csr,'-CA',join(directory,'recovery-cert.pem'),'-CAkey',join(directory,'recovery-key.pem'),'-set_serial','3','-days','1','-extfile',extensions,'-out',cert]);
  const echo = socket => {socket.on('error',()=>{});socket.pipe(socket);};
  const plain = tcpServer({allowHalfOpen:true}, echo);
  const udp = createSocket('udp4');
  const routingPorts = [];
  udp.on('message',(data,peer)=>{
    if (data.toString() === 'routing') routingPorts.push(peer.port);
    udp.send(data,peer.port,peer.address);
  });
  const tls = tlsServer({key:await readFile(key),cert:await readFile(cert),allowHalfOpen:true},echo);
  const wrongName=tlsServer({key:await readFile(join(directory,'recovery-key.pem')),cert:await readFile(join(directory,'recovery-cert.pem'))},echo);
  const admin = await mongoValue(directory,`db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId`);
  const meteor = await isolatedProcess(directory);
  await page.goto(origin+'/grain/'+grainId);
  const button = page.frameLocator('.frame-stage iframe').locator('#do-powerbox-request');
  await button.waitFor();
  const chooser = page.getByRole('dialog',{name:'Capability request'});
  const call = async (path,data) => {
    const base = await page.locator('.frame-stage iframe').getAttribute('src');
    return page.request.post(new URL('/'+path,base).href,{data,timeout:10000});
  };
  const ok = async (path,data) => {const res=await call(path,data);assert.equal(res.status(),200,await res.text());return res.text();};
  const choose = async (query,label) => {
    await button.evaluate((_,q)=>{window.ipGrant=sendRpc('powerboxRequest',{query:[q]});},query);
    await chooser.getByRole('button',{name:label,exact:true}).click();
    await chooser.getByRole('button',{name:'Allow connection'}).click();
    return button.evaluate(async ()=>(await window.ipGrant).token);
  };
  const queryPlain='EAZQAQEAABEBF1EEAQH/QCAqemtXgqkAAAA=';
  process.kill(meteor,'SIGSTOP');
  try {
    await new Promise(resolve=>udp.bind(0,'127.0.0.1',resolve));
    for(const server of [plain,tls,wrongName]) await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
    const saved=[];
    for(const [server,query,label] of [[plain,queryPlain,'Connect to the network'],[tls,'EAhQAQEAABEBF1EEAQH/QCAqemtXgqkAQAEQAQEB','Connect to the network using TLS']]) {
      const token=await choose(query,label);
      assert.equal(await ok('network-claim/'+server.address().port,token),'network echo');
      const datagram='network-datagram/'+udp.address().port;
      if (server === plain) {
        assert.equal(await ok(datagram,''),'datagram');
        assert.equal(await ok('network-routing/'+udp.address().port,''),'redirected');
        assert.equal(routingPorts.length,2);
        assert.equal(routingPorts[0],routingPorts[1]);
        const disposable = await ok('save-network','');
        assert.ok((await call('drop-grant',disposable)).ok());
        assert.ok((await call('drop-grant',disposable)).ok());
        const retained = await ok('save-network','');
        assert.ok(!(await call('network-restore/'+server.address().port,disposable)).ok());
        await ok('network-restore/'+server.address().port,retained);
      }
      else {
        assert.ok((await call(datagram,'')).status()>=400);
        assert.ok((await call('network-connect/'+wrongName.address().port,'')).status()>=400);
      }
      saved.push([server.address().port,await ok('save-network','')]);
    }
    const iframe=page.locator('.frame-stage iframe');
    const close=page.getByRole('button',{name:'Close '+await iframe.getAttribute('title'),exact:true});
    await page.locator('li').filter({has:close}).hover();
    await close.click();
    await expect(iframe).toHaveCount(0);
    await page.goto(origin+'/grain/'+grainId);
    await button.waitFor();
    for(const [port,token] of saved) {
      assert.equal(await ok('network-restore/'+port,token),'network echo');
    }
    const savedId=createHash('sha256').update(saved[0][1]).digest('base64');
    await mongo(directory,`db.apiTokens.updateOne({_id:${JSON.stringify(savedId)}},{$set:{"owner.grain.grainId":"other-test-grain"}})`);
    assert.ok((await call('network-restore/'+saved[0][0],saved[0][1])).status()>=400);
    assert.ok((await call('drop-grant',saved[0][1])).ok());
    assert.equal(await mongoValue(directory,`db.apiTokens.countDocuments({_id:${JSON.stringify(savedId)}})`),1);
    // Prepare a sealed request, then remove its granting administrator.
    const pending=await choose(queryPlain,'Connect to the network');
    await mongo(directory,`db.users.updateOne({_id:${JSON.stringify(admin)}},{$set:{isAdmin:false}})`);
    assert.ok((await call('network-claim/'+plain.address().port,pending)).status()>=400);
    assert.ok((await call('network-restore/'+saved[1][0],saved[1][1])).status()>=400);
  } finally {
    process.kill(meteor,'SIGCONT');
    plain.close();tls.close();wrongName.close();udp.close();
    await mongo(directory,`db.users.updateOne({_id:${JSON.stringify(admin)}},{$set:{isAdmin:true}})`);
  }
}

// Return the port if a local bind succeeds, or zero if a listener still owns it.
async function probePort(protocol, port=0) {
  const tcp=protocol==='tcp';
  const socket=tcp ? tcpServer() : createSocket('udp4');
  return new Promise((resolve,reject)=>{
    socket.once('error',e=>{
      if (!tcp) socket.close();
      if(e.code==='EADDRINUSE') resolve(0); else reject(e);
    });
    const ready=()=>{const number=socket.address().port;socket.close(()=>resolve(number));};
    if(tcp) socket.listen(port,'127.0.0.1',ready);
    else socket.bind(port,'127.0.0.1',ready);
  });
}

async function inboundNetwork(directory,page,grainId) {
  await page.goto(origin+'/grain/'+grainId);
  const frame=page.locator('.frame-stage iframe');
  const button=page.frameLocator('.frame-stage iframe').locator('#do-powerbox-request');
  await button.waitFor();
  await serveProbe(page,'./grain-management-probe.ts','grain-management-probe.js');
  const admin=await mongoValue(directory,`db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId`);
  const meteor=await isolatedProcess(directory);
  const tcp=await probePort('tcp'), udp=await probePort('udp');
  const call=async(path,data='')=>page.request.post(new URL('/'+path,await frame.getAttribute('src')).href,{data,timeout:10000});
  const ok=async(path,data)=>{const r=await call(path,data);assert.ok(r.ok(),path+' '+await r.text());return r.text();};
  const listen=async()=>{
    await ok('listen-tcp/'+tcp);await ok('listen-udp/'+udp);
  };
  const released=()=>expect.poll(async()=>[await probePort('tcp',tcp),await probePort('udp',udp)],{timeout:10000}).toEqual([tcp,udp]);
  const exchange=async()=>{
    const received=await new Promise((resolve,reject)=>{
      const socket=tcpConnect(tcp,'127.0.0.1',()=>socket.end('listener probe'));
      let data='';socket.on('data',chunk=>{data+=chunk;});
      socket.once('end',()=>resolve(data));socket.on('error',reject);
      socket.setTimeout(5000,()=>socket.destroy(new Error('TCP listener timed out')));
    });
    assert.equal(received,'ok');
    const datagram=createSocket('udp4');
    try {
      const reply=new Promise((resolve,reject)=>{
        const timeout=setTimeout(()=>reject(new Error('UDP listener timed out')),5000);
        datagram.once('message',data=>{clearTimeout(timeout);resolve(data.toString());});
        datagram.once('error',e=>{clearTimeout(timeout);reject(e);});
      });
      datagram.send('hold',udp,'127.0.0.1');
      datagram.send('listener probe',udp,'127.0.0.1');
      assert.equal(await reply,'ok');
    } finally {datagram.close();}
  };
  process.kill(meteor,'SIGSTOP');
  try {
    await button.evaluate(()=>{window.interfaceGrant=sendRpc('powerboxRequest',{query:['EAZQAQEAABEBF1EEAQH/+tY+6W5QLOMAAAA=']});});
    const chooser=page.getByRole('dialog',{name:'Capability request'});
    await chooser.getByRole('button',{name:'Accept incoming network connections',exact:true}).click();
    await chooser.getByRole('button',{name:'Allow connection'}).click();
    await ok('claim-interface',await button.evaluate(async()=>(await window.interfaceGrant).token));
    const saved=await ok('save-interface');
    await listen();
    assert.ok(!(await call('listen-tcp/'+tcp)).ok());
    assert.ok(!(await call('listen-udp/'+udp)).ok());
    await exchange();
    await ok('release-listeners');
    await released();
    await ok('restore-interface',saved);
    await listen();
    const pid=await isolatedProcess(directory,'grain',grainId);
    await page.evaluate(async id=>(await import('/grain-management-probe.js')).restart(id),grainId);
    await expect.poll(()=>stat('/proc/'+pid).then(()=>false,e=>e.code==='ENOENT')).toBe(true);
    await released();
    await page.reload();await button.waitFor();
    await ok('restore-interface',saved);
    await listen();await exchange();
    const idle = tcpConnect(tcp,'127.0.0.1');
    await new Promise((resolve,reject)=>{idle.once('connect',resolve);idle.once('error',reject);});
    const closed = new Promise(resolve=>idle.once('close',resolve));
    idle.setTimeout(10000,()=>idle.destroy(new Error('Revoked TCP stream still open')));
    await mongo(directory,`db.users.updateOne({_id:${JSON.stringify(admin)}},{$set:{isAdmin:false}})`);
    await closed;
    assert.ok(!idle.errored);
    await released();
    assert.ok(!(await call('listen-tcp/'+tcp)).ok());
    assert.ok(!(await call('restore-interface',saved)).ok());
  } finally {
    process.kill(meteor,'SIGCONT');
    await mongo(directory,`db.users.updateOne({_id:${JSON.stringify(admin)}},{$set:{isAdmin:true}})`);
  }
}

async function verifyPowerboxQueries(directory, page, grainId) {
  // A second list entry advertises only the implicit UiView. No app needs
  // to run for that card since these checks stop before choosing a provider.
  const other = 'View only fixture';
  await mongo(directory, `
    const {userId, packageId, appId} = db.grains.findOne({_id:${JSON.stringify(grainId)}});
    db.grains.insertOne({_id:'view-only-fixture',userId,packageId,appId,
      title:${JSON.stringify(other)},cachedViewInfo:{matchRequests:[]}});`);
  await page.goto(origin + '/grain/' + grainId);
  const app = page.frameLocator('.frame-stage iframe');
  const chooser = page.getByRole('dialog', {name:'Capability request'});
  const title = await page.locator('.frame-stage iframe').getAttribute('title');
  for (const [suffix, provider, view] of [
    ['', true, false],
    ['-no-match', false, false],
    ['-wildcard', true, false],
    ['-multi-descriptor', true, true],
  ]) {
    await app.locator('#do-powerbox-request' + suffix).click();
    if (!provider) await expect(chooser.getByText('No matching options.')).toBeVisible();
    await expect(chooser.getByRole('button', {name:title, exact:true})).toHaveCount(Number(provider));
    await expect(chooser.getByRole('button', {name:other, exact:true})).toHaveCount(Number(view));
    await chooser.getByRole('button', {name:'Close request'}).click();
    await expect(chooser).toHaveCount(0);
  }

  // A recent grain sorts ahead of older matches, even when its ID sorts
  // last. Search must also reach a sole match beyond two full batches.
  await mongo(directory, `
    const {userId, packageId, appId} = db.grains.findOne({_id:${JSON.stringify(grainId)}});
    db.grains.insertMany(Array.from({length:70}, (_,i) => ({
      _id:'picker-fixture-'+i, userId, packageId, appId, cachedViewInfo:{matchRequests:[]},
      title:i === 0 ? 'Archived project Orion' : 'Notebook '+i,
      lastUsed:new Date(1700000000000+i*1000)
    })));
  `);
  await app.locator('#do-powerbox-request-multi-descriptor').click();
  const search = chooser.getByRole('textbox', {name:'Search connection options'});
  await expect(search).toBeFocused();
  await expect(chooser.getByRole('button', {name:'Notebook 69'})).toBeVisible();
  await expect(chooser.getByRole('button', {name:'Archived project Orion'})).toHaveCount(0);
  await search.fill('ORION  archived');
  await expect(chooser.getByRole('button', {name:'Archived project Orion'})).toBeVisible();
  await expect(chooser.getByText('Searching options…')).toHaveCount(0);
  await search.press('Enter');
  await expect(chooser.getByRole('button', {name:'Connect grain'})).toBeVisible();
  await chooser.getByRole('button', {name:'Close request'}).click();
  await expect(chooser).toHaveCount(0);

  // Nightwatch requests from a second grain, so selecting the requester's own
  // card (as in the nested provider test) would miss a cross-grain failure.
  const appId = await mongoValue(directory, `db.grains.findOne({_id:${JSON.stringify(grainId)}}).appId`);
  await page.goto(origin + '/apps/' + appId);
  await page.getByRole('button', {name:'New grain', exact:true}).click();
  await page.getByLabel('Grain title').fill('Powerbox requester');
  await page.getByRole('button', {name:'Create grain', exact:true}).click();
  await page.waitForURL(/\/grain\/[^/]+$/);
  assert.notEqual(new URL(page.url()).pathname.split('/')[2], grainId);
  const requester = page.frameLocator('.frame-stage iframe:visible');
  await requester.locator('#do-powerbox-request').click();
  await chooser.getByRole('button', {name:title, exact:true}).click();
  const provider = chooser.frameLocator('iframe');
  await provider.locator('#cap-text').fill('foo bar baz');
  await provider.locator('#do-fulfill').click();
  await expect(requester.locator('#result-text')).toHaveText('foo bar baz', {timeout:30000});
  await expect(chooser).toHaveCount(0);
}

async function hostedPowerbox(directory, page, grainId, meteorToken) {
  await page.goto(origin + '/grain/' + grainId);
  const requester = page.frameLocator('.frame-stage iframe');
  const chooser = page.getByRole('dialog', {name:'Capability request'});
  await requester.locator('#do-powerbox-request-no-match').click();
  await expect(chooser.getByText('No matching options.')).toBeVisible();
  await chooser.getByRole('button', {name:'Close request'}).click();
  await expect(chooser).toHaveCount(0);
  // A canceled request can render its own result in the sample app. Reopen
  // its page before checking the result of the next request.
  await page.reload();
  async function chooseCandidate(selector = '#do-powerbox-request') {
    await requester.locator(selector).click();
    const title = await page.locator('.frame-stage iframe').getAttribute('title');
    await chooser.getByRole('button', {name:title, exact:true}).click();
  }
  async function providerLease() {
    const frame = chooser.locator('iframe');
    await expect(frame).toHaveAttribute('src', /sessionid=ro-/);
    return new URL(await frame.getAttribute('src')).searchParams.get('sessionid');
  }
  await expect(requester.locator('#do-powerbox-request-multi-descriptor')).toBeVisible();
  const meteor = await isolatedProcess(directory);
  const postIdentity = async (path, data) => {
    const appOrigin = new URL(await page.locator('.frame-stage iframe').getAttribute('src')).origin;
    return page.request.post(appOrigin + path, {data, timeout:10000});
  };
  const identityCall = async (path, data) => {
    const response = await postIdentity(path, data);
    assert.equal(response.status(), 200, response.ok() ? path : path + ": " + await response.text());
    return response.text();
  };
  process.kill(meteor, 'SIGSTOP');
  try {
    const savedIdentity = await identityCall('/save-session-identity', '');
    const tokenId = createHash('sha256').update(savedIdentity).digest('base64');
    const token = await mongoValue(directory, `db.apiTokens.findOne({_id:${JSON.stringify(tokenId)}})`);
    assert.equal(token.owner.grain.grainId, grainId);
    assert.equal(token.owner.grain.saveLabel.defaultText, 'Session visitor');
    const account = await mongoValue(directory, `db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId`);
    assert.equal(token.frontendRef.identity, account);
    assert.deepEqual(token.requirements, [{permissionsHeld:{accountId:account, grainId}}]);
    await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(tokenId)}},{$set:{"requirements.0.permissionsHeld.identityId":"obsolete"},$unset:{"requirements.0.permissionsHeld.accountId":1}})`);
    assert.ok((await postIdentity('/restore-session-identity', savedIdentity)).status() >= 400);
    await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(tokenId)}},{$set:{"requirements.0.permissionsHeld.accountId":${JSON.stringify(account)}}})`);
    const name = await mongoValue(directory, `db.users.findOne({_id:${JSON.stringify(account)}}).profile.name`);
    assert.equal(await identityCall('/restore-session-identity', savedIdentity), name);
    await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(tokenId)}},{$set:{"owner.grain.grainId":"other-test-grain"}})`);
    assert.ok((await postIdentity('/restore-session-identity', savedIdentity)).status() >= 400);
    await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(tokenId)}},{$set:{"owner.grain.grainId":${JSON.stringify(grainId)}}})`);
    assert.equal(await identityCall('/restore-session-identity', savedIdentity), name);
    const ownerIdentity = await mongoValue(directory, `db.grains.findOne({_id:${JSON.stringify(grainId)}}).identityId`);
    assert.equal(await identityCall('/session-identity-id', ''), ownerIdentity);
    assert.equal(await identityCall('/held-identity-id', ''), ownerIdentity);
    const child = await identityCall('/save-claimed-identity', '');
    assert.equal(await identityCall('/restore-session-identity', child), name);
    assert.ok((await postIdentity('/drop-grant', savedIdentity)).ok());
    assert.ok((await postIdentity('/held-identity', '')).status() >= 400);
    assert.ok((await postIdentity('/save-claimed-identity', '')).status() >= 400);
    assert.ok((await postIdentity('/restore-session-identity', child)).status() >= 400);
    await chooseCandidate('#do-powerbox-request-multi-descriptor');
    await expect(chooser.getByRole('button', {name:'Connect grain'})).toBeVisible();
    await chooser.getByRole('button', {name:'Choose from app'}).click();
    const lease = await providerLease();
    await chooser.getByRole('button', {name:'Close request'}).click();
    await expect.poll(() => mongoValue(directory, `db.sessions.countDocuments({_id:${JSON.stringify(lease)}})`)).toBe(0);
  } finally {
    process.kill(meteor, 'SIGCONT');
  }
  await page.reload();
  await expect(requester.locator('#do-powerbox-request')).toBeVisible();
  process.kill(meteor, 'SIGSTOP');
  try {
    const source = randomBytes(32).toString('base64url');
    const hash = createHash('sha256').update(source).digest('base64');
    await mongo(directory, `db.apiTokens.insertOne({_id:${JSON.stringify(hash)},grainId:${JSON.stringify(grainId)},accountId:db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId,owner:{webkey:null},roleAssignment:{none:null}})`);
    const raw = randomBytes(32).toString('base64url');
    const rawChild = randomBytes(32).toString('base64url');
    const rawId = createHash('sha256').update(raw).digest('base64');
    const childId = createHash('sha256').update(rawChild).digest('base64');
    await mongo(directory, `const owner = {grain:{grainId:${JSON.stringify(grainId)}}};
      db.apiTokens.insertMany([
        {_id:${JSON.stringify(rawId)}, grainId:owner.grain.grainId, owner},
        {_id:${JSON.stringify(childId)}, parentToken:${JSON.stringify(rawId)}, owner, roleAssignment:{allAccess:null,removePermissions:[true]}}
      ])`);
    assert.equal(await identityCall('/restore-view', raw), 'full');
    assert.equal(await identityCall('/restore-view', rawChild), 'restricted');
    const rawSaved = await identityCall('/save-view', '');
    assert.equal(await identityCall('/restore-view', rawSaved), 'restricted');
    assert.ok((await postIdentity('/drop-grant', raw)).ok());
    assert.ok((await postIdentity('/held-view', '')).status() >= 400);
    assert.ok((await postIdentity('/restore-view', rawSaved)).status() >= 400);
    for (const mode of ['direct-view', 'webkey']) {
      let token;
      if (mode === 'direct-view') {
        await requester.locator('#do-powerbox-request').evaluate(() => {
          window.pendingView = sendRpc('powerboxRequest',{query:['EAZQAQEAABEBF1EEAQH_5-Jn6pjXtNsAAAA']});
        });
        await chooser.getByRole('button', {name:await page.locator('.frame-stage iframe').getAttribute('title'), exact:true}).click();
        await chooser.getByRole('button', {name:'Connect grain'}).click();
        token = await requester.locator('body').evaluate(async () => (await window.pendingView).token);
      } else {
        token = await seedRequestGrant(directory, mongo, page, source);
      }
      assert.equal(await identityCall('/accept-view', token), mode === 'webkey' ? 'restricted' : 'full');
      const saved = await identityCall('/save-view', '');
      const savedId = createHash('sha256').update(saved).digest('base64');
      const row = await mongoValue(directory, `db.apiTokens.findOne({_id:${JSON.stringify(savedId)}})`);
      assert.equal(row.owner.grain.grainId, grainId);
      const expected = mode === 'webkey' ? 'restricted' : 'full';
      assert.equal(await identityCall('/restore-view', saved), expected);
      const child = await identityCall('/save-view', '');
      assert.equal(await identityCall('/restore-view', child), expected);
      if (mode === 'direct-view') {
        assert.ok((await postIdentity('/drop-grant', saved)).ok());
        assert.ok((await postIdentity('/held-view', '')).status() >= 400);
        assert.ok((await postIdentity('/restore-view', child)).status() >= 400);
      }
      if (mode === 'webkey') {
        assert.equal(row.parentToken, hash);
        await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(hash)}},{$set:{revoked:true}})`);
        assert.ok((await postIdentity('/held-view', '')).status() >= 400);
        assert.ok((await postIdentity('/save-view', '')).status() >= 400);
      }
    }
    assert.equal(await mongoValue(directory, `db.apiTokens.countDocuments({parentToken:${JSON.stringify(hash)},"owner.clientPowerboxRequest.grainId":${JSON.stringify(grainId)}})`), 1);
  } finally {
    process.kill(meteor, 'SIGCONT');
  }
  await chooseCandidate();
  const parentLease = await providerLease();
  const provider = chooser.frameLocator('iframe');
  const title = await page.locator('.frame-stage iframe').getAttribute('title');
  await provider.locator('#cap-text').evaluate(() => {
    window.parent.postMessage({powerboxRequest:{rpcId:'nested-test',query:['EAlQAQEAABEBF1EEAQH_y9-dR8kYld8AUAEBAXsRASIHZm9v','EAZQAQEAABEBF1EEAQH_x80lxnnjecgAAAA']}}, '*');
  });
  const nested = page.getByRole('dialog').last();
  await expect(nested.getByRole('button', {name:'Connect to a URL'})).toBeVisible();
  await nested.getByRole('button', {name:title, exact:true}).click();
  const childFrame = nested.locator('iframe');
  await expect(childFrame).toHaveAttribute('src', /sessionid=ro-/);
  const childLease = new URL(await childFrame.getAttribute('src')).searchParams.get('sessionid');
  assert.equal(await mongoValue(directory, `db.sessions.findOne({_id:${JSON.stringify(childLease)}}).powerboxRequest.requestingSession`), parentLease);
  await nested.getByRole('button', {name:'Close request'}).click();
  await expect.poll(() => mongoValue(directory, `db.sessions.countDocuments({_id:${JSON.stringify(childLease)}})`)).toBe(0);
  await serveProbe(page,'./notification-probe.ts','notification-probe.js');
  const dismiss = key => page.evaluate(async key => (await import('/notification-probe.js')).dismiss(key), key);
  process.kill(meteor, 'SIGSTOP');
  try {
    await provider.locator('#cap-text').fill('Hosted Powerbox capability round trip');
    await provider.locator('#do-fulfill').click();
    await expect(requester.locator('#result-text, #pb-error')).toHaveText('Hosted Powerbox capability round trip', {timeout:30000});
    await expect(chooser).toHaveCount(0);

    await identityCall('/hold-wake-lock', '');
    const ongoing = await mongoValue(directory, `db.notifications.findOne({grainId:${JSON.stringify(grainId)}, "text.defaultText":"Test wake lock"}).ongoing`);
    const wakeId = createHash('sha256').update(ongoing).digest('base64');
    const wakeQuery = `db.apiTokens.findOne({_id:${JSON.stringify(wakeId)}})`;
    const wake = await mongoValue(directory, wakeQuery);
    assert.equal(wake.grainId, grainId);
    assert.deepEqual(wake.owner, {frontend:null});
    assert.ok(await mongoValue(directory, `Number(${wakeQuery}.objectId.wakeLockNotification) > 0`));
    // The app holds the notification handle. Only the frontend owns the underlying wake lock.
    assert.ok((await postIdentity('/drop-grant', ongoing)).ok());
    assert.ok(await mongoValue(directory, wakeQuery));
    await identityCall('/release-wake-lock', '');
    await expect.poll(() => mongoValue(directory, wakeQuery)).toBeNull();
    assert.equal(await identityCall('/wake-cancellations', ''), '0');
    await identityCall('/hold-wake-lock', 'defer-cancel-reply');
    const key = await mongoValue(directory, `db.notifications.findOne({grainId:${JSON.stringify(grainId)}, "text.defaultText":"Test wake lock"})._id`);
    // Model a previous supervisor's record with the same numeric ID as today's live lock.
    const oldNotice = 'previous-supervisor-wake';
    await mongo(directory, `
      const current = db.apiTokens.findOne({_id:${JSON.stringify(key)}});
      db.apiTokens.insertOne({...current,_id:${JSON.stringify(wakeId)},objectId:{wakeLockNotification:NumberInt(current.objectId.wakeLockNotification)}});
      const notice = db.notifications.findOne({_id:${JSON.stringify(key)}});
      db.notifications.insertOne({...notice,_id:${JSON.stringify(oldNotice)},ongoing:${JSON.stringify(ongoing)}});
    `);
    assert.equal(await dismiss(oldNotice), true);
    assert.equal(await mongoValue(directory, `db.notifications.countDocuments({_id:${JSON.stringify(oldNotice)}}) + db.apiTokens.countDocuments({_id:${JSON.stringify(wakeId)}})`), 0);
    // An interrupted dismissal in an older bundle left just the notification.
    await mongo(directory, `
      const notice = db.notifications.findOne({_id:${JSON.stringify(key)}});
      db.notifications.insertOne({...notice,_id:${JSON.stringify(wakeId)},ongoing:${JSON.stringify(ongoing)}});
    `);
    assert.equal(await dismiss(wakeId), true);
    assert.equal(await mongoValue(directory, `db.notifications.countDocuments({_id:${JSON.stringify(wakeId)}})`), 0);
    assert.equal(await identityCall('/wake-cancellations', ''), '0');
    assert.equal(await dismiss(key), true);
    await expect.poll(() => identityCall('/wake-cancellations', '')).toBe('1');
    // The supervisor can retire the release while the app still owns its cancellation reply.
    await expect.poll(() => mongoValue(directory, `db.rustShellWakeReleases.countDocuments({_id:${JSON.stringify(key)}})`)).toBe(0);
    assert.equal((await postIdentity('/finish-wake-cancel', '')).status(), 204);
    assert.equal(await mongoValue(directory, `db.notifications.countDocuments({_id:${JSON.stringify(key)}}) + db.apiTokens.countDocuments({_id:${JSON.stringify(key)}})`), 0);
    await identityCall('/release-wake-lock', '');
    assert.equal(await identityCall('/wake-cancellations', ''), '1');
  } finally {
    process.kill(meteor, 'SIGCONT');
  }
  const legacy = await page.context().newPage();
  const publishedOngoing = new Map();
  legacy.on('websocket', socket => socket.on('framereceived', ({payload}) => {
    if (typeof payload !== 'string') return;
    const messages = payload.startsWith('a[') ? JSON.parse(payload.slice(1)) : [payload];
    for (const message of messages) {
      if (!message.startsWith('{')) continue;
      const {collection, id, fields} = JSON.parse(message);
      if (collection === 'notifications' && fields && 'ongoing' in fields) {
        publishedOngoing.set(id, fields.ongoing === true);
      }
    }
  }));
  try {
    await legacy.goto(mainOrigin);
    await legacy.waitForFunction(() => globalThis.Meteor?.loginWithToken);
    await legacy.evaluate(token => new Promise((resolve,reject) => Meteor.loginWithToken(token, err => err ? reject(err) : resolve())), meteorToken);
    await identityCall('/hold-wake-lock', '');
    const key = await mongoValue(directory, `db.notifications.findOne({grainId:${JSON.stringify(grainId)}, "text.defaultText":"Test wake lock"})._id`);
    await expect.poll(() => publishedOngoing.get(key)).toBe(true);

    const oldToken = randomBytes(32).toString('base64url');
    const oldHash = createHash('sha256').update(oldToken).digest('base64');
    const oldNotice = 'legacy-wake-lock';
    await mongo(directory, `
      const wake = db.apiTokens.findOne({_id:${JSON.stringify(key)}});
      db.apiTokens.insertOne({...wake, _id:${JSON.stringify(oldHash)}});
      const notice = db.notifications.findOne({_id:${JSON.stringify(key)}});
      db.notifications.insertOne({...notice, _id:${JSON.stringify(oldNotice)}, ongoing:${JSON.stringify(oldToken)}});
    `);
    // Restore and derive historical supervisor notification handles with Meteor paused.
    const handle = randomBytes(32).toString('base64url');
    const handleId = createHash('sha256').update(handle).digest('base64');
    await mongo(directory, `db.apiTokens.insertOne({_id:${JSON.stringify(handleId)},
      owner:{grain:{grainId:${JSON.stringify(grainId)}}},frontendRef:{notificationHandle:${JSON.stringify(oldNotice)}},
      expiresIfUnused:new Date(Date.now()+60000)})`);
    process.kill(meteor, 'SIGSTOP');
    try {
      const handleChild = await identityCall('/resave-grant', handle);
      const handleGrandchild = await identityCall('/resave-grant', handleChild);
      assert.ok(await mongoValue(directory, `!db.apiTokens.findOne({_id:${JSON.stringify(handleId)}}).expiresIfUnused`));
      assert.ok((await postIdentity('/drop-grant', handleChild)).ok());
      assert.ok((await postIdentity('/resave-grant', handleGrandchild)).status() >= 400);
      assert.ok((await postIdentity('/drop-grant', handleGrandchild)).ok());
      assert.equal(await mongoValue(directory, `db.notifications.countDocuments({_id:${JSON.stringify(oldNotice)}})`), 1);
    } finally {
      process.kill(meteor, 'SIGCONT');
    }
    await legacy.evaluate(key => Meteor.callAsync('dismissNotification', key), oldNotice);
    assert.equal(await identityCall('/wake-cancellations', ''), '1');
    assert.equal(await mongoValue(directory, `db.notifications.countDocuments({_id:${JSON.stringify(oldNotice)}}) + db.apiTokens.countDocuments({_id:${JSON.stringify(oldHash)}})`), 0);
    assert.ok((await postIdentity('/drop-grant', handle)).ok());
    await legacy.evaluate(key => Meteor.callAsync('dismissNotification', key), key);
    await expect.poll(() => identityCall('/wake-cancellations', '')).toBe('2');
    assert.equal(await mongoValue(directory, `db.notifications.countDocuments({_id:${JSON.stringify(key)}}) + db.apiTokens.countDocuments({_id:${JSON.stringify(key)}})`), 0);
    await identityCall('/release-wake-lock', '');
  } finally {
    await legacy.close();
  }
  process.kill(meteor, 'SIGSTOP');
  try {
    // An independently keyed notice for a live lock must deliver cancel to the app.
    await identityCall('/hold-wake-lock', '');
    const liveKey = await mongoValue(directory, `db.notifications.findOne({grainId:${JSON.stringify(grainId)}, "text.defaultText":"Test wake lock"})._id`);
    const oldLiveNotice = 'legacy-live-wake';
    await mongo(directory, `
      const notice = db.notifications.findOne({_id:${JSON.stringify(liveKey)}});
      db.notifications.insertOne({...notice, _id:${JSON.stringify(oldLiveNotice)}});
      db.notifications.deleteOne({_id:${JSON.stringify(liveKey)}});
    `);
    assert.equal(await dismiss(oldLiveNotice), true);
    await expect.poll(() => identityCall('/wake-cancellations', '')).toBe('3');
    assert.equal(await mongoValue(directory, `db.notifications.countDocuments({_id:${JSON.stringify(oldLiveNotice)}}) + db.apiTokens.countDocuments({_id:${JSON.stringify(liveKey)}})`), 0);
    await identityCall('/release-wake-lock', '');
    // Historical supervisors persisted a grain-owned notification handle for stayAwake.
    // Dropping the last copy releases the live lock without invoking the app's cancel callback.
    await identityCall('/hold-wake-lock', '');
    const handles = Array.from({length:3}, () => randomBytes(32).toString('base64url'));
    const handleIds = handles.map(token => createHash('sha256').update(token).digest('base64'));
    const noticeKey = 'saved-handle-wake';
    const wakeId = await mongoValue(directory, `db.notifications.findOne({grainId:${JSON.stringify(grainId)}, "text.defaultText":"Test wake lock"})._id`);
    const wakeFixture = await mongoValue(directory, `(() => {
      const wake = db.apiTokens.findOne({_id:${JSON.stringify(wakeId)}});
      const notice = db.notifications.findOne({_id:wake._id});
      return {token:notice.ongoing, userId:notice.userId, id:Number(wake.objectId.wakeLockNotification)};
    })()`);
    await mongo(directory, `
      const notice = db.notifications.findOne({_id:${JSON.stringify(wakeId)}});
      db.notifications.insertOne({...notice, _id:${JSON.stringify(noticeKey)}});
      db.notifications.deleteOne({_id:notice._id});
      db.apiTokens.insertMany(${JSON.stringify(handleIds)}.map(_id => ({
        _id, owner:{grain:{grainId:${JSON.stringify(grainId)}}}, frontendRef:{notificationHandle:${JSON.stringify(noticeKey)}}
      })));
    `);
    const countHandleRecords = () => mongoValue(directory, `
      db.apiTokens.countDocuments({_id:{$in:${JSON.stringify([...handleIds,wakeId])}}}) +
      db.notifications.countDocuments({_id:${JSON.stringify(noticeKey)}})
    `);
    assert.ok((await postIdentity('/drop-grant', handles[0])).ok());
    assert.equal(await countHandleRecords(), 4);
    const lastDrops = await Promise.all(handles.slice(1).map(token => postIdentity('/drop-grant', token)));
    assert.ok(lastDrops.every(response => response.ok()));
    assert.equal(await countHandleRecords(), 0);
    assert.ok((await postIdentity('/drop-grant', handles[2])).ok());
    // Replay user dismissal against the original supervisor ID and token. It can only
    // call cancel if the last-handle drop failed to remove the live supervisor lock.
    await mongo(directory, `
      const saved = ${JSON.stringify(wakeFixture)};
      const grainId = ${JSON.stringify(grainId)};
      db.apiTokens.insertOne({_id:${JSON.stringify(wakeId)}, grainId, owner:{frontend:null}, objectId:{wakeLockNotification:saved.id}});
      db.notifications.insertOne({_id:${JSON.stringify(noticeKey)}, grainId, userId:saved.userId, ongoing:saved.token});
    `);
    assert.equal(await dismiss(noticeKey), true);
    assert.equal(await identityCall('/wake-cancellations', ''), '3');
    await identityCall('/release-wake-lock', '');

    // A direct grain-owned wake token is also released through the supervisor.
    await identityCall('/hold-wake-lock', '');
    const directWake = await mongoValue(directory, `db.notifications.findOne({grainId:${JSON.stringify(grainId)}, "text.defaultText":"Test wake lock"}).ongoing`);
    const directWakeId = createHash('sha256').update(directWake).digest('base64');
    const originalId = await mongoValue(directory, `Number(db.apiTokens.findOne({_id:${JSON.stringify(directWakeId)}}).objectId.wakeLockNotification)`);
    assert.ok(!(await postIdentity('/resave-grant', directWake)).ok());
    await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(directWakeId)}}, {$set:{owner:{grain:{grainId:${JSON.stringify(grainId)}}}}})`);
    const wakeChild = await identityCall('/resave-grant', directWake);
    const wakeGrandchild = await identityCall('/resave-grant', wakeChild);
    const wrongSecret = randomBytes(32).toString('base64url');
    const wrongId = createHash('sha256').update(wrongSecret).digest('base64');
    await mongo(directory, `db.apiTokens.insertOne({...db.apiTokens.findOne({_id:${JSON.stringify(directWakeId)}}),_id:${JSON.stringify(wrongId)}})`);
    assert.ok(!(await postIdentity('/resave-grant', wrongSecret)).ok());
    assert.ok((await postIdentity('/drop-grant', wrongSecret)).ok());
    assert.ok((await postIdentity('/restore-wake-callback', wakeGrandchild)).ok());
    assert.ok((await postIdentity('/drop-grant', wakeChild)).ok());
    assert.ok(!(await postIdentity('/cancel-wake-callback', '')).ok());
    assert.ok(!(await postIdentity('/resave-grant', wakeGrandchild)).ok());
    assert.ok((await postIdentity('/drop-grant', wakeGrandchild)).ok());
    assert.ok((await postIdentity('/restore-wake-callback', directWake)).ok());
    assert.ok((await postIdentity('/cancel-wake-callback', '')).ok());
    assert.equal(await identityCall('/wake-cancellations', ''), '4');
    assert.ok((await postIdentity('/drop-grant', directWake)).ok());
    assert.equal(await mongoValue(directory, `db.apiTokens.countDocuments({_id:${JSON.stringify(directWakeId)}})`), 0);
    // Give user dismissal the original proof: a skipped supervisor release would now call cancel.
    await mongo(directory, `db.apiTokens.insertOne({_id:${JSON.stringify(directWakeId)},grainId:${JSON.stringify(grainId)},owner:{frontend:null},objectId:{wakeLockNotification:${originalId}}})`);
    assert.equal(await dismiss(directWakeId), true);
    assert.equal(await identityCall('/wake-cancellations', ''), '4');
    await identityCall('/release-wake-lock', '');

    for (const failure of ['fixture-empty-restore', 'fixture-rejected-restore']) {
      const unused = await identityCall('/save-app-object', failure);
      const id = createHash('sha256').update(unused).digest('base64');
      const deadline = Date.now() + 120000;
      await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(id)}}, {$set:{expiresIfUnused:new Date(${deadline})}})`);
      assert.ok((await postIdentity('/restore-claimed-object', unused)).status() >= 400);
      assert.equal(await mongoValue(directory, `Number(db.apiTokens.findOne({_id:${JSON.stringify(id)}}).expiresIfUnused)`), deadline);
      assert.ok((await postIdentity('/drop-grant', unused)).ok());
    }
    const value = 'First save from the provider';
    const token = await identityCall('/save-app-object', value);
    const hash = createHash('sha256').update(token).digest('base64');
    const row = await mongoValue(directory, `db.apiTokens.findOne({_id:${JSON.stringify(hash)}})`);
    assert.equal(row.grainId, grainId);
    assert.equal(row.owner.grain.grainId, grainId);
    assert.equal(row.owner.grain.saveLabel.defaultText, 'Session visitor');
    assert.ok(Array.isArray(row.requirements));
    assert.equal(await identityCall('/restore-claimed-object', token), value);
    // Direct app-object grants issued before Rust have the same drop semantics.
    const oldDirect = randomBytes(32).toString('base64url');
    const directId = createHash('sha256').update(oldDirect).digest('base64');
    await mongo(directory, `
      const direct = db.apiTokens.findOne({_id:${JSON.stringify(hash)}});
      db.apiTokens.insertOne({...direct, _id:${JSON.stringify(directId)}});
    `);
    assert.equal(await identityCall('/restore-claimed-object', oldDirect), value);
    const savedAgain = await identityCall('/save-claimed-object', '');
    assert.equal(await identityCall('/restore-claimed-object', savedAgain), value);
    assert.ok((await postIdentity('/drop-grant', oldDirect)).ok());
    assert.equal(await mongoValue(directory, `db.apiTokens.countDocuments({_id:${JSON.stringify(directId)}})`), 0);
    assert.ok((await postIdentity('/restore-claimed-object', savedAgain)).status() >= 400);
    assert.equal(await identityCall('/restore-claimed-object', token), value);
    // A pre-Rust derived token and its API host can be released with Meteor stopped.
    const oldChild = randomBytes(32).toString('base64url');
    const childId = createHash('sha256').update(oldChild).digest('base64');
    const hostKey = createHash('sha256').update(childId).digest('base64');
    const childQuery = `{_id:${JSON.stringify(childId)}}`;
    const hostQuery = `{hash2:${JSON.stringify(hostKey)}}`;
    await mongo(directory, `
      db.apiTokens.insertOne({_id:${JSON.stringify(childId)},parentToken:${JSON.stringify(hash)},owner:{grain:{grainId:"other-grain"}},hasApiHost:true});
      db.apiHosts.insertOne(${hostQuery});
    `);
    assert.ok((await postIdentity('/drop-grant', oldChild)).ok());
    assert.equal(await mongoValue(directory, `db.apiTokens.countDocuments(${childQuery}) + db.apiHosts.countDocuments(${hostQuery})`), 2);
    await mongo(directory, `db.apiTokens.updateOne(${childQuery}, {$set:{owner:{grain:${JSON.stringify(row.owner.grain)},frontend:null}}})`);
    assert.ok((await postIdentity('/drop-grant', oldChild)).ok());
    assert.equal(await mongoValue(directory, `db.apiTokens.countDocuments(${childQuery})`), 1);
    await mongo(directory, `db.apiTokens.updateOne(${childQuery}, {$set:{owner:${JSON.stringify(row.owner)},revoked:true}})`);
    assert.ok((await postIdentity('/drop-grant', oldChild)).ok());
    assert.ok((await postIdentity('/drop-grant', oldChild)).ok());
    assert.equal(await mongoValue(directory, `db.apiTokens.countDocuments(${childQuery}) + db.apiHosts.countDocuments(${hostQuery})`), 0);
    const child = await identityCall('/save-claimed-object', '');
    assert.equal(await identityCall('/restore-claimed-object', child), value);
    assert.ok((await postIdentity('/drop-grant', token)).ok());
    assert.ok((await postIdentity('/restore-claimed-object', child)).status() >= 400);
    assert.ok((await postIdentity('/restore-claimed-object', token)).status() >= 400);
  } finally {
    process.kill(meteor, 'SIGCONT');
  }
  // Exercise supervisor and shell-hosted claims while Meteor is paused.
  const objectSource = randomBytes(32).toString('base64url');
  const unrestrictedVerifier = randomBytes(32).toString('base64url');
  const proofSource = randomBytes(32).toString('base64url');
  const verifierSource = randomBytes(32).toString('base64url');
  const identitySource = randomBytes(32).toString('base64url');
  await mongo(directory, `
    const grain = db.grains.findOne({_id:${JSON.stringify(grainId)}});
    const saved = db.apiTokens.findOne({grainId:grain._id,"objectId.appRef":{$exists:true}});
    db.users.insertOne({_id:"powerbox-contact",type:"account",loginCredentials:[],profile:{name:"Powerbox Contact",handle:"contact",pronoun:"neutral",identicon:"ab".repeat(16)}});
    db.apiTokens.insertMany([
      {_id:${JSON.stringify(idOf(proofSource))},frontendRef:{verifiedEmail:{address:"proof@example.test",tabId:"746162",verifierId:"dmVyaWZpZXI="}},owner:{webkey:null}},
      {_id:${JSON.stringify(idOf(unrestrictedVerifier))},frontendRef:{emailVerifier:{id:"YW55"}},owner:{webkey:null}},
      {_id:${JSON.stringify(idOf(verifierSource))},frontendRef:{emailVerifier:{id:"dmVyaWZpZXI=",services:["email"]}},owner:{webkey:null}},
      {_id:${JSON.stringify(idOf(objectSource))},grainId:grain._id,objectId:saved.objectId,owner:{webkey:null}},
      {_id:${JSON.stringify(idOf(identitySource))},frontendRef:{identity:"powerbox-contact"},owner:{webkey:null}}
    ]);
  `);
  await page.reload();
  const button = requester.locator('#do-powerbox-request');
  await expect(button).toBeVisible();
  async function checkGrant(source, endpoint, expected, checkObjectSave = false, beforeRestore) {
    process.kill(meteor, 'SIGSTOP');
    try {
      const leaf = await seedRequestGrant(directory, mongo, page, source);
      const readGrant = (path = endpoint) => identityCall(path, leaf);
      assert.equal(await readGrant(), endpoint === '/accept-verifier' ? 'claimed' : expected);
      if (endpoint === '/accept-verifier' || endpoint === '/accept-email-proof' || endpoint === '/accept-identity' || checkObjectSave) {
        await mongo(directory, `if (db.apiTokens.deleteOne({_id:${JSON.stringify(idOf(leaf))}}).deletedCount !== 1) throw new Error("Missing claimed grant")`);
      }
      if (endpoint === '/accept-verifier') {
        assert.equal(await readGrant('/read-verifier'), expected);
        const saved = await identityCall('/save-verifier', '');
        assert.equal(await identityCall('/restore-verifier', saved), expected);
        const child = await identityCall('/save-verifier', '');
        assert.equal(await identityCall('/restore-verifier', child), expected);
        assert.ok((await postIdentity('/drop-grant', child)).ok());
        assert.ok((await postIdentity('/read-verifier', '')).status() >= 400);
        assert.ok((await postIdentity('/restore-verifier', child)).status() >= 400);
        assert.equal(await identityCall('/restore-verifier', saved), expected);
      }
      if (endpoint === '/accept-email-proof') {
        const saved = await readGrant('/save-email-proof');
        const row = await mongoValue(directory, `db.apiTokens.findOne({_id:${JSON.stringify(idOf(saved))}})`);
        assert.equal(row.parentToken, idOf(source));
        assert.equal(row.owner.grain.grainId, grainId);
        assert.ok((await postIdentity('/restore-email-proof', saved)).ok());
        const child = await identityCall('/save-email-proof', '');
        assert.ok((await postIdentity('/restore-email-proof', child)).ok());
        assert.ok((await postIdentity('/drop-grant', child)).ok());
        assert.ok((await postIdentity('/save-email-proof', '')).status() >= 400);
        assert.ok((await postIdentity('/restore-email-proof', child)).status() >= 400);
        assert.ok((await postIdentity('/restore-email-proof', saved)).ok());
      }
      if (checkObjectSave) {
        const saved = await readGrant('/save-claimed-object');
        assert.equal(await identityCall('/derive-claimed-object', ''), expected + ' child');
        const derived = await identityCall('/save-claimed-object', '');
        assert.equal(await identityCall('/restore-claimed-object', derived), expected + ' child');
        if (beforeRestore) await beforeRestore();
        assert.equal(await identityCall('/restore-claimed-object', saved), expected);
        const child = await identityCall('/save-claimed-object', '');
        assert.equal(await identityCall('/restore-claimed-object', child), expected);
        assert.equal(await mongoValue(directory, `db.apiTokens.findOne({_id:${JSON.stringify(idOf(child))}}).parentToken`), idOf(saved));
        await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(idOf(source))}},{$set:{revoked:true}})`);
        await expect.poll(async ()=>(await postIdentity('/held-object','')).status()).toBeGreaterThanOrEqual(400);
        assert.ok((await postIdentity('/restore-claimed-object',derived)).status() >= 400);
        assert.ok((await postIdentity('/save-claimed-object','')).status() >= 400);
        assert.ok((await postIdentity('/restore-claimed-object',child)).status() >= 400);
        await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(idOf(source))}},{$unset:{revoked:1}})`);
        assert.equal(await identityCall('/restore-claimed-object', child), expected);
        assert.ok((await postIdentity('/drop-grant', saved)).ok());
        assert.ok((await postIdentity('/restore-claimed-object',child)).status() >= 400);
      }
      if (endpoint === '/accept-identity') {
        const savedIdentity = await identityCall('/save-claimed-identity', '');
        const row = await mongoValue(directory, `db.apiTokens.findOne({_id:${JSON.stringify(idOf(savedIdentity))}})`);
        assert.equal(row.parentToken, idOf(source));
        assert.equal(row.owner.grain.grainId, grainId);
        const account = await mongoValue(directory, `db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId`);
        assert.deepEqual(row.requirements, [{permissionsHeld:{accountId:account, grainId, permissions:[]}}]);
        const contactId = randomBytes(32).toString('hex');
        // A revoked sharing token still records the ID this grain already knows.
        await mongo(directory, `db.apiTokens.insertOne({_id:'past-contact-access',grainId:${JSON.stringify(grainId)},revoked:true,owner:{user:{accountId:'powerbox-contact',identityId:${JSON.stringify(contactId)}}}})`);
        assert.equal(await identityCall('/held-identity-id', ''), contactId);
        assert.equal(await identityCall('/restore-session-identity', savedIdentity), expected);
        assert.equal(await identityCall('/held-identity-id', ''), contactId);
        await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(idOf(source))}},{$set:{revoked:true}})`);
        assert.ok((await postIdentity('/held-identity-id', '')).status() >= 400);
        assert.ok((await postIdentity('/held-identity', '')).status() >= 400);
        assert.ok((await postIdentity('/save-claimed-identity', '')).status() >= 400);
        const denied = await postIdentity('/restore-session-identity', savedIdentity);
        assert.ok(denied.status() >= 400);
      }
    } finally {
      process.kill(meteor, 'SIGCONT');
    }
  }

  const httpSource = randomBytes(32).toString('base64url');
  const bearer = randomBytes(24).toString('hex');
  const encrypted = encryptFixtureValue(httpSource, bearer);
  const received = [];
  const sockets = new Set();
  const compressed = gzipSync('{"powerbox":true}');
  const http = createServer(async (req, res) => {
    sockets.add(req.socket);
    received.push([req.method, req.url]);
    if (req.url === '/public/echo?scope=documents') {
      res.end(req.headers.authorization === undefined ? 'anonymous echo' : 'unexpected authorization');
    } else if (req.headers.authorization !== 'Bearer ' + bearer) {
      res.writeHead(403).end();
    } else if (req.method === 'HEAD' && req.url === '/api/metadata') {
      res.writeHead(200, {ETag:'"metadata"'}).end();
    } else if (req.method === 'GET' && req.url === '/api/redirect') {
      // A redirect must complete at the RPC boundary even if its HTTP body stays open.
      res.writeHead(307, {Location:'/next'});
      res.flushHeaders();
    } else {
      const chunks = [];
      for await (const chunk of req) chunks.push(chunk);
      const bytes = Buffer.concat(chunks);
      if (req.url === '/api/encoded' && req.headers['content-encoding'] === 'gzip'
          && req.headers['content-type'] === 'application/json' && bytes.equals(compressed)) {
        res.end('encoded ' + req.method);
      } else if (req.url === '/api/echo' && req.method === 'POST' && bytes.toString() === 'Powerbox HTTP') {
        res.end('authenticated echo');
      } else {
        res.writeHead(400).end();
      }
    }
  });
  http.keepAliveTimeout = 60000;
  await new Promise(resolve => http.listen(0,'127.0.0.1',resolve));
  try {
    await mongo(directory, `db.settings.updateOne({_id:'ipBlacklist'},[{$set:{originalPowerboxPolicy:'$value',value:'127.0.0.2/32'}}],{upsert:true});
      db.apiTokens.insertOne({_id:${JSON.stringify(idOf(httpSource))},owner:{webkey:null},frontendRef:{http:{
        url:'http://127.0.0.1:${http.address().port}/api',auth:{bearer:BinData(0,${JSON.stringify(encrypted)})}}}})`);
    await checkGrant(httpSource, '/accept-http', 'authenticated echo');
    process.kill(meteor, 'SIGSTOP');
    let saved;
    try {
      assert.equal(await identityCall('/http-post-gzip', compressed), 'encoded POST');
      assert.equal(await identityCall('/http-put-gzip', compressed), 'encoded PUT');
      assert.equal(await identityCall('/http-head', ''), 'metadata');
      assert.deepEqual(received, [
        ['POST','/api/echo'], ['POST','/api/encoded'], ['PUT','/api/encoded'],
        ['HEAD','/api/metadata'],
      ]);
      assert.equal(sockets.size, 1);
      saved = await identityCall('/save-http', '');
      await mongo(directory, `db.settings.updateOne({_id:'ipBlacklist'},{$set:{value:'127.0.0.0/8'}})`);
      assert.ok((await postIdentity('/held-http', '')).status() >= 400);
      assert.equal(received.length, 4);
      await mongo(directory, `db.settings.updateOne({_id:'ipBlacklist'},{$set:{value:'127.0.0.2/32'}})`);
      assert.equal(await identityCall('/http-redirect', ''), '/next');
      assert.deepEqual(received.slice(4), [['GET','/api/redirect']]);
      assert.equal(await identityCall('/restore-http', saved), 'authenticated echo');
      const child = await identityCall('/save-http', '');
      assert.equal(await identityCall('/restore-http', child), 'authenticated echo');
      assert.ok((await postIdentity('/drop-grant', saved)).ok());
      assert.ok((await postIdentity('/held-http', '')).status() >= 400);
      assert.ok((await postIdentity('/restore-http', child)).status() >= 400);
    } finally {
      process.kill(meteor, 'SIGCONT');
    }
    await checkGrant(httpSource, '/accept-http', 'authenticated echo');
    await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(idOf(httpSource))}},{$set:{revoked:true}})`);
    assert.ok((await postIdentity('/held-http', '')).status() >= 400);
    assert.ok((await postIdentity('/save-http', '')).status() >= 400);
    assert.equal(received.length, 8);
    process.kill(meteor, 'SIGSTOP');
    try {
      await button.evaluate(() => {
        window.newHttpGrant = sendRpc('powerboxRequest', {query:['EAZQAQEAABEBF1EEAQH_x80lxnnjecgAAAA']});
      });
      await chooser.getByRole('button', {name:'Connect to a URL'}).click();
      await chooser.getByLabel('URL', {exact:true}).fill(`http://127.0.0.1:${http.address().port}/api#${bearer}`);
      await chooser.getByRole('button', {name:'Allow connection'}).click();
      const grant = await button.evaluate(() => window.newHttpGrant);
      assert.ok(grant.descriptor);
      const row = await mongoValue(directory, `db.apiTokens.findOne({_id:${JSON.stringify(idOf(grant.token))}},{"owner":1,"frontendRef.http.url":1,authType:{$type:"$frontendRef.http.auth.bearer"}})`);
      assert.equal(row.owner.clientPowerboxRequest.grainId, grainId);
      assert.equal(row.frontendRef.http.url, `http://127.0.0.1:${http.address().port}/api`);
      assert.equal(row.authType, 'binData');
      assert.equal(await identityCall('/accept-http', grant.token), 'authenticated echo');
      const root = await identityCall('/save-http', '');
      assert.equal(await identityCall('/restore-http', root), 'authenticated echo');
      const publicGrant = randomBytes(32).toString('base64url');
      await mongo(directory, `db.apiTokens.insertOne({_id:${JSON.stringify(idOf(publicGrant))},
        owner:{grain:{grainId:${JSON.stringify(grainId)}}},frontendRef:{http:{
          url:'http://127.0.0.1:${http.address().port}/public?scope=documents',auth:{bearer:''}}}})`);
      assert.equal(await identityCall('/restore-http', publicGrant), 'anonymous echo');
      // ApiSession.PowerboxTag with canonicalUrl=https://example.test/api.
      await button.evaluate(() => {
        window.newHttpGrant = sendRpc('powerboxRequest', {query:['EA1QAQEAABEBF1EEAQH_x80lxnnjecgAQAMRCcoAAf9odHRwczovLwJleGFtcGxlLnRlc3QvYXBpAAA=']});
      });
      await chooser.getByRole('button',{name:'https://example.test/api',exact:true}).click();
      await chooser.getByRole('button',{name:'Allow connection'}).click();
      const fixed = await button.evaluate(() => window.newHttpGrant);
      const reference = await mongoValue(directory,`db.apiTokens.findOne({_id:${JSON.stringify(idOf(fixed.token))}}).frontendRef.http`);
      assert.deepEqual(reference,{url:'https://example.test/api',auth:{none:null}});
      // Request IP capabilities without specifying an encryption mode.
      const adminId = await mongoValue(directory, `db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId`);
      for (const [query, title, ref] of [
        ['EAZQAQEAABEBF1EEAQH/QCAqemtXgqkAAAA=', 'Connect to the network', {ipNetwork:{encryption:{none:null}}}],
        ['EAZQAQEAABEBF1EEAQH/+tY+6W5QLOMAAAA=', 'Accept incoming network connections', {ipInterface:true}],
      ]) {
        await button.evaluate((_, query) => {
          window.networkGrant = sendRpc('powerboxRequest', {query:[query]});
        }, query);
        await chooser.getByRole('button',{name:title,exact:true}).click();
        await chooser.getByRole('button',{name:'Allow connection'}).click();
        const {token} = await button.evaluate(() => window.networkGrant);
        const grant = await mongoValue(directory, `db.apiTokens.findOne({_id:${JSON.stringify(idOf(token))}})`);
        assert.deepEqual(grant.frontendRef, ref);
        assert.equal(grant.owner.clientPowerboxRequest.grainId, grainId);
        assert.deepEqual(grant.requirements, [{userIsAdmin:adminId}]);
      }
      // Both payment interfaces should open without a Stripe or Meteor round trip.
      const billing = process.env.RUST_RECOVERY_CASE === 'powerbox';
      for (const [acceptor, query] of [[true,'EAZQAQEAABEBF1EEAQH/Edm7KYfjYtUAAAA='],[false,'EAZQAQEAABEBF1EEAQH/cO0kcTUsafkAAAA=']]) {
        await button.evaluate((_, query) => {
          window.paymentGrant = sendRpc('powerboxRequest',{query:[query]});
          window.paymentGrant.catch(()=>{});
        }, query);
        if (billing && acceptor) {
          await chooser.getByRole('button',{name:/Accept payments through/}).click();
          await chooser.getByLabel('Invoice sender name').fill('Example & Co.');
          await chooser.getByLabel('Invoice return address').fill('billing@example.test');
          await chooser.getByLabel('Invoice settings URL').fill('https://example.test/account');
          await chooser.getByRole('button',{name:'Allow app to accept payments'}).click();
          const {token} = await button.evaluate(() => window.paymentGrant);
          const grant = await mongoValue(directory, `db.apiTokens.findOne({_id:${JSON.stringify(idOf(token))}})`);
          assert.deepEqual(grant.frontendRef,{stripePaymentAcceptor:{acceptorTitle:'Example & Co.',returnAddress:'billing@example.test',settingsUrl:'https://example.test/account'}});
          assert.deepEqual(grant.requirements,[{userIsAdmin:adminId}]);
          assert.equal(grant.owner.clientPowerboxRequest.grainId,grainId);
        } else {
          await expect(chooser.getByText(billing ? 'Choose a saved payment card or add a new one in the main shell.' : 'No matching options.')).toBeVisible();
          await expect(chooser.getByRole('button',{name:'Choose payment card in main shell'})).toHaveCount(billing ? 1 : 0);
          await chooser.getByRole('button',{name:'Close request'}).click();
          await expect(chooser).toHaveCount(0);
        }
      }
      await checkHttpConsent(directory,page,button,chooser);

    } finally {
      process.kill(meteor, 'SIGCONT');
    }
  } finally {
    http.closeAllConnections();
    await new Promise(resolve => http.close(resolve));
    await mongo(directory, `db.settings.updateOne({_id:'ipBlacklist'},[{$set:{value:'$originalPowerboxPolicy'}},{$unset:'originalPowerboxPolicy'}])`);
  }

  const expectedText = 'Hosted Powerbox capability round trip';
  await checkGrant(objectSource, '/accept', expectedText, true);
  const sourceGrain = await mongoValue(directory,`db.grains.findOne({_id:${JSON.stringify(grainId)}},{appId:1,userId:1,title:1,identityId:1})`);
  await checkGrant(identitySource, '/accept-identity', 'Powerbox Contact');
  await checkGrant(verifierSource, '/accept-verifier', 'verifier');
  await checkGrant(proofSource, '/accept-email-proof', 'claimed');
  process.kill(meteor, 'SIGSTOP');
  try {
    const verify = tab => postIdentity('/verify-email-proof', tab);
    assert.equal(await identityCall('/verify-email-proof', 'tab'), 'proof@example.test');
    assert.ok((await verify('other')).status() >= 400);
    const proofId = JSON.stringify(idOf(proofSource));
    await mongo(directory, `db.apiTokens.updateOne({_id:${proofId}},{$set:{"frontendRef.verifiedEmail.verifierId":"different"}})`);
    assert.ok((await verify('tab')).status() >= 400);
    await mongo(directory, `db.apiTokens.updateOne({_id:${proofId}},{$set:{"frontendRef.verifiedEmail.verifierId":"dmVyaWZpZXI="}})`);
    assert.equal(await identityCall('/verify-email-proof', 'tab'), 'proof@example.test');
    await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(idOf(verifierSource))}},{$set:{revoked:true}})`);
    assert.ok((await postIdentity('/read-verifier', '')).status() >= 400);
  } finally {
    process.kill(meteor, 'SIGCONT');
  }

  await checkGrant(unrestrictedVerifier, '/accept-verifier', 'any');
  process.kill(meteor, 'SIGSTOP');
  try {
    assert.equal(await identityCall('/verify-email-proof', 'tab'), 'proof@example.test');
    assert.ok((await postIdentity('/verify-email-proof', 'other')).status() >= 400);
    await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(idOf(proofSource))}},{$set:{revoked:true}})`);
    assert.ok((await postIdentity('/verify-email-proof', 'tab')).status() >= 400);
  } finally {
    process.kill(meteor, 'SIGCONT');
  }

  const smtp = await smtpFixture({key:await readFile(join(directory,'recovery-key.pem')),cert:await readFile(join(directory,'recovery-cert.pem'))});
  const savedMail = await mongoValue(directory,'db.settings.find({_id:{$in:["emailToken","smtpConfig"]}}).toArray()');
  const address = 'powerbox-choice@example.test';
  process.kill(meteor, 'SIGSTOP');
  try {
    await mongo(directory, `db.settings.deleteMany({_id:{$in:["emailToken","smtpConfig"]}});db.settings.insertMany([
      {_id:"emailToken",value:true},{_id:"smtpConfig",value:{hostname:"127.0.0.1",port:${smtp.port},returnAddress:"sandstorm@example.test"}}])`);
    async function openQuery(query) {
      await button.evaluate((_,query) => {
        window.pendingGrant = sendRpc('powerboxRequest',{query}).then(result => result.token);
      },query);
    }
    const selectedToken=async()=>{
      await expect(chooser).toHaveCount(0);
      return button.evaluate(()=>window.pendingGrant);
    };
    const recipient = await page.context().browser().newPage({ignoreHTTPSErrors:true});
    try {
      await recipient.request.get(origin + '/auth/options');
      const signedIn = await recipient.request.post(origin + '/auth/native', {
        headers:{Origin:origin}, data:{operation:'dev',data:{name:'Dave'}},
      });
      assert.equal(signedIn.status(), 200);
      const account = await mongoValue(directory, `db.users.findOne({"loginCredentials.id":
        db.users.findOne({"services.dev.name":"Dave Dev User"})._id})._id`);
      await mongo(directory, `db.contacts.insertOne({ownerId:${JSON.stringify(sourceGrain.userId)},accountId:${JSON.stringify(account)}})`);
      await openQuery(['EAZQAQEAABEBF1EEAQH_GN1RqXqYhMAAAAA']);
      await chooser.getByRole('button', {name:/Dave/}).click();
      await chooser.getByRole('button', {name:'Share with person'}).click();
      assert.equal(await identityCall('/accept-identity', await selectedToken()), 'Dave Dev User');
      assert.equal(await mongoValue(directory, `db.apiTokens.countDocuments({grainId:${JSON.stringify(grainId)},
        "owner.user.accountId":${JSON.stringify(account)},"roleAssignment.allAccess":{$exists:true}})`), 1);
      const saved = await identityCall('/save-claimed-identity', '');
      assert.equal(await identityCall('/restore-session-identity', saved), 'Dave Dev User');

      await recipient.goto(origin + '/grains');
      await recipient.getByRole('checkbox', {name:'Select ' + sourceGrain.title, exact:true}).check();
      await recipient.getByRole('button', {name:'Move to Trash', exact:true}).click();
      await expect(recipient.getByText('1 grain moved to Trash.', {exact:true})).toBeVisible();
      assert.ok((await postIdentity('/restore-session-identity', saved)).status() >= 400);
      assert.equal(await identityCall('/session-identity-id', ''), sourceGrain.identityId);
    } finally {
      await recipient.close();
    }

    await openQuery(['EAZQAQEAABEBF1EEAQH__6kbncr3WNQAAAA']);
    await chooser.getByRole('button',{name:/Verify email addresses email$/}).click();
    await chooser.getByRole('button',{name:'Allow connection'}).click();
    const verifierToken=await selectedToken();
    assert.equal(await identityCall('/accept-verifier',verifierToken),'claimed');
    const verifierId=(await (await postIdentity('/read-verifier','')).body()).toString('base64');
    const compound=(await (await postIdentity('/email-query','')).body()).toString('base64url');
    const excluded=(await (await postIdentity('/exclude-email',address)).body()).toString('base64url');
    for (const fresh of [true, false]) {
      await openQuery([compound,compound]);
      await chooser.getByRole('button',{name:fresh ? 'Verify a new email address' : address,exact:true}).click();
      if (fresh) {
        await chooser.getByLabel('Email address').fill(address);
        await chooser.getByRole('button',{name:'Send verification code'}).click();
        const input = chooser.getByLabel('Verification code for '+address);
        await expect(input).toBeVisible();
        assert.equal(smtp.messages.length, 1);
        const body = textBody(smtp.messages[0].raw);
        const code = body.trim().split(/\s+/).at(-1);
        assert.match(code, /^[a-zA-Z0-9]{12}$/);
        const loginDigest = createHash('sha256').update(code).digest('hex');
        assert.equal(await mongoValue(directory,`db.users.countDocuments({"services.email.email":${JSON.stringify(address)},"services.email.tokens.digest":${JSON.stringify(loginDigest)}})`),0);
        const verify = chooser.getByRole('button',{name:'Verify and connect'});
        await input.fill('incorrect');
        await verify.click();
        await expect(chooser.getByRole('alert')).toContainText('Invalid verification code');
        await input.fill(code);
        await verify.click();
      } else {
        await chooser.getByRole('button',{name:'Allow connection'}).click();
      }
      await expect(chooser).toHaveCount(0);
      const token = await button.evaluate(() => window.pendingGrant);
      assert.equal(await identityCall('/accept-email-proof', token), 'claimed');
      const proof = await mongoValue(directory, `db.apiTokens.findOne({_id:${JSON.stringify(idOf(token))}})`);
      assert.equal(proof.frontendRef.verifiedEmail.verifierId,verifierId);
      const tab = await mongoValue(directory, `db.sessions.findOne({_id:${JSON.stringify(proof.owner.clientPowerboxRequest.sessionId)}}).tabId`);
      assert.equal(await identityCall('/verify-email-proof', Buffer.from(tab,'hex')),address);
    }
    await openQuery([excluded, compound]);
    await expect(chooser.getByRole('button',{name:'Verify a new email address'})).toBeVisible();
    await expect(chooser.getByRole('button',{name:address,exact:true})).toHaveCount(0);
    await chooser.getByRole('button',{name:'Close request'}).click();
    await mongo(directory, `const user=db.users.findOne({_id:db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId});
      const c=db.users.findOne({"services.email.email":${JSON.stringify(address)}});
      if (!user.nonloginCredentials.some(x=>x.id===c._id)||user.loginCredentials.some(x=>x.id===c._id)||c.services.email.tokens.length) throw new Error("Incorrect Powerbox credential link");`);
  } finally {
    process.kill(meteor,'SIGCONT');
    await smtp.close();
    await mongo(directory,`db.settings.deleteMany({_id:{$in:["emailToken","smtpConfig"]}}); if (${savedMail.length}) db.settings.insertMany(${JSON.stringify(savedMail)});`);
  }

  // Forget the provider tab so its iframe cannot wake the provider during the cold claim.
  await page.evaluate(() => sessionStorage.clear());
  await page.goto(origin + '/apps/' + sourceGrain.appId);
  await page.getByRole('button',{name:'New grain',exact:true}).click();
  await page.getByLabel('Grain title').fill('Powerbox requester');
  await page.getByRole('button',{name:'Create grain',exact:true}).click();
  await page.waitForURL(/\/grain\/[^/]+$/);
  const secondId = new URL(page.url()).pathname.split('/')[2];
  assert.notEqual(secondId,grainId);
  await expect(button).toBeVisible();
  await checkGrant(objectSource, '/accept', expectedText);

  await serveProbe(page,'./grain-management-probe.ts','grain-management-probe.js');
  const stopProvider = async () => {
    const pid = await isolatedProcess(directory,'grain',grainId);
    await page.evaluate(async id => (await import('/grain-management-probe.js')).restart(id),grainId);
    await expect.poll(() => stat('/proc/'+pid).then(()=>false,e=>e.code==='ENOENT')).toBe(true);
    return pid;
  };
  // Keep the callback in the requester while changing only the provider.
  const wakeProvider = await page.context().newPage();
  try {
    const holdProviderCallback = async () => {
      await wakeProvider.goto(origin + '/grain/' + grainId);
      await expect(wakeProvider.frameLocator('.frame-stage iframe').locator('#do-powerbox-request')).toBeVisible();
      const providerOrigin = new URL(await wakeProvider.locator('.frame-stage iframe').getAttribute('src')).origin;
      assert.ok((await wakeProvider.request.post(providerOrigin + '/hold-wake-lock')).ok());
      const wake = await mongoValue(directory, `db.notifications.find({grainId:${JSON.stringify(grainId)},"text.defaultText":"Test wake lock"}).sort({timestamp:-1}).limit(1).next().ongoing`);
      await mongo(directory, `db.apiTokens.updateOne({_id:${JSON.stringify(idOf(wake))}},{$set:{owner:{grain:{grainId:${JSON.stringify(secondId)}}}}})`);
      const restored = await postIdentity('/restore-wake-callback', wake);
      assert.ok(restored.ok(), 'Restore live provider callback: ' + await restored.text());
      return wake;
    };
    const children = wake => mongoValue(directory, `db.apiTokens.countDocuments({parentToken:${JSON.stringify(idOf(wake))}})`);
    const wake = await holdProviderCallback();
    const child = await identityCall('/save-wake-callback', '');
    assert.ok((await postIdentity('/drop-grant', child)).ok());
    assert.ok(!(await postIdentity('/offer-wake-callback', '')).ok());
    assert.equal(await children(wake), 0);
    await mongo(directory, `db.grains.updateOne({_id:${JSON.stringify(grainId)}},{$set:{suspended:true}})`);
    try {
      assert.ok(!(await postIdentity('/cancel-wake-callback', '')).ok());
      assert.ok(!(await postIdentity('/save-wake-callback', '')).ok());
      assert.equal(await children(wake), 0);
    } finally {
      await mongo(directory, `db.grains.updateOne({_id:${JSON.stringify(grainId)}},{$unset:{suspended:1}})`);
    }
    assert.ok((await postIdentity('/drop-grant', wake)).ok());
    // Suspension can release the provider’s original app session and its wake handle.
    const stoppedWake = await holdProviderCallback();
    await stopProvider();
    assert.ok(!(await postIdentity('/save-wake-callback', '')).ok());
    assert.equal(await children(stoppedWake), 0);
    assert.ok((await postIdentity('/drop-grant', stoppedWake)).ok());
  } finally {
    await wakeProvider.close();
  }
  let stoppedBeforeRestore;
  await checkGrant(objectSource, '/accept', expectedText, true, async () => {
    stoppedBeforeRestore = await stopProvider();
  });
  assert.notEqual(await isolatedProcess(directory,'grain',grainId),stoppedBeforeRestore);
  // Interrupt the cleanup RPC after the app relinquishes its handle, then wait for the retry.
  await identityCall('/hold-wake-lock', '');
  const cleanupId = await mongoValue(directory, `db.notifications.findOne({grainId:${JSON.stringify(secondId)}, "text.defaultText":"Test wake lock"})._id`);
  const rustPid = await isolatedProcess(directory, 'rust');
  const grainLog = join(directory, 'var/sandstorm/grains', secondId, 'log');
  await identityCall('/schedule-wake-release', '');
  process.kill(rustPid, 'SIGSTOP');
  try {
    await expect.poll(async () => (await readFile(grainLog, 'utf8')).includes("Grain's backgrounding has been disabled")).toBe(true);
    // Recreate the durable state after supervisor acknowledgement but before job deletion.
    // The stopped shell cannot consume it until the replacement worker starts.
    await mongo(directory, `
      const notice = db.notifications.findOne({_id:${JSON.stringify(cleanupId)}});
      const token = db.apiTokens.findOne({_id:notice._id});
      db.rustShellWakeReleases.insertOne({_id:token._id,grain:notice.grainId,id:token.objectId.wakeLockNotification,token:notice.ongoing});
    `);
    assert.equal(await mongoValue(directory, `db.notifications.countDocuments({_id:${JSON.stringify(cleanupId)}})`), 1);
  } finally {
    process.kill(rustPid, 'SIGKILL');
  }
  await expect.poll(async () => (await readFile(grainLog, 'utf8')).includes('Retrying wake-lock cleanup')).toBe(true);
  await expect.poll(() => mongoValue(directory, `db.notifications.countDocuments({_id:${JSON.stringify(cleanupId)}}) + db.apiTokens.countDocuments({_id:${JSON.stringify(cleanupId)}})`),
    {timeout:30000, intervals:[250,500]}).toBe(0);
  await expect.poll(() => mongoValue(directory, `db.rustShellWakeReleases.countDocuments({_id:${JSON.stringify(cleanupId)}})`),
    {timeout:30000}).toBe(0);
  await page.evaluate(async id => { const probe=await import('/grain-management-probe.js'); await probe.trash(id); await probe.remove(id); },secondId);

}

async function verifyBrowserSetup(browser, directory, control) {
  const context = await browser.newContext({ignoreHTTPSErrors:true});
  try {
    const token = (await control('admin-token', '--quiet')).stdout.trim();
    assert.match(token, /^[0-9a-f]{40}$/);
    const page = await context.newPage();
    await page.goto(mainOrigin + '/setup/token/' + token);
    await expect(page).toHaveURL(mainOrigin + '/setup');
    await page.getByRole('button', {name:'Begin setup'}).click();
    await expect(page.getByRole('heading', {name:'Sign-in methods'})).toBeVisible();
    const options = {headers:{Origin:mainOrigin}};
    const sessions = () => mongoValue(directory, "db.setupSession.countDocuments({_id:'current-session'})");
    assert.equal(await sessions(), 1);
    const used = await context.request.post(mainOrigin+'/setup/redeem', {...options, data:{token}});
    assert.equal(used.status(),401);
    await page.getByLabel('Client ID').fill('setup-client');
    await page.getByLabel('Client secret').fill('setup-secret');
    await page.getByRole('button', {name:'Enable GitHub sign-in'}).click();
    await expect(page.getByRole('status')).toHaveText('GitHub sign-in enabled.');
    assert.equal(await mongoValue(directory, "db.meteor_accounts_loginServiceConfiguration.findOne({service:'github'}).clientId"), 'setup-client');
    await page.getByRole('link',{name:'Sign in to Sandstorm'}).click();
    await page.getByRole('button',{name:'Bob',exact:true}).click();
    const grant = page.getByRole('button',{name:/Grant administrator access to Bob/});
    await expect(grant).toBeVisible();
    const before = await (await context.request.post(mainOrigin+'/setup/status', options)).json();
    const account = JSON.stringify(before.account.id);
    assert.notEqual(await mongoValue(directory, '!!db.users.findOne({_id:'+account+'}).isAdmin'), true);
    const wrong = await context.request.post(mainOrigin+'/setup/claim', {...options,data:{account:'different'}});
    assert.equal(wrong.status(),401);
    const cookies = await context.cookies(mainOrigin);
    const denied = await context.request.post(mainOrigin+'/setup/claim',{headers:{Origin:'https://other.invalid'},data:{account:before.account.id}});
    assert.equal(denied.status(),403);
    await grant.click();
    await expect(page).toHaveURL(mainOrigin+'/account');
    assert.equal(await mongoValue(directory,'db.users.findOne({_id:'+account+'}).isAdmin'),true);
    assert.equal(await sessions(), 0);
    // Restoring the old cookie must not restore setup authority.
    await context.addCookies(cookies);
    assert.equal((await context.request.post(mainOrigin+'/setup/status', options)).status(),401);
  } finally { await context.close(); }
}

async function managedDnsFixture(directory, bundleRoot, keys) {
  const key = join(directory, 'dns-key.pem'),
    csr = join(directory, 'dns.csr');
  const cert = join(directory, 'dns-cert.pem'),
    extensions = join(directory, 'dns.cnf');
  await writeFile(
    extensions,
    'subjectAltName=IP:127.0.0.1\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n',
  );
  await exec('openssl', [
    'req',
    '-new',
    '-newkey',
    'rsa:2048',
    '-nodes',
    '-subj',
    '/CN=Managed DNS',
    '-keyout',
    key,
    '-out',
    csr,
  ]);
  await exec('openssl', [
    'x509',
    '-req',
    '-in',
    csr,
    '-CA',
    join(directory, 'recovery-cert.pem'),
    '-CAkey',
    join(directory, 'recovery-key.pem'),
    '-set_serial',
    '7',
    '-days',
    '1',
    '-extfile',
    extensions,
    '-out',
    cert,
  ]);
  const roots = join(bundleRoot, 'usr/lib/ssl');
  await mkdir(roots, { recursive: true });
  await writeFile(join(roots, 'cert.pem'), keys.certChain, { flag: 'wx' });
  const privateDir = join(directory, 'var/sandcats');
  await mkdir(privateDir, { recursive: true, mode: 0o700 });
  await writeFile(join(privateDir, 'id_rsa'), keys.key, { flag: 'wx', mode: 0o600 });
  const nonces = new Set();
  const acme = acmeFixture(directory);
  let updated = false,
    failure,
    origin;
  const server = httpsServer({ key: await readFile(key), cert: await readFile(cert) }, async (req, res) => {
    try {
      let body = '';
      for await (const chunk of req) body += chunk;
      if (req.url.startsWith('/acme/')) {
        await acme.handle(req,res,body,origin);
        return;
      }
      assert.equal(req.headers.authorization, 'Bearer fixture-webkey');
      assert.equal(req.headers['x-sandstorm-passthrough'], 'address');
      assert.equal(req.headers['x-sandstorm-app-sandhost'], 'cats');
      const nonce = req.headers['x-sandstorm-app-sandhost-nonce'];
      assert.ok(!nonces.has(nonce));
      nonces.add(nonce);
      const timestamp = req.headers['x-sandstorm-app-sandhost-timestamp'];
      assert.ok(Math.abs(Date.now() - Number(timestamp)) < 300_000);
      const signed = [
        'sandhost-v1',
        origin,
        'POST',
        req.url,
        timestamp,
        nonce,
        createHash('sha256').update(body).digest('base64url'),
      ].join('\n');
      assert.ok(
        verify(
          'RSA-SHA256',
          Buffer.from(signed),
          createPublicKey(keys.key),
          Buffer.from(req.headers['x-sandstorm-app-sandhost-signature'], 'base64url'),
        ),
      );
      const fields = new URLSearchParams(body);
      assert.equal(fields.get('rawHostname'), 'local');
      if (req.url === '/set-address-mode') {
        assert.equal(fields.get('addressMode'), 'explicit');
        assert.equal(fields.get('ipAddress'), '100.64.1.2');
        updated = true;
      } else if (req.url === '/acme-challenge') {
        const value = fields.get('value');
        assert.match(value,/^[A-Za-z0-9_-]{43}$/);
        if (fields.get('action') === 'remove') assert.ok(acme.txt.delete(value));
        else acme.txt.add(value);
      } else {
        assert.equal(req.url, '/status');
      }
      res.end(
        JSON.stringify({
          hostname: 'local.sandstorm.io',
          publication: 'synced',
          addressMode: updated ? 'explicit' : 'observed',
          ipAddress: updated ? '100.64.1.2' : '8.8.8.8',
        }),
      );
    } catch (e) {
      failure = e;
      res.writeHead(403);
      res.end('{}');
    }
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  origin = 'https://127.0.0.1:' + server.address().port;
  await writeFile(join(privateDir, 'api-webkey'), origin + '/#fixture-webkey', { flag: 'wx', mode: 0o600 });
  await appendFile(
    join(directory, 'sandstorm.conf'),
    'SANDCATS_BASE_DOMAIN=sandstorm.io\nSANDCATS_BACKEND=sandhost\nSANDCATS_ADDRESS_MODE=explicit\nSANDCATS_IP_ADDRESS=100.64.1.2\n',
  );
  return {
    async register(control) {
      const args = ['create-acme-account', 'fixture@example.test', '--directory', origin + '/acme/directory'];
      await assert.rejects(control(...args), /accept/i);
      await control(...args, '--accept-terms');
      await assert.rejects(control('create-acme-account', 'fixture@example.test', '--accept-terms',
        '--directory', 'http://127.0.0.1/acme/directory'), /HTTPS/);
      // Compare only public coordinates across the test boundary.
      const account = await mongoValue(directory, `(() => { const a = db.settings.findOne({_id:'acmeAccount'}).value;
        return {kid:a.account.key.kid,x:a.key.x,y:a.key.y,hasSecret:a.key.d.length === 43}; })()`);
      assert.deepEqual(account, {kid:origin+'/acme/account/1',x:acme.key.x,y:acme.key.y,hasSecret:true});
    },
    async registerInBrowser(page) {
      await page.goto(mainOrigin + '/login');
      await page.getByRole('button', {name:'Alice (admin)', exact:true}).click();
      await expect(page.locator('.account-name')).toHaveText(/Alice/);
      await page.goto(mainOrigin + '/admin/certificates');
      await expect(page.getByText('DNS is managed by Sandcats (sandstorm.io).')).toBeVisible();
      await expect(page.getByRole('button', {name:'Forget DNS provider'})).toHaveCount(0);
      await page.getByRole('button', {name:'Forget ACME account'}).click();
      await expect(page.getByText('No ACME account configured.')).toBeVisible();
      const directoryUrl = origin + '/acme/directory';
      const previousKey = acme.key.x;
      await page.getByLabel('ACME directory URL').fill(directoryUrl);
      await page.getByLabel('Contact email').fill('fixture@example.test');
      await page.getByRole('button', {name:'Review provider terms'}).click();
      await expect(page.getByRole('link', {name:'terms of service'})).toHaveAttribute('href', origin + '/acme/terms');
      assert.equal(acme.key.x, previousKey, 'terms lookup must not register an account');
      await page.getByRole('button', {name:'Agree and create account'}).click();
      await expect(page.getByRole('status').filter({hasText:'ACME account created.'})).toBeVisible();
      assert.notEqual(acme.key.x, previousKey);
      await page.reload();
      await expect(page.getByText(directoryUrl, {exact:true})).toBeVisible();
      await expect(page.getByText('fixture@example.test', {exact:true})).toBeVisible();
    },
    async renew(control, page) {
      try { await control('renew-certificate'); } catch (error) { throw failure || error; }
      assert.equal(acme.txt.size,0);
      assert.equal(new X509Certificate(acme.certificate).publicKey.asymmetricKeyType,'rsa');
      const issued = new X509Certificate(acme.certificate);
      const served = (servername = 'local.sandstorm.io') => new Promise((resolve,reject) => {
        const s=connectTls({host:'127.0.0.1',port:9443,servername,
          ca:keys.certChain},()=>{resolve(s.getPeerCertificate().fingerprint256);s.end();});
        s.on('error',reject);
      });
      await expect.poll(async()=>{try{return await served();}catch{return '';}}).toBe(issued.fingerprint256);

      // Install a valid certificate already in its renewal window. The Mongo change stream
      // should trigger another order and gateway rotation without a second CLI invocation.
      const utc = ms => new Date(ms).toISOString().replace(/[-:]/g,'').replace('T','').slice(0,14)+'Z';
      const now = Date.now();
      const customName = 'standalone.test';
      // "ca" supports explicit validity dates on Ubuntu 24.04's OpenSSL 3.0.
      const caConfig = join(directory, 'expiring-gateway.cnf');
      await writeFile(join(directory, 'expiring-index'), '');
      await writeFile(join(directory, 'expiring-serial'), '58\n');
      await writeFile(caConfig, `[ca]
default_ca = fixture
[fixture]
database = expiring-index
serial = expiring-serial
new_certs_dir = .
certificate = recovery-cert.pem
private_key = recovery-key.pem
default_md = sha256
policy = subject
x509_extensions = leaf
[subject]
commonName = supplied
[leaf]
subjectAltName = DNS:local.sandstorm.io,DNS:*.local.sandstorm.io,DNS:${customName}
basicConstraints = CA:FALSE
extendedKeyUsage = serverAuth
`);
      acme.addVerifiedName(customName);
      const {stdout: expiring} = await exec('openssl', ['ca', '-batch', '-notext',
        '-config', caConfig, '-in', csr, '-startdate', utc(now-10*86400000),
        '-enddate', utc(now+86400000)], {cwd:directory});
      const fixtureKey = await readFile(key,'utf8');
      await mongo(directory,`db.settings.updateOne({_id:'tlsKeys'},{$set:{value:${JSON.stringify({key:fixtureKey,certChain:expiring})}}})`);
      await expect.poll(()=>acme.orders,{timeout:30000}).toBe(2);
      await expect.poll(async()=>{
        if(failure) throw failure;
        if(!acme.certificate) return false;
        try { return (await served()) === new X509Certificate(acme.certificate).fingerprint256; }
        catch { return false; }
      },{timeout:30000}).toBe(true);
      await expect.poll(()=>mongoValue(directory,"db.settings.findOne({_id:'tlsStatus'}).value.currentlyRenewing")).toBe(false);
      // Exercise the browser capability against the same CA and signed managed-DNS fixture.
      await page.getByRole('button', {name:'Fetch certificate now'}).click();
      await expect(page.getByRole('status').filter({hasText:'Certificate renewed.'})).toBeVisible({timeout:60000});
      if (failure) throw failure;
      assert.equal(acme.orders, 3);
      assert.equal(acme.txt.size, 0);
      const browserIssued = new X509Certificate(acme.certificate);
      await expect.poll(() => served(), {timeout:30000}).toBe(browserIssued.fingerprint256);
      assert.equal(await served(customName), browserIssued.fingerprint256);
      const expires = await page.evaluate(end => new Date(end).toLocaleString(), Date.parse(browserIssued.validTo));
      await expect(page.getByText('Expires', {exact:true}).locator('+ dd')).toHaveText(expires, {timeout:30000});
      const previous = await served();
      acme.rejectNextCertificate();
      await assert.rejects(control('renew-certificate'), /invalid TLS certificate/i);
      assert.equal(await served(),previous);
      assert.equal(acme.txt.size,0);
    },
    async verify() {
      await expect
        .poll(
          () => {
            if (failure) throw failure;
            return updated;
          },
          { timeout: 30000 },
        )
        .toBe(true);
    },
    close() {
      server.closeAllConnections();
      server.close();
    },
  };
}

async function verifyGrainDebugLog(directory, page, grainId) {
  await isolated(directory);
  assert.match(grainId, /^[a-zA-Z0-9_-]+$/);
  await page.goto(origin + '/grain/' + grainId);
  await expect(page.frameLocator('.frame-stage iframe').getByRole('heading', {name:'Test App'}))
    .toBeVisible({timeout:30000});
  await isolatedProcess(directory, 'grain', grainId);
  const path = join(directory, 'var/sandstorm/grains', grainId, 'log');
  assert.match(await readFile(path, 'utf8'), /SANDSTORM SUPERVISOR/);
  const marker = 'grain-debug-log-' + randomBytes(16).toString('hex');
  await appendFile(path, marker + '\n');

  // Accept finite backlogs and streaming responses without waiting for a live
  // stream to close. Keep log contents out of assertion diagnostics.
  const endpoint = '/api/grains/' + grainId + '/log';
  const read = credentials => page.evaluate(async ({endpoint, marker, credentials}) => {
    const response = await fetch(endpoint, {credentials, cache:'no-store', signal:AbortSignal.timeout(10000)});
    const reader = response.body.getReader();
    const decoder = new TextDecoder();
    let tail = '';
    try {
      for (;;) {
        const {done, value} = await reader.read();
        if (done) break;
        tail += decoder.decode(value, {stream:true});
        if (tail.includes(marker)) return {status:response.status, marker:true};
        tail = tail.slice(-marker.length);
      }
      return {status:response.status, marker:false};
    } finally {
      await reader.cancel();
    }
  }, {endpoint, marker, credentials});
  const owner = await read('same-origin');
  const anonymous = await read('omit');

  assert.deepEqual(owner, {status:200, marker:true}, 'owner GET must serve the live grain backlog');
  assert.deepEqual(anonymous, {status:401, marker:false}, 'anonymous GET must be denied');
  const url = origin + endpoint;
  for (const headers of [{Origin:mainOrigin}, {'Sec-Fetch-Site':'same-site'}]) {
    assert.equal((await page.request.get(url, {headers, timeout:5000, maxRedirects:0})).status(),
      403, 'the owner cookie must not authorize a cross-origin or same-site subresource request');
  }
  assert.equal((await page.request.head(url, {timeout:5000, maxRedirects:0})).status(),
    405, 'HEAD must not open a grain log watcher');
  // Clicking inside the app dismisses the toolbar popover. Open the log
  // afterwards so the result can arrive in either the backlog or the stream.
  const passed = 'testSystemApi() passed.';
  assert.ok(!(await readFile(path, 'utf8')).includes(passed));
  await page.frameLocator('.frame-stage iframe').locator('#do-test-system-api').click();
  await page.getByRole('button', {name:'Open debug log'}).click();
  try {
    const pane = page.getByRole('region', {name:'Grain debug log'});
    await expect.poll(() => pane.evaluate((el, text) => el.textContent.includes(text), passed),
      {timeout:20000}).toBe(true);
    await expect.poll(() => pane.evaluate((el, text) => el.textContent.includes(text), marker))
      .toBe(true);
    const next = 'live-' + randomBytes(16).toString('hex');
    await appendFile(path, next + '\n');
    await expect.poll(() => pane.evaluate((el, text) => el.textContent.includes(text), next))
      .toBe(true);
  } finally {
    await page.getByRole('button', {name:'Close debug log'}).click();
  }

  // Use an independent owner login and a page without the shell's reconnect
  // machinery. EOF must come from the server while this reader remains attached.
  const initiating = await page.context().browser().newContext({ignoreHTTPSErrors:true});
  try {
    assert.equal((await initiating.request.get(origin + '/auth/options')).status(), 200);
    const login = await initiating.request.post(origin + '/auth/native', {
      headers:{Origin:origin}, data:{operation:'dev', data:{name:'Alice'}},
    });
    assert.equal(login.status(), 200);
    const cookie = async context => (await context.cookies(origin))
      .find(c => c.name === '__Host-sandstorm-rust-session')?.value;
    const token = await cookie(initiating);
    const original = await cookie(page.context());
    assert.ok(token && original && token !== original, 'revocation requires a distinct owner session');
    const key = createHash('sha256').update(token).digest('hex');
    const probe = await initiating.newPage();
    await probe.goto(origin + '/auth/options');
    const reader = await probe.evaluateHandle(async endpoint => {
      const response = await fetch(endpoint, {cache:'no-store', signal:AbortSignal.timeout(20000)});
      if (response.status !== 200) throw new Error('Owner stream returned HTTP ' + response.status);
      return response.body.getReader();
    }, endpoint);
    const attached = 'before-revocation-' + randomBytes(16).toString('hex');
    await appendFile(path, attached + '\n');
    assert.ok(await reader.evaluate(async (reader, marker) => {
      const decoder = new TextDecoder();
      let tail = '';
      for (;;) {
        const {done, value} = await reader.read();
        if (done) return false;
        tail += decoder.decode(value, {stream:true});
        if (tail.includes(marker)) return true;
        tail = tail.slice(-marker.length);
      }
    }, attached), 'initiating reader received fresh output');

    const removed = await mongoValue(directory,
      `db.rustShellLinkedSessions.deleteOne({_id:${JSON.stringify(key)},accountId:db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId}).deletedCount`);
    assert.equal(removed, 1, 'revoked exactly the initiating linked session');
    await reader.evaluate(async reader => { while (!(await reader.read()).done) {} });
    await reader.dispose();
    assert.equal((await initiating.request.get(origin + endpoint)).status(), 401);
    assert.deepEqual(await read('same-origin'), {status:200, marker:true}, 'original owner session still works');
  } finally {
    await initiating.close();
  }
}

async function configureSamlSigner(directory) {
  const spKeyFile = join(directory,'saml-sp-key.pem'), spCertFile = join(directory,'saml-sp.pem');
  await exec('openssl',['req','-new','-x509','-newkey','rsa:2048','-nodes','-days','1','-subj','/CN=Recovery SP','-keyout',spKeyFile,'-out',spCertFile]);
  const signing = {privateKey:await readFile(spKeyFile,'utf8'),certificate:await readFile(spCertFile,'utf8')};
  await mongo(directory,`db.rustShellSamlKeys.insertOne({_id:"signing",...${JSON.stringify(signing)}}); db.settings.updateOne({_id:"samlLogout"},{$set:{value:"https://idp.example.test/logout"}},{upsert:true});`);
  return signing;
}

export async function runRecovery(directory, bundle, grainId, meteorToken, keys) {
  await isolated(directory);
  assert.ok(bundle && meteorToken);
  if (recoveryCases.needsTestGrain(process.env.RUST_RECOVERY_CASE)) assert.ok(grainId);
  // Keep this disposable suite offline except for its explicitly hosted index fixture.
  await mongo(directory, `db.settings.updateOne({_id:'appUpdatesEnabled'},{$set:{value:false}},{upsert:true});`);
  const control = async (...args) => {
    if (['restart', 'update'].includes(args[0])) await closeMongo();
    return exec(join(directory,'sandstorm'),args,{timeout:120000});
  };
  await appendFile(join(directory,'sandstorm.conf'),`\nHTTPS_PORT=9443\nBASE_URL=${mainOrigin}\nWILDCARD_HOST=*.local.sandstorm.io:9443\nRUST_SHELL_PORT=9444\nRUST_SHELL_BIND_IP=127.0.0.1\n`);
  const testReferral = process.env.RUST_RECOVERY_CASE === 'guest-referral';
  if (testReferral || process.env.RUST_RECOVERY_CASE === 'powerbox') await appendFile(join(directory,'sandstorm.conf'), 'STRIPE_PUBLIC_KEY=pk_test_enabled\n');
  if (process.env.RUST_RECOVERY_CASE === 'outbound-network') {
    // Trust the fixture CA only inside this disposable installation.
    const bundleRoot=await realpath(join(directory,'latest'));
    assert.ok(bundleRoot.startsWith(directory+'/'));
    const trusted=join(bundleRoot,'usr/lib/ssl');
    await mkdir(trusted,{recursive:true});
    await writeFile(join(trusted,'cert.pem'),keys.certChain,{flag:'wx'});
  }
  const pin=createHash('sha256').update(new X509Certificate(keys.certChain).publicKey.export({type:'spki',format:'der'})).digest('base64');
  const browser=await chromium.launch({executablePath:process.env.CHROMIUM || '/usr/bin/chromium',headless:true,args:['--no-sandbox',`--ignore-certificate-errors-spki-list=${pin}`,
    '--host-resolver-rules=MAP local.sandstorm.io 127.0.0.1,MAP *.local.sandstorm.io 127.0.0.1,MAP standalone.test 127.0.0.1']});
  let page;
  let disabledNode, managedDns;
  try {
    const context=await browser.newContext({ignoreHTTPSErrors:true});
    if (process.env.RUST_RECOVERY_CASE === 'api-sessions') {
      await verifyApiSessions(directory, context, grainId, meteorToken, process.env.LAUNCH_URL);
      console.log('Verified API-session authorization on the Meteor-only gateway');
    }
    if (['rust-only','managed-dns','dev-mounts','roundcube','backend-restore','autoupdate','app-hooks','account-suspension'].includes(process.env.RUST_RECOVERY_CASE)) {
      const bundleRoot = await realpath(join(directory,'latest'));
      assert.ok(bundleRoot.startsWith(directory+'/'));
      if(process.env.RUST_RECOVERY_CASE==='managed-dns') managedDns=await managedDnsFixture(directory,bundleRoot,keys);
      if (process.env.RUST_RECOVERY_CASE === 'rust-only') {
        // Simulate an older installation with new-server work still pending.
        await mongo(directory, `
          db.users.dropIndex('services.oidc.id_1');
          db.users.createIndex({'services.oidc.id':1},{sparse:true});
          db.migrations.updateOne({_id:'new_server_migrations_applied'},{$set:{value:false}});`);
      }
      const node = join(bundleRoot,'bin/node');
      await rename(node,node+'.disabled');
      disabledNode = node;
      await appendFile(join(directory,'sandstorm.conf'), 'RUST_SHELL_ONLY=yes\n');
      await control('restart');
      await expect.poll(async () => {
        try { return (await context.request.get(mainOrigin+'/auth/options',{timeout:2000})).status(); } catch { return 0; }
      },{timeout:90000}).toBe(200);
      await isolatedProcess(directory,'meteor',undefined,0);
      if (process.env.RUST_RECOVERY_CASE === 'backend-restore') {
        page = await context.newPage();
        await verifyBackendRestore(directory, page);
        return;
      }
      if (process.env.RUST_RECOVERY_CASE === 'autoupdate') {
        page = await context.newPage();
        await verifyAutoupdate(directory, page);
        return;
      }
      if (process.env.RUST_RECOVERY_CASE === 'app-hooks') {
        page = await context.newPage();
        await verifyAppHooks(directory, page);
        return;
      }
      if (process.env.RUST_RECOVERY_CASE === 'account-suspension') {
        const {verifyAccountSuspension} = await import('./account-suspension.mjs');
        page = await context.newPage();
        await verifyAccountSuspension({page, origin:mainOrigin, directory, mongo, mongoValue, control});
        return;
      }
      if (process.env.RUST_RECOVERY_CASE === 'roundcube') {
        const {verifyRoundcube} = await import('./roundcube.mjs');
        page = await context.newPage();
        await verifyRoundcube(page, mainOrigin, directory, mongo, keys.certChain);
        return;
      }
      if (process.env.RUST_RECOVERY_CASE === 'dev-mounts') {
        const {verifyDevMountLifecycle} = await import('./dev-mount-lifecycle.mjs');
        page = await context.newPage();
        await verifyDevMountLifecycle(directory, page, mainOrigin, mongoValue, isolatedProcess);
        return;
      }
      if(managedDns) {
        await managedDns.verify();
        await managedDns.register(control);
        page = await context.newPage();
        await managedDns.registerInBrowser(page);
        await managedDns.renew(control, page);
        console.log('Verified signed Sandhost updates, CLI and browser registration and renewal, and live certificate rotation with Node disabled');
        return;
      }
      page = await context.newPage();
      const oidcIndex = await mongoValue(directory, "db.users.getIndexes().find(i => i.name === 'services.oidc.id_1')");
      assert.deepEqual(oidcIndex.key, {'services.oidc.id':1});
      assert.equal(oidcIndex.sparse, true);
      assert.equal(oidcIndex.unique, true);
      assert.equal(await mongoValue(directory, "db.migrations.findOne({_id:'new_server_migrations_applied'}).value"), true);
      await verifyBrowserSetup(browser, directory, control);
      console.log('Verified single-use browser setup, provider configuration and promotion of the confirmed account');
      const alias = await context.request.get(origin+'/login',{maxRedirects:0});
      assert.equal(alias.status(),307);
      await page.goto(origin+'/login');
      await expect(page).toHaveURL(mainOrigin+'/login');
      await expect(page.getByRole('link',{name:'Use main shell sign-in'})).toHaveCount(0);
      await page.getByRole('button',{name:'Alice (admin)',exact:true}).click();
      await expect(page.locator('.account-name')).toHaveText(/Alice/);
      await expect(page.getByRole('link',{name:'Main shell',exact:true})).toHaveCount(0);
      await page.goto(mainOrigin+'/grain/'+grainId);
      const heading = page.frameLocator('.frame-stage iframe').getByRole('heading',{name:'Test App'});
      await expect(heading).toBeVisible({timeout:30000});
      // Boot again with only the primary port configured.
      const configPath = join(directory,'sandstorm.conf');
      const config = await readFile(configPath,'utf8');
      await writeFile(configPath,config.replace(/^RUST_SHELL_PORT=.*$/gm,''));
      await control('restart');
      await expect.poll(async () => {
        try { return (await context.request.get(mainOrigin+'/healthz',{timeout:2000})).status(); } catch { return 0; }
      },{timeout:90000}).toBe(200);
      await page.reload();
      await expect(heading).toBeVisible({timeout:30000});
      await isolatedProcess(directory,'meteor',undefined,0);
      const publicId = 'recoverymailbox';
      await mongo(directory,`db.grains.updateOne({_id:${JSON.stringify(grainId)}},{$set:{publicId:${JSON.stringify(publicId)}}})`);
      const incoming = incomingMailFixture(keys.certChain);
      const message = {from:'sender@example.test',to:publicId+'@local.sandstorm.io',subject:'Incoming mail',
        text:'.First line',attachments:[{filename:'example.bin',content:Buffer.from('attachment contents')}]};
      try {
        const absent = 'absent@local.sandstorm.io';
        const mixed = await incoming.sendMail({...message, messageId:'<ordinary@example.test>',
          envelope:{from:message.from,to:[absent,message.to]}});
        assert.deepEqual(mixed.accepted,[message.to]);
        assert.deepEqual(mixed.rejected,[absent]);
        await incoming.sendMail({...message, messageId:'<bounce@example.test>', envelope:{from:'',to:message.to}});
        await assert.rejects(incoming.sendMail({...message,to:'absent@local.sandstorm.io'}),e=>e.responseCode===550);
        const chunk = Buffer.alloc(64*1024, 0x61);
        const oversized = Readable.from((async function* () {
          yield 'Subject: oversized\r\n\r\n';
          for (let i=0;i<1024;i++) yield chunk;
          yield '\r\n';
        })());
        await assert.rejects(incoming.sendMail({envelope:{from:message.from,to:message.to},raw:oversized}),
          e=>e.responseCode===552);
      } finally {
        incoming.close();
      }
      // SMTP can acknowledge durable receipt before the app has accepted delivery.
      const delivered = join(directory, 'var/sandstorm/grains', grainId, 'sandbox/delivered-mail');
      await expect.poll(async () => {
        const ids = (await readFile(delivered, 'utf8').catch(e => {
          if (e.code === 'ENOENT') return '';
          throw e;
        })).split('\n');
        return ids.includes('<ordinary@example.test>') && ids.includes('<bounce@example.test>');
      }, {timeout:30000}).toBe(true);
      console.log('Verified STARTTLS, MIME delivery to a grain, and rejection of unknown mailboxes');
      const standalone = 'https://standalone.test:9443';
      const secret = randomBytes(32).toString('hex');
      const hash = createHash('sha256').update(secret).digest('base64');
      await mongo(directory,`db.apiTokens.insertOne({_id:${JSON.stringify(hash)},grainId:${JSON.stringify(grainId)},accountId:db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId,roleAssignment:{allAccess:null},forSharing:true,owner:{webkey:null}});db.standaloneDomains.insertOne({_id:'standalone.test',token:${JSON.stringify(secret)}})`);
      console.log('Verified primary login and restart; opening custom domain as guest');
      await page.goto(standalone + '/');
      await expect(heading).toBeVisible({timeout:30000});
      assert.equal(new URL(page.url()).origin,standalone);
      assert.equal(await mongoValue(directory,`db.sessions.countDocuments({parentOrigin:${JSON.stringify(standalone)},userId:{$exists:false},hashedToken:${JSON.stringify(hash)}})`),1);
      console.log('Verified custom-domain guest iframe; starting identity delegation');
      const visitor = await browser.newContext({ignoreHTTPSErrors:true});
      page = await visitor.newPage();
      await page.goto(standalone + '/');
      await page.getByRole('link',{name:'Sign in',exact:true}).click();
      await page.getByRole('button',{name:'Alice (admin)',exact:true}).click();
      await expect(page.getByRole('heading',{name:'Share your Sandstorm identity?'})).toBeVisible();
      assert.equal(new URL(page.url()).origin,mainOrigin);
      await page.getByRole('button',{name:'Continue to grain'}).click();
      const visitorHeading = page.frameLocator('.frame-stage iframe').getByRole('heading',{name:'Test App'});
      await expect(visitorHeading).toBeVisible({timeout:30000});
      console.log('Verified consent and signed-in iframe');
      assert.equal(new URL(page.url()).origin,standalone);
      const owner = await mongoValue(directory,`db.grains.findOne({_id:${JSON.stringify(grainId)}}).userId`);
      assert.equal(await mongoValue(directory,`db.sessions.countDocuments({parentOrigin:${JSON.stringify(standalone)},userId:${JSON.stringify(owner)},hashedToken:${JSON.stringify(hash)}})`),1);
      // Use the same browser cookie jar for two outstanding consent pages.
      const begin = async path => {
        const tab = await visitor.newPage();
        await tab.goto(standalone+'/_sandstorm/viewer/login?path='+encodeURIComponent(path));
        await expect(tab.getByRole('heading',{name:'Share your Sandstorm identity?'})).toBeVisible();
        assert.equal(new URL(tab.url()).origin,mainOrigin);
        return tab;
      };
      const earlier = await begin('/first');
      const later = await begin('/second');
      for (const [tab,path] of [[later,'/second'],[earlier,'/first']]) {
        // Observe the redirect without opening an additional grain session on arrival.
        await tab.route(standalone+path, route => route.fulfill({contentType:'text/html',body:'Returned'}));
        const completed = tab.waitForResponse(r => r.url().startsWith(standalone+'/_sandstorm/viewer/complete?'));
        await tab.getByRole('button',{name:'Continue to grain'}).click();
        const exchange = await completed;
        assert.equal(exchange.status(),303);
        assert.equal(await exchange.headerValue('location'),standalone+path);
        await tab.close();
      }
      assert.equal(await mongoValue(directory,`db.sessions.countDocuments({parentOrigin:${JSON.stringify(standalone)},userId:${JSON.stringify(owner)}})`),0);
      await page.reload();
      await expect(visitorHeading).toBeVisible({timeout:30000});
      await page.getByRole('button',{name:'Sign out'}).click();
      await expect(page.getByRole('link',{name:'Sign in',exact:true})).toBeVisible();
      assert.equal(await mongoValue(directory,`db.sessions.countDocuments({parentOrigin:${JSON.stringify(standalone)},userId:${JSON.stringify(owner)}})`),0);
      await expect(visitorHeading).toBeVisible({timeout:30000});
      await page.goto(mainOrigin);
      await expect(page.locator('.account-name')).toHaveText(/Alice/);
      console.log('Verified primary shell restart and guest and signed-in custom-domain grain sessions without Meteor');
      return;
    }
    await control('restart');
    const ready=async()=>expect.poll(async()=>{
      try {return (await context.request.get(origin+'/auth/options',{timeout:2000})).status();} catch {return 0;}
    },{timeout:90000,intervals:[500,1000]}).toBe(200);
    await ready();
    page=await context.newPage();
    // The warm control also exercises platform services supplied by Meteor.
    await page.goto(mainOrigin);
    await page.waitForFunction(()=>globalThis.Meteor?.status?.().connected,{},{timeout:90000});
    await page.goto(origin+'/login');
    await page.getByRole('button',{name:'Alice (admin)',exact:true}).click();
    await expect(page.locator('.account-name')).toHaveText(/Alice/,{timeout:30000});
    const recoveryCase = process.env.RUST_RECOVERY_CASE;
    if (['cold-activity', 'scheduled-jobs', 'notifications'].includes(recoveryCase)) {
      const meteor = await isolatedProcess(directory);
      process.kill(meteor, 'SIGSTOP');
      try {
        if (recoveryCase === 'notifications') await verifyNotifications(directory, page, grainId);
        else if (recoveryCase === 'scheduled-jobs') await verifyScheduledJobs(directory, page, grainId);
        else await verifyColdScheduledActivity(directory, page, grainId);
      } finally { process.kill(meteor, 'SIGCONT'); }
      return;
    }
    if (recoveryCase === 'powerbox-query') {
      await verifyPowerboxQueries(directory, page, grainId);
      return;
    }
    if (recoveryCase === 'account-profile') {
      await verifyProfileInApp(page);
      return;
    }
    if (recoveryCase === 'backgrounding') {
      await verifyBackgrounding(page, grainId);
      return;
    }
    if (recoveryCase === 'grain-links') {
      await verifyGrainLinks(directory, browser, page, grainId);
      return;
    }
    if (recoveryCase === 'web-publishing') {
      await page.goto(origin + '/grain/' + grainId);
      const app = page.frameLocator('.frame-stage iframe');
      const address = app.locator('#public-address');
      await expect(address).toHaveText(/^https:\/\//, {timeout:30000});
      const url = await address.innerText();
      const id = await mongoValue(directory, `db.grains.findOne({_id:${JSON.stringify(grainId)}}).publicId`);
      assert.equal(url, mainOrigin.replace('local.sandstorm.io', id + '.local.sandstorm.io'));
      // A fresh visitor for each read excludes both owner cookies and cached responses.
      async function visit(url, expected) {
        const visitor = await browser.newPage({ignoreHTTPSErrors:true});
        try {
          await visitor.goto(url);
          await expect(visitor.locator('#result')).toHaveText(expected);
        } finally { await visitor.close(); }
      }
      await visit(url, 'Success');
      await app.locator('#shutdown').click();
      await expect(app.locator('#shutdown')).toHaveCount(0);
      await visit(url, 'Shutdown success');

      // Shutdown changed a file that the app preserves across restarts. Verify
      // both the downloaded archive and the restored app's independent copy.
      await page.getByRole('button', {name:'Download backup', exact:true}).click();
      const pending = page.waitForEvent('download');
      await page.getByRole('link', {name:'Download ZIP'}).click();
      const download = await pending;
      const zip = await download.path();
      assert.match(download.suggestedFilename(), /\.zip$/);
      assert.ok((await exec('unzip', ['-p', zip, 'metadata'], {encoding:'buffer'})).stdout.length);
      assert.match((await exec('unzip', ['-p', zip, 'data/www/index.html'])).stdout, /Shutdown success/);
      await page.goto(origin + '/grains');
      await page.getByRole('button', {name:'Restore backup', exact:true}).click();
      await page.locator('#backup-file').setInputFiles({
        name:'backup.zip', mimeType:'application/zip', buffer:await readFile(zip),
      });
      await page.getByRole('button', {name:'Restore', exact:true}).click();
      await page.waitForURL(/\/grain\/[^/]+$/);
      assert.notEqual(page.url(), origin + '/grain/' + grainId);
      const restored = page.frameLocator('.frame-stage iframe:visible').locator('#public-address');
      await expect(restored).toHaveText(/^https:\/\//, {timeout:30000});
      const restoredUrl = await restored.innerText();
      assert.notEqual(restoredUrl, url);
      await visit(restoredUrl, 'Shutdown success');
      return;
    }
    if (recoveryCase === 'login-providers') {
      await nativeLoginHandoff(directory, context, meteorToken);
      const source = createHash('sha256').update(meteorToken).digest('base64');
      const owner = await mongoValue(directory,`db.users.findOne({"services.resume.loginTokens.hashedToken":${JSON.stringify(source)}})._id`);
      const {dualShellCredentials} = await import('./dual-shell-credentials.mjs');
      await dualShellCredentials({directory, page, context, mainOrigin, native: owner, mongo, mongoValue});
      await configureSamlSigner(directory);
      const pid = await isolatedProcess(directory);
      process.kill(pid, 'SIGSTOP');
      try {
        await nativeProviderLogins(directory, context, page);
        await nativeEmailDelivery(directory, page, context, owner);
      } finally {
        process.kill(pid, 'SIGCONT');
      }
      return;
    }
    if (!recoveryCase || recoveryCase === 'api-sessions') {
      await verifyApiSessions(directory, context, grainId, meteorToken);
      console.log('Verified authenticated API sessions, WebSession fallback, and cached-session revocation');
      if (recoveryCase) return;
    }
    if (recoveryCase === 'collections-click') {
      await collectionsClick({page, origin, mainOrigin, meteorToken, mongoValue, isolatedProcess, directory});
      return;
    }
    if (recoveryCase === 'grain-debug-log') {
      const meteor = await isolatedProcess(directory);
      process.kill(meteor, 'SIGSTOP');
      try {
        await expect.poll(async () => /^State:\s+T\b/m.test(await readFile(`/proc/${meteor}/status`, 'utf8')))
          .toBe(true);
        await verifyGrainDebugLog(directory, page, grainId);
      } finally {
        process.kill(meteor, 'SIGCONT');
      }
      console.log('Verified owner grain log backlog, live output, admission checks and closure on session revocation with Meteor paused');
      return;
    }
    if (recoveryCase === 'inbound-network') {
      await inboundNetwork(directory,page,grainId);
      console.log('Verified inbound TCP/UDP and listener cleanup on release, restart and demotion');
      return;
    }
    if (recoveryCase === 'outbound-network') {
      await outboundNetwork(directory,page,grainId);
      console.log('Verified outbound TCP, TLS, saved grants and admin demotion with Meteor paused');
      return;
    }
    if (!recoveryCase || recoveryCase === 'powerbox' || recoveryCase === 'powerbox-disabled-billing') {
      await hostedPowerbox(directory, page, grainId, meteorToken);
      console.log('Verified native hosted Powerbox provider, fulfillment and requester claim');
      if (recoveryCase === 'powerbox-disabled-billing') return;
    }
    if (testReferral || recoveryCase === 'powerbox') {
      await verifyGuestReferral(directory, browser, grainId);
      console.log('Verified anonymous sharing referral credit with Meteor paused');
      return;
    }
    await coldOwnerOpen(directory, page, grainId);
    console.log('Verified cold owner open, first response, app interaction and close with Meteor paused');
    if (recoveryCase === 'cold-owner-open') return;
    await recipientListOpen(directory, browser, grainId, page);
    await verifyDiscoveryRestart(directory, context);
    console.log('Verified native recipient sessions and sharing with Meteor paused, downstream app permissions and revocation');
    const cookie=()=>context.cookies().then(cookies=>cookies.find(c=>c.name==='__Host-sandstorm-rust-session')?.value);
    const login=await cookie();assert.ok(login);
    await page.goto(origin+'/grain/'+grainId);
    const app=()=>page.frameLocator('iframe').locator('#do-test-system-api');
    await app().waitFor({timeout:30000});
    await page.getByRole('button',{name:'Download backup',exact:true}).click();
    const backupDialog=page.getByRole('dialog',{name:'Download backup',exact:true});
    const downloadLink=backupDialog.getByRole('link',{name:'Download ZIP',exact:true});
    await downloadLink.waitFor({timeout:90000});
    const downloadUrl=new URL(await downloadLink.getAttribute('href'),origin).href;
    assert.equal(new URL(downloadUrl).origin,origin);
    const backupId = new URL(downloadUrl).pathname.split('/').pop();
    assert.equal((await context.request.get(mainOrigin+'/downloadBackup/'+backupId)).status(),404);
    assert.equal((await context.request.post(mainOrigin+'/uploadBackup/'+backupId,{data:'overwrite'})).status(),403);
    const downloadEvent=page.waitForEvent('download');
    await downloadLink.click();
    const download=await downloadEvent;
    const archive=await readFile(await download.path());
    assert.equal(archive.subarray(0,2).toString(),'PK');
    assert.match(download.suggestedFilename(),/\.zip$/);
    assert.equal((await context.request.get(downloadUrl)).status(),404);
    await app().waitFor();
    console.log('Verified installed Rust backup endpoint: ZIP download, one-use token, app session preserved');
    const legacy=await context.newPage();
    await legacy.goto(mainOrigin);
    await legacy.waitForFunction(()=>globalThis.Meteor?.loginWithToken);
    await legacy.evaluate(token=>new Promise((resolve,reject)=>Meteor.loginWithToken(token,error=>error?reject(error):resolve())),meteorToken);
    for (const bad of [{key:'invalid',certChain:'invalid'}, {key:'',certChain:''}]) {
      assert.equal(await legacy.evaluate(async keys => {
        try { await Meteor.callAsync('setTlsKeys',null,keys); return 'accepted'; }
        catch (error) { return error.error; }
      }, bad), 400, 'invalid uploaded keys rejected before persistence');
    }
    await legacy.evaluate(keys => Meteor.callAsync('setTlsKeys',null,keys), keys);

    await legacy.close();
    for (const action of ['restart','update']) {
      const previous=await page.locator('iframe').getAttribute('src');
      await app().evaluate((el, value) => { el.dataset.recovery = value; }, action);
      const lease = new URL(previous).searchParams.get('sessionid');
      const generation = () => mongoValue(directory, `db.sessions.findOne({_id:${JSON.stringify(lease)}})?.rustResumeGeneration ?? null`);
      const before = await generation();
      assert.ok(Number.isInteger(before));
      await control(...(action==='update'?['update',bundle]:['restart']));
      await ready();
      await expect.poll(async () => {
        return (await generation()) > before;
      }, {timeout:45000}).toBe(true);
      assert.equal(await cookie(),login,action+' preserves the login cookie');
      assert.equal(new URL(page.url()).pathname,'/grain/'+grainId);
      await expect(page.locator('.grain-view')).not.toHaveAttribute('inert');
      await expect(page.locator('iframe')).toHaveAttribute('src',previous);
      await expect(app()).toHaveAttribute('data-recovery',action);
      // A live legacy write proves the restarted Mongo observer reached the
      // existing Rust browser, rather than merely rendering a cached snapshot.
      // This tab supplies an independent test write. Authenticate it after the
      // restart so its DDP session has the current server's connection context.
      const mainPage = await context.newPage();
      await mainPage.goto(mainOrigin);
      await mainPage.waitForFunction(()=>globalThis.Meteor?.status?.().connected,{},{timeout:90000});
      await mainPage.evaluate(token=>new Promise((resolve,reject)=>Meteor.loginWithToken(token,error=>error?reject(error):resolve())),meteorToken);
      const title='Recovered after '+action;
      await mainPage.evaluate(({grainId,title})=>Meteor.callAsync('updateGrainTitle',grainId,title),{grainId,title});
      await mainPage.close();
      await expect(page.locator('.grain-title h2')).toHaveText(title);
      await page.getByRole('link',{name:'Grains',exact:true}).click();
      await expect(page.locator('.grain-name').filter({hasText:title})).toBeVisible();
      await page.locator('.grain-name').filter({hasText:title}).click();
      await app().waitFor();
      await page.reload();
      await app().waitFor({timeout:30000});
      assert.equal(await cookie(),login,'reload after '+action+' preserves login');
      console.log('Verified installed '+action+': login, retained grain frame, live list/title updates, reload');
    }
    const runningGrain = await isolatedProcess(directory, 'grain', grainId);
    await page.getByRole('button', {name:'Restart app',exact:true}).click();
    await expect.poll(async () => {
      try { return await isolatedProcess(directory, 'grain', grainId) !== runningGrain; }
      catch { return false; }
    }).toBe(true);
    await app().waitFor({timeout:30000});
    console.log('Verified native Restart app: new supervisor and working app iframe');
    await nativeRestores(directory, page, context, grainId);
    const metadata = await context.request.get(mainOrigin+'/_saml/config/default');
    assert.equal(metadata.status(),200);
    const descriptor = await metadata.text();
    assert.ok(!descriptor.includes('Location="'+origin+'/auth/saml/logout"'));
    const nativeSetup = await context.request.get(origin+'/auth/saml/metadata');
    assert.equal(nativeSetup.status(),200);
    const setupXml = await nativeSetup.text();
    assert.ok(setupXml.includes('Location="'+origin+'/auth/saml/callback"'));
    assert.ok(!setupXml.includes('Location="'+origin+'/auth/saml/logout"'));
    const signing = await configureSamlSigner(directory);
    const configured = await (await context.request.get(mainOrigin+'/_saml/config/default')).text();
    assert.ok(configured.includes('Location="'+origin+'/auth/saml/logout"') && configured.includes('ResponseLocation="'+origin+'/auth/saml/logout/response"'));
    assert.ok(configured.includes(signing.certificate.replace(/-----[^-]+-----|\s/g,'')));
    assert.ok(!configured.includes('PRIVATE KEY'));
    assert.ok(descriptor.includes('Location="'+origin+'/auth/saml/callback"'));
    assert.ok(descriptor.includes('Location="'+mainOrigin+'/_saml/validate/default"'));
    await nativeLoginHandoff(directory, context, meteorToken);
    await withoutMeteor(directory, page, context, grainId, login);
  } catch (error) {
    if (page) console.error('Recovery page:',await page.locator('body').innerText().catch(()=>'(unavailable)'));
    throw error;
  } finally {
    managedDns?.close();
    try {await browser.close();}
    finally {if (disabledNode) await rename(disabledNode+'.disabled',disabledNode);}
  }
}
