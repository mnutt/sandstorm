// Invoked on the disposable installed server while both shells are online.
import assert from 'node:assert/strict';
import {createHash, randomUUID} from 'node:crypto';
import {serveProbe} from './harness.mjs';

export async function dualShellCredentials({directory, page, context, mainOrigin, native, mongo, mongoValue}) {
  const run = script => mongo(directory, script);
  const read = script => mongoValue(directory, script);
  const q = JSON.stringify;
  const account = 'fixture-' + randomUUID();
  const primary = account + '-primary';
  const rawToken = randomUUID();
  const hashed = createHash('sha256').update(rawToken).digest('base64');
  const ids = [account, primary];
  const emailSetting = await read('db.settings.findOne({_id:"emailToken"})');
  const legacy = await context.newPage();
  try {
    await run(`db.settings.updateOne({_id:'emailToken'},{$set:{value:true}},{upsert:true});
      db.users.insertMany([{_id:${q(account)},type:'account',signupKey:'devAccounts',profile:{name:'Fixture'},
        loginCredentials:[{id:${q(primary)}}],nonloginCredentials:[],
        services:{resume:{loginTokens:[{hashedToken:${q(hashed)},when:new Date()}]}}},
        {_id:${q(primary)},type:'credential',profile:{},services:{dev:{name:'Fixture'}}}]);`);
    await legacy.goto(mainOrigin);
    await legacy.waitForFunction(() => globalThis.Meteor?.loginWithToken);
    await legacy.evaluate(token => new Promise((resolve, reject) =>
      Meteor.loginWithToken(token, error => error ? reject(error) : resolve())), rawToken);
    await serveProbe(page, './account-probe.ts', 'dual-shell-credential-probe.js');
    for (const order of ['meteor-first', 'native-first', 'concurrent']) {
      const id = account + '-' + order;
      const email = id + '@example.test', code = randomUUID();
      const digest = createHash('sha256').update(code).digest('hex');
      ids.push(id);
      await run(`db.users.insertOne({_id:${q(id)},type:'credential',profile:{name:${q(email)}},
        services:{email:{email:${q(email)},tokens:[{algorithm:'sha-256-scoped-v1',
          purpose:{kind:'link',account:${q(native)},allowLogin:false},digest:${q(digest)},createdAt:new Date()}]}}});
        db.users.updateOne({_id:${q(account)}},{$push:{nonloginCredentials:{id:${q(id)}}}});`);
      const promote = () => legacy.evaluate(async id => {
        try { await Meteor.callAsync('setCredentialAllowsLogin', id, true); return true; }
        catch (error) { if (error.error !== 403) throw error; return false; }
      }, id);
      const attach = () => page.evaluate(async ({email,code}) =>
        (await import('/dual-shell-credential-probe.js')).verifyNonloginEmail(email,code), {email, code});
      let promoted, attached;
      if (order === 'meteor-first') { promoted = await promote(); attached = await attach(); assert.ok(promoted); }
      else if (order === 'native-first') { attached = await attach(); promoted = await promote(); assert.ok(attached); }
      else [promoted, attached] = await Promise.all([promote(), attach()]);
      assert.notEqual(promoted, attached, order);
      assert.deepEqual(await read(`[db.users.countDocuments({"loginCredentials.id":${q(id)}}),
        db.users.countDocuments({"nonloginCredentials.id":${q(id)}}),
        db.users.findOne({_id:${q(id)}}).services.email.tokens.length]`),
        promoted ? [1,0,1] : [0,2,0], order);
    }
    console.log('Verified Meteor DDP promotion and native account RPC nonlogin email attachment in both orders and concurrently');
  } finally {
    await legacy.close();
    await run(`db.users.updateOne({_id:${q(native)}},{$pull:{nonloginCredentials:{id:{$in:${q(ids)}}}}});
      db.users.deleteMany({_id:{$in:${q(ids)}}});`);
    if (emailSetting) await run(`db.settings.updateOne({_id:'emailToken'},{$set:{value:${q(emailSetting.value)}}})`);
    else await run(`db.settings.deleteOne({_id:'emailToken'})`);
  }
}
