import { selectionResult } from "./rust-shell-mutations.mjs";
import { OAuth } from "meteor/oauth";
import { oauthProvider, oauthEnabled, startOAuth, finishOAuth, cancelOAuth } from "/imports/server/rust-shell-oauth";
import { createAndEmailTokenForUser, linkEmailCredentialForAccount } from "/imports/server/accounts/email-token/token-server";
import { Accounts } from "meteor/accounts-base";
import { redeemPowerboxWebkey } from "/imports/server/powerbox-webkey";
import Crypto from "crypto";
import { Meteor } from "meteor/meteor";
import { check } from "meteor/check";
import { globalFrontendRefRegistry } from "/imports/server/frontend-ref";
import { queryPowerboxOptions, newPowerboxFrontendRef, fulfillPowerboxUiView } from "/imports/sandstorm-ui-powerbox/powerbox-server";
import { rustPowerboxGrain, rustGrainPowerboxContext, keepRustGrainSession, closeRustGrainSession } from "/imports/server/gateway-router";

const text = value => (typeof value === "string" ? value : value?.defaultText || "");
const fail = message => { throw new Meteor.Error(400, message); };
const includesPermissions = (roles, requested) => roles.filter(role =>
  requested.every((needed, index) => !needed || role.permissions?.[index]));
const displayRoles = roles => roles.map((role, index) => ({key:String(index),title:text(role.title),permissions:role.permissions,obsolete:role.obsolete})).filter(role => !role.obsolete);
function roleAssignment(key, roles) {
  if (key === "all") return {allAccess:null};
  if (!roles.some(role => role.key === key)) fail("Choose a valid permission role.");
  return {roleId:Number(key)};
}
const simpleTitles = {
  ipInterfacePowerboxCard: "Accept incoming network connections",
  ipNetworkPowerboxCard: "Connect to the network",
  emailVerifierPowerboxCard: "Verify email addresses",
};

// Private per-request state. The client chooses only keys from this server-held
// candidate set, never a provider session ID or an arbitrary frontendRef object.
export function rustPowerbox(db) {
  async function validate(handle) {
    return rustGrainPowerboxContext(db, handle.accountId, handle.sessionId);
  }
  async function removeResult(result, sessionId) {
    if (result?.token) await db.removeApiTokens({_id: Crypto.createHash("sha256").update(result.token).digest("base64"), "owner.clientPowerboxRequest.sessionId": sessionId});
  }
  async function providerResult(request) {
    if (!request.provider) return;
    const row = await db.collections.sessions.findOneAsync({_id:request.provider.sessionId, userId:request.parent.accountId});
    return row?.powerboxView?.fulfill;
  }
  async function selectOption(request, input, beforeWrite, markPublishing) {
    if (request.provider || request.result) throw new Meteor.Error(409, "This request already has a selection.");
    if (input.mode === "attachHosted") {
      const candidate = request.options.get(input.key);
      const grainId = candidate?.hostedObject && candidate.grainId;
      if (typeof grainId !== "string" || typeof input.sessionId !== "string") fail("Invalid hosted provider.");
      const row = await db.collections.sessions.findOneAsync({
        _id:input.sessionId, userId:request.parent.accountId, grainId, rustShellSession:true,
        "powerboxRequest.requestingSession":request.parent.sessionId,
        rustShellLeaseExpires:{$gt:Date.now()}, denied:{$exists:false}, rustPowerboxClosing:{$ne:true},
      }, {fields:{_id:1}});
      if (!row) fail("Provider session ended.");
      markPublishing();
      request.provider = {sessionId:row._id, accountId:request.parent.accountId, grainId, requester:request.parent.sessionId};
      await beforeWrite();
      return {status:"attached"};
    }
    if (input.mode === "webkey") {
      await validate(request.parent);
      const token = await redeemPowerboxWebkey(db, request.parent.accountId, request.parent.sessionId, input.url, beforeWrite, markPublishing);
      request.result = {token};
      return {status:"complete",token};
    }
    const option = request.options.get(input.key);
    if (!option) fail("Unknown Powerbox option.");
    await validate(request.parent);
    await beforeWrite();
    let oauthCredential;
    try {
      if (option.cardTemplate === 'httpOAuthPowerboxCard') {
        const provider = option.oauthServiceInfo.service;
        if (!['github','google'].includes(provider)) fail('Unsupported OAuth provider.');
        if (input.mode === 'oauthStart') {
          if (request.oauth) fail('Authorization is already in progress.');
          const binding = request.oauthBinding;
          markPublishing();
          const oauth = await startOAuth(provider,binding,option.oauthScopes.map(scope=>scope.name),{offline:true,browser:'link:'+request.sessionToken});
          if (request.closed) { await cancelOAuth(provider,binding,oauth.request); fail('Connection request ended.'); }
          request.oauth = {...oauth,provider,binding,key:input.key};
          return {status:'oauth',...oauth};
        }
        if (input.mode !== 'oauthFinish' || request.oauth?.key !== input.key) fail('Start authorization for this option first.');
        markPublishing();
        oauthCredential = await finishOAuth(provider,request.oauth.binding,request.oauth.request);
        if (!oauthCredential) return {status:'waiting'};
      }
      if (option.cardTemplate === "addNewVerifiedEmailPowerboxCard") {
        if (input.mode === "sendEmail") {
          if (request.email || typeof input.email !== "string" || !input.email.includes("@")) fail("Invalid verification request.");
          if (!Accounts.loginServices.email.isEnabled()) fail("Email login is disabled.");
          await beforeWrite();
          markPublishing();
          request.email = {key:input.key,address:input.email};
          await createAndEmailTokenForUser(db,input.email,{rootUrl:process.env.ROOT_URL,resumePath:"/account",linking:{allowLogin:false}},request.parent.accountId,request.oauthBinding);
          return {status:"email",address:input.email};
        }
        if (input.mode !== "verifyEmail" || request.email?.key !== input.key || typeof input.code !== "string" || !input.code) fail("Send a verification code first.");
        if (!Accounts.loginServices.email.isEnabled()) fail("Email login is disabled.");
        await linkEmailCredentialForAccount(db, request.parent.accountId, request.email.address, input.code, false, beforeWrite, request.oauthBinding, markPublishing);
      }
      if (option.grainId) {
        if (input.mode !== "view" || !option.uiView) fail("This grain cannot fulfill that request type.");
        const grain = await rustPowerboxGrain(db, request.parent.accountId, option.grainId);
        const role = roleAssignment(input.role, displayRoles(grain.cachedViewInfo?.roles || []));

        await beforeWrite();
        markPublishing();
        const result = await fulfillPowerboxUiView(db, request.parent.accountId, request.parent.sessionId,
          option.grainId, "selected via Powerbox", role, request.parent.grainId);
        request.result = {token:result.sturdyRef,descriptor:result.descriptor};
      } else {
        let ref = oauthCredential ? {http:{url:option.httpUrl,auth:{oauth:oauthCredential}}} : option.frontendRef;
        if (option.cardTemplate === 'identityPowerboxCard') {
          if (input.mode !== 'identity') fail('Choose permissions for this person first.');
          const session = await db.collections.sessions.findOneAsync(request.parent.sessionId);
          const roles = includesPermissions(displayRoles(session?.viewInfo?.roles || []), option.requestedPermissions || []);
          ref = {identity:{id:option.frontendRef.identity,roleAssignment:roleAssignment(input.role,roles)}};
        }
        if (option.cardTemplate === "addNewVerifiedEmailPowerboxCard") {
          ref = {verifiedEmail:{...option.frontendRef.verifiedEmail,address:request.email.address}};
        }
        if (option.cardTemplate === "httpArbitraryPowerboxCard") {
          if (input.mode !== "url" || typeof input.url !== "string") fail("Invalid URL.");
          let url;
          try { url = new URL(input.url); } catch { fail("Invalid URL."); }
          if (!["http:","https:"].includes(url.protocol)) fail("Use an HTTP or HTTPS URL.");
          ref = {http:{url:url.href,auth:{none:null}}};
        }
        await beforeWrite();
        markPublishing();
        const result = await newPowerboxFrontendRef(db, globalFrontendRefRegistry, request.parent.accountId, request.parent.sessionId, structuredClone(ref));
        request.result = {token:result.sturdyRef,descriptor:result.descriptor};
      }
      return {status:"complete",...request.result};
    } finally {
      // The driver consumes this credential. Clean it up if validation or the
      // receiving session fails before the exchange reaches the driver.
      if (oauthCredential) await OAuth.retrieveCredential(oauthCredential.credentialToken,oauthCredential.credentialSecret);
    }
  }

  const api = {
    async open(parent, input, beforeWrite, sessionToken) {
      check(input.query, [String]);
      await validate(parent);
      const options = await queryPowerboxOptions(db, globalFrontendRefRegistry, parent.accountId, input.query);
      const request = {parent, sessionToken, options:new Map(), provider:null, result:null, delivered:false,oauthBinding:'powerbox:'+parent.sessionId+':'+Crypto.randomBytes(32).toString('hex')};
      const candidates = [];
      const session = await db.collections.sessions.findOneAsync(parent.sessionId);
      const requesterRoles = displayRoles(session?.viewInfo?.roles || []);
      let legacy = false;
      for (const option of options) {
        let candidate;
        if (option.grainId) {
          candidate = {matchedGrain:option.grainId,uiView:!!option.uiView,hostedObject:!!option.hostedObject};
        } else if (option.cardTemplate === 'identityPowerboxCard') {
          const roles = includesPermissions(requesterRoles, option.requestedPermissions || []);
          candidate = {title:text(option.profile.name),detail:option.profile.handle || '',iconSrc:option.profile.pictureUrl,
            identity:true,roles:[...roles,{key:"all",title:"All my permissions"}]};
        } else if (option.cardTemplate === 'httpOAuthPowerboxCard' && ['github','google'].includes(option.oauthServiceInfo.service)) {
          candidate = {disabledReason:oauthEnabled(option.oauthServiceInfo.service) ? '' : 'An administrator must enable this sign-in provider before it can be used.',title:'Connect to '+oauthProvider(option.oauthServiceInfo.service).label,oauthProvider:option.oauthServiceInfo.service,detail:text(option.oauthScopes.map(scope=>scope.name).join(', '))};
        } else if (option.cardTemplate === "addNewVerifiedEmailPowerboxCard") {
          candidate = {title:"Verify a new email address",emailInput:true,disabledReason:Accounts.loginServices.email.isEnabled() ? "" : "An administrator must enable email sign-in before email verification can be used."};
        } else if (option.cardTemplate === "httpArbitraryPowerboxCard") {
          candidate = {title:"Connect to a URL",urlInput:true};
        } else if (option.frontendRef && !option.configureTemplate) {
          const title = simpleTitles[option.cardTemplate] || option.frontendRef.verifiedEmail?.address || option.frontendRef.http?.url;
          if (!title) { legacy = true; continue; }
          candidate = {title:text(title),detail: option.frontendRef.emailVerifier?.services?.join(", ") || ""};
        } else { legacy = true; continue; }
        const key = String(candidates.length);
        request.options.set(key, option);
        candidates.push({...candidate,key});
      }
      await beforeWrite();
      return {handle:request,view:{status:"choices",candidates,legacy,limited:false}};
    },
    async select(request, input, beforeWrite) {
      if (input.mode === 'nested') return {status:'nested',view:await api.nested(request,input,beforeWrite)};
      return selectionResult(markPublishing => selectOption(request, input, beforeWrite, markPublishing));
    },
    async nested(request,input,beforeWrite) {
      if (!request.provider || request.closed || request.delivered || typeof input.nestedRequest !== 'string' || !/^[a-f0-9]{64}$/.test(input.nestedRequest) ||
          !['begin','select','poll','cancel','acknowledge'].includes(input.nestedOperation)) fail('Invalid provider request.');
      if (input.nestedOperation === 'cancel') {
        if (request.nested?.id === input.nestedRequest) {
          const child = request.nested; child.closed = true;
          if (child.handle) await api.close(child.handle);
          if (request.nested === child) request.nested = null;
        }
        return {};
      }
      if (!input.nestedInput || typeof input.nestedInput !== 'object' || Array.isArray(input.nestedInput)) fail('Invalid provider input.');
      let child = request.nested;
      if (input.nestedOperation === 'begin') {
        if (child) fail('A provider connection request is already open.');
        child = {id:input.nestedRequest,handle:null}; request.nested = child;
      }
      if (!child || child.id !== input.nestedRequest) fail('Provider request ended.');
      const checkLive = async () => {
        await beforeWrite();
        if (request.closed || child.closed || request.nested !== child) fail('Provider request ended.');
        await keepRustGrainSession(db,request.provider);
      };
      try {
        await checkLive();
        let result;
        if (input.nestedOperation === 'begin') {
          const opened = await api.open(request.provider,input.nestedInput,checkLive,request.sessionToken);
          child.handle=opened.handle; result=opened.view;
        } else {
          if (!child.handle || (child.handle.delivered && !["acknowledge","poll"].includes(input.nestedOperation))) fail('Provider request ended.');
          result=await api[input.nestedOperation](child.handle,input.nestedInput,checkLive);
        }
        await checkLive();
        if (result.status === 'complete' && input.nestedOperation !== 'poll') child.handle.delivered=true;
        return result;
      } catch (error) {
        let op = input.nestedOperation;
        let args = input.nestedInput;
        while (op === "select" && args?.mode === "nested") {
          op = args.nestedOperation;
          args = args.nestedInput;
        }
        if (["poll", "acknowledge"].includes(op) && !child.closed && !request.closed) throw error;
        child.closed = true;
        if (child.handle) await api.close(child.handle);
        if (request.nested === child) request.nested=null;
        throw error;
      }
    },
    async poll(request) {
      await validate(request.parent);
      if (!request.provider) fail("No provider is open.");
      if (request.delivered && request.result) return {status:"complete", ...request.result};
      await keepRustGrainSession(db, request.provider);
      if (!request.result) {
        let wake;
        const result = new Promise(resolve => { wake = resolve; });
        request.wake = wake;
        const timer = setTimeout(wake, 8000);
        let handle;
        try {
          const observe = row => {
            if (row.powerboxView?.fulfill) wake(row.powerboxView.fulfill);
          };
          handle = await db.collections.sessions.find({ _id: request.provider.sessionId,
            userId: request.parent.accountId, "powerboxRequest.requestingSession": request.parent.sessionId },
              { fields: { "powerboxView.fulfill": 1 } }).observeAsync({ added: observe, changed: observe, removed: () => wake() });
          if (request.closed) wake();
          const received = await result;
          if (request.closed) fail("Connection request ended.");
          if (received) {
            await keepRustGrainSession(db, request.provider);
            if (request.closed) fail("Connection request ended.");
            request.result = received;
          }
        } finally {
          clearTimeout(timer);
          request.wake = null;
          await handle?.stop();
        }
      }
      return request.result ? {status:"complete",...request.result} : {status:"waiting"};
    },
    async acknowledge(request, input) {
      if (!request.provider || !request.result || request.result.token !== input.deliveredToken) fail("Unknown delivery.");
      if (!request.delivered) {
        await keepRustGrainSession(db, request.provider);
        if (request.closed) fail("Connection request ended.");
        request.delivered = true;
      }
      return {};
    },
    async close(request) {
      request.closed=true;
      request.wake?.();
      const child=request.nested;
      if (child?.handle) await api.close(child.handle);
      request.nested=null;
      if (request.oauth) await cancelOAuth(request.oauth.provider,request.oauth.binding,request.oauth.request);
      // Undelivered provider results must not survive cancellation. The requesting
      // session owns delivered tokens, which the existing gateway redeems/cleans up.
      if (request.provider) await db.collections.sessions.updateAsync({_id:request.provider.sessionId}, {$set:{rustPowerboxClosing:true}});
      if (request.provider && !request.result) {
        const result = await providerResult(request);
        request.result ??= result;
      }
      if (request.provider) await closeRustGrainSession(db, request.provider);
      if (!request.delivered) await removeResult(request.result, request.parent.sessionId);
    },
  };
  return api;
}
