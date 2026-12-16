import assert from 'node:assert/strict';
import {expect} from '@playwright/test';
import {serveProbe} from './harness.mjs';
import {smtpFixture, textBody} from './smtp-harness.mjs';

async function verifyMemberDenied(page, origin) {
  const member = await page.context().browser().newPage({ignoreHTTPSErrors:true});
  try {
    await member.goto(origin + '/login');
    await member.getByRole('button', {name:'Bob', exact:true}).click();
    await expect(member.locator('.account-name')).toHaveText(/Bob/);
    await serveProbe(member, './admin-config-denial-probe.ts', 'member-probe.js');
    await member.evaluate(async () => {
      const probe = await import('/member-probe.js');
      await probe.verifySuspensionDenied('suspensionTarget');
    });
  } finally {
    await member.close();
  }
}

export async function verifyAccountSuspension({page, origin, directory, mongo, mongoValue, control}) {
  const run = script => mongo(directory, script);
  const read = expression => mongoValue(directory, expression);
  await page.goto(origin + '/login');
  await page.getByRole('button', {name:'Alice (admin)', exact:true}).click();
  await expect(page.locator('.account-name')).toHaveText(/Alice/);
  const admin = await read('db.users.findOne({type:"account",isAdmin:true},{"profile.name":1})');
  const smtp = await smtpFixture({});
  try {
    await run(`
      db.settings.updateOne({_id:'smtpConfig'},{$set:{value:{
        hostname:'127.0.0.1',port:${smtp.port},returnAddress:'no-reply@example.test'
      }}},{upsert:true});
      db.users.insertOne({_id:'operatorEmail',type:'credential',services:{email:{email:'operator@example.test'}}});
      db.users.updateOne({_id:'${admin._id}'},{$push:{nonloginCredentials:{id:'operatorEmail'}},
        $set:{primaryEmail:'operator@example.test'}});
      const resume = {loginTokens:[{when:new Date()}]};
      db.users.insertMany([
        {_id:'targetEmail',type:'credential',services:{email:{email:'target@example.test'},resume}},
        {_id:'suspensionTarget',type:'account',loginCredentials:[{id:'targetEmail'}],nonloginCredentials:[],
          profile:{name:'Suspension Target',handle:'target'},primaryEmail:'target@example.test',services:{resume}}
      ]);
      db.grains.insertOne({_id:'targetGrain',userId:'suspensionTarget',title:'Target grain',
        appId:'fixtureApp',packageId:'fixturePackage',appVersion:1});
      db.apiTokens.insertOne({_id:'targetShare',owner:{user:{accountId:'suspensionTarget'}},created:new Date()});
    `);
    const state = () => read(`(() => {
      const account = db.users.findOne({_id:'suspensionTarget'});
      const email = db.users.findOne({_id:'targetEmail'});
      return {
        account:account.suspended, email:email.suspended,
        grain:db.grains.findOne({_id:'targetGrain'}).suspended,
        share:db.apiTokens.findOne({_id:'targetShare'}).suspended,
        logins:[account,email].map(user => user.services.resume?.loginTokens?.length ?? 0)
      };
    })()`);
    await verifyMemberDenied(page, origin);
    assert.deepEqual(await state(), {logins:[1,1]});

    await run("db.users.updateOne({_id:'suspensionTarget'},{$set:{'payments.id':'fixture'}})");
    const detail = origin + '/admin/users/suspensionTarget';
    await page.goto(detail);
    const suspend = page.getByRole('button', {name:'Suspend account', exact:true});
    page.once('dialog', dialog => dialog.accept());
    await suspend.click();
    await expect(page.getByText(/Retire this account's billing relationship/)).toBeVisible();
    assert.deepEqual(await state(), {logins:[1,1]});
    await run("db.users.updateOne({_id:'suspensionTarget'},{$unset:{payments:1}})");

    page.once('dialog', dialog => dialog.accept());
    await page.getByRole('button', {name:'Schedule account deletion'}).click();
    await expect(page.getByText(/Eligible for deletion after/)).toBeVisible();
    await expect(page.getByText(/Deletion requested by/).getByRole('link'))
      .toHaveAttribute('href', '/admin/users/' + admin._id);
    const suspended = await state();
    const {timestamp} = suspended.account;
    assert.ok(Math.abs(Date.now() - Date.parse(timestamp)) < 60000);
    const stamp = {timestamp, admin:admin._id, accountId:'suspensionTarget'};
    assert.deepEqual(suspended, {
      account:{...stamp, willDelete:true}, email:stamp, grain:true, share:true, logins:[0,0]
    });
    await expect.poll(() => smtp.messages.length).toBe(1);
    const {raw} = smtp.messages[0];
    assert.match(raw, /^To: operator@example\.test\r?$/m);
    const body = textBody(raw);
    assert.ok(body.includes(admin.profile.name + ' has requested'));
    assert.ok(body.includes('target@example.test'));
    assert.ok(body.includes(detail));

    // The standalone worker scans at startup. Only the older account is due.
    await run(`
      db.users.updateOne({_id:'suspensionTarget'},{$set:{'suspended.timestamp':new Date(Date.now()-6*86400000)}});
      db.users.insertMany([
        {_id:'overdueEmail',type:'credential',services:{email:{email:'overdue@example.test'}}},
        {_id:'overdueAccount',type:'account',loginCredentials:[{id:'overdueEmail'}],
          suspended:{timestamp:new Date(Date.now()-8*86400000),willDelete:true}}
      ]);
    `);
    const overdue = () => read("db.users.countDocuments({_id:{$in:['overdueAccount','overdueEmail']}})");
    assert.equal(await overdue(), 2);
    await control('restart');
    await expect.poll(async () => {
      try { return (await page.request.get(origin + '/auth/options',{timeout:2000})).status(); }
      catch { return 0; }
    }, {timeout:90000}).toBe(200);
    await expect.poll(overdue, {timeout:30000}).toBe(0);
    await page.goto(detail);
    await page.getByRole('button', {name:'Cancel deletion and reactivate'}).click();
    await expect(suspend).toBeVisible();
    assert.deepEqual(await state(), {logins:[0,0]});
    await verifyVoluntaryDeletion(page, origin, run, read, smtp);
  } finally {
    await smtp.close();
  }
}

async function verifyVoluntaryDeletion(page, origin, run, read, smtp) {
  const member = await page.context().browser().newPage({ignoreHTTPSErrors:true});
  try {
    const id = await read(`db.users.findOne({'loginCredentials.id':
      db.users.findOne({'services.dev.name':'Bob Dev User'})._id})._id`);
    await run(`
      db.users.insertOne({_id:'bobEmail',type:'credential',services:{email:{email:'bob@example.test'}}});
      db.users.updateOne({_id:'${id}'},{$push:{loginCredentials:{id:'bobEmail'}},
        $set:{primaryEmail:'bob@example.test'}});
    `);
    const login = async () => {
      await member.goto(origin + '/login');
      await member.getByRole('button', {name:'Bob', exact:true}).click();
      await expect(member.locator('.account-name')).toHaveText(/Bob/);
    };
    await login();
    await member.goto(origin + '/account');
    const start = member.getByRole('button', {name:'Delete my account', exact:true});
    const confirm = member.getByLabel('Type “delete my account” to confirm');
    const submit = member.getByRole('button', {name:'Schedule deletion', exact:true});
    const before = smtp.messages.length;
    await start.click();
    await expect(submit).toBeDisabled();
    await confirm.fill('delete my account');

    // A new organization rule must also apply to a form that was already open.
    await run(`db.settings.updateOne({_id:'organizationMembership'},
      {$set:{value:{emailToken:{enabled:true,domain:'example.test'}}}},{upsert:true})`);
    await submit.click();
    await expect(member.getByRole('alert')).toHaveText(/Organization members must ask an administrator/);
    await member.reload();
    await expect(member.getByRole('button', {name:'Log out all other sessions'})).toBeVisible();
    await expect(member.getByText('bob@example.test', {exact:false}).first()).toBeVisible();
    await expect(start).toHaveCount(0);
    assert.equal(smtp.messages.length, before);

    // An address used only for contact does not confer membership.
    await run(`db.users.updateOne({_id:'${id}'},{$pull:{loginCredentials:{id:'bobEmail'}},
      $push:{nonloginCredentials:{id:'bobEmail'}}})`);
    await member.reload();
    await start.click();
    await confirm.fill('DELETE MY ACCOUNT');
    await member.getByLabel(/Feedback for the server administrators/).fill('No longer needed.');
    await submit.click();
    await expect(member.getByRole('link', {name:'Sign in with Sandstorm'}).last()).toBeVisible();
    await expect(member.getByText(/Your account is scheduled for deletion/)).toBeVisible();
    const suspension = await read(`db.users.findOne({_id:'${id}'}).suspended`);
    assert.equal(suspension.voluntary, true);
    assert.equal(suspension.willDelete, true);
    assert.equal(suspension.admin, undefined);
    await expect.poll(() => smtp.messages.length).toBe(before + 2);
    const messages = smtp.messages.slice(before).map(message => message.raw);
    const user = messages.find(raw => /^To: bob@example\.test\r?$/m.test(raw));
    const admin = messages.find(raw => /^To: operator@example\.test\r?$/m.test(raw));
    assert.ok(user && admin);
    assert.match(textBody(user), /Sign in again .* within seven days to cancel deletion/);
    assert.doesNotMatch(textBody(user), /No longer needed/);
    assert.match(textBody(admin), /No longer needed/);
    assert.ok(textBody(admin).includes(origin + '/admin/users/' + id));

    await login();
    assert.equal(await read(`db.users.countDocuments({_id:{$in:['${id}','bobEmail']},
      suspended:{$exists:false}})`), 2);
  } finally {
    await member.close();
  }
}
