import { oauthEnabled, oauthProvider, startOAuth, finishOAuth, cancelOAuth } from "/imports/server/rust-shell-oauth";
import { startNativeSaml, finishNativeSaml, cancelNativeSaml, samlEnabled } from "/imports/server/accounts/saml/saml-server";
import { loginWithOAuth, loginWithSaml } from "/imports/server/rust-shell-auth";
import { Meteor } from "meteor/meteor";
import { Accounts } from "meteor/accounts-base";
import { SandstormDb } from "/imports/sandstorm-db/db";
import { globalDb } from "/imports/db-deprecated";
import { createAndEmailTokenForUser, verifyEmailCredentialForAccount } from "/imports/server/accounts/email-token/token-server";
import { rustUserPicture } from "/imports/server/rust-shell-users";

const fail = message => { throw new Meteor.Error(400, message); };

export async function rustAccount(accountId, operation, input, beforeWrite) {
  const account = await Meteor.users.findOneAsync(accountId);
  if (!account?.loginCredentials) throw new Meteor.Error(403, "Account unavailable.");
  let authorization, verifiedCredential;
  if (operation.startsWith('oauth')) oauthProvider(input.provider);
  const binding = 'link:'+accountId;
  if (operation === 'samlStart') {
    await beforeWrite(); authorization = await startNativeSaml(binding);
  } else if (operation === 'samlCancel') {
    cancelNativeSaml(binding,input.request);
  } else if (operation === 'samlFinish') {
    const credential = finishNativeSaml(binding,input.request);
    if (!credential) authorization = {pending:true,request:input.request};
    else await loginWithSaml(credential,async (id,check) => {
      await beforeWrite();
      check();
      verifiedCredential = await verifiedLink(accountId, id, true);
    });
  } else if (operation === 'oauthStart') {
    await beforeWrite(); authorization = await startOAuth(input.provider,binding);
  } else if (operation === 'oauthCancel') {
    await cancelOAuth(input.provider,binding,input.request);
  } else if (operation === 'oauthFinish') {
    const credential = await finishOAuth(input.provider,binding,input.request);
    if (!credential) authorization = {pending:true,request:input.request};
    else await loginWithOAuth(input.provider,credential,async (id,check) => {
      await beforeWrite();
      check();
      verifiedCredential = await verifiedLink(accountId, id, true);
    });
  } else if (operation === "sendEmail") {
    if (!Accounts.loginServices.email.isEnabled()) fail("Email login is disabled.");
    await beforeWrite();
    await createAndEmailTokenForUser(globalDb, input.email, {
      rootUrl: process.env.ROOT_URL, resumePath: "/account", linking: {allowLogin: input.allowLogin},
    }, accountId);
  } else if (operation === "verifyEmail") {
    if (!Accounts.loginServices.email.isEnabled()) fail("Email login is disabled.");
    const verified = await verifyEmailCredentialForAccount(accountId, input.email, input.code, beforeWrite);
    verifiedCredential = await verifiedLink(accountId, verified.credentialId, input.allowLogin);
  } else {
    fail("Unsupported account operation.");
  }
  if (verifiedCredential) return {verifiedCredential};
  const current = await Meteor.users.findOneAsync(accountId);
  const credentials = await Meteor.users.find({_id: {$in: SandstormDb.getUserCredentialIds(current)}}).fetchAsync();
  return {
    authorization, githubEnabled:oauthEnabled('github'), googleEnabled:oauthEnabled('google'), oidcEnabled:oauthEnabled('oidc'), samlEnabled:samlEnabled(),
    emailEnabled: !!Accounts.loginServices.email.isEnabled(),
    emails: await SandstormDb.getUserEmailsAsync(current),
    credentials: credentials.map(credential => ({id: credential._id,
      service: SandstormDb.getServiceName(credential), name: String(SandstormDb.getLoginId(credential)),
      pictureUrl: rustUserPicture(credential), login: current.loginCredentials.some(item => item.id === credential._id)})),
  };
}

// Returned only over the authenticated private bridge after provider verification.
// The browser never supplies or receives this credential authority.
async function verifiedLink(accountId, id, allowLogin) {
  const credential = await Meteor.users.findOneAsync(id);
  if (!credential?.profile || credential.loginCredentials) fail("Credential is unavailable.");
  const profile = {...credential.profile};
  await SandstormDb.fillInProfileDefaultsAsync(credential, profile);
  return {accountId, id, allowLogin, profile: {
    name:profile.name, handle:profile.handle, pronoun:profile.pronoun,
    identicon:profile.identicon, picture:profile.picture,
  }};
}
