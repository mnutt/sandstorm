import { selectionResult } from "../../../shell/imports/server/rust-shell-mutations.mjs";
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createHash } from 'node:crypto';
import { mkdtemp, rm, chmod, writeFile } from 'node:fs/promises';
import { availableParallelism, tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer as createViteServer } from 'vite';
import { createServer as httpServer } from 'node:http';
import { createServer as httpsServer } from 'node:https';
import { once, EventEmitter } from 'node:events';
import { chromium, expect } from '@playwright/test';
import { rpcSession, shellBinary, start, stop, serveProbe, availablePort, viewAllNotifications } from './harness.mjs';
import { httpsProxy } from './https-harness.mjs';
import { memorySessionStore } from '../../../shell/imports/server/rust-shell-session-store.mjs';
import { createRustShellBridge, bridgeHandler } from '../../../shell/imports/server/rust-shell-bridge-core.mjs';

const viteSmoke = 'Vite sign-in, private notifications, and reload';
const installWatch = 'Installation recovers from failed status watches and delayed actions';
const notices = 'Notification page clamp and delayed fallback navigation';

// Each workflow owns its browser, temporary directory and in-memory bridge.
const concurrency = Math.min(4, availableParallelism());
test('authenticated shell browser workflows', { concurrency }, async t => {
  const workflows = [
    'Workspace and Powerbox',
    'Recovery and revocation',
    'Sign-in, account and apps',
    'Grain management',
  ];
  await Promise.all([
    ...workflows.map(name => t.test(name, { timeout: 180000 }, () => runWorkflow(name))),
    ...[installWatch, notices, viteSmoke].map(name => t.test(name, { timeout: 60000 }, () => runWorkflow(name))),
  ]);
});

async function prefersDark(iframe) {
  return iframe.contentFrame().locator('body').evaluate(() => matchMedia('(prefers-color-scheme: dark)').matches);
}

async function checkMobileTabSwitcher(page, firstSession, secondSession) {
  await expect(page.locator('#shell-sidebar')).toHaveCount(0);
  const switchTabs = page.getByRole('button',{name:'Open tabs (2)'});
  await expect(switchTabs.locator('svg text')).toHaveText('2');
  await switchTabs.click();
  const tabs = page.getByRole('dialog',{name:'Open tabs'});
  await page.screenshot({path:'/tmp/sandstorm-rust-ui-tab-switcher.png'});
  const top = (await page.locator('header').boundingBox()).height;
  assert.deepEqual(await tabs.boundingBox(), {x:0,y:top,width:390,height:844-top});
  await expect(tabs.getByRole('heading')).toHaveCSS('font-size','14px');
  for (const selector of ['.switcher-heading', '.open-grains li.current']) {
    const row = tabs.locator(selector);
    const close = row.getByRole('button');
    await close.hover();
    const box = await close.boundingBox();
    const bounds = await row.boundingBox();
    assert.equal(box.y, bounds.y);
    assert.equal(box.height, bounds.height);
    await expect(close).toHaveCSS('border-top-width','0px');
    await expect(close).not.toHaveCSS('background-color','rgba(0, 0, 0, 0)');
  }
  await switchTabs.click();
  await expect(tabs).toBeHidden();
  await switchTabs.click();
  await expect(tabs.getByRole('link',{name:'Switch to Zebra shared'})).toHaveAttribute('aria-current','page');
  await expect(tabs.locator('.open-grains a img')).toHaveCount(2);
  await tabs.getByRole('link',{name:'Switch to Alice grain'}).click();
  await expect(tabs).toBeHidden();
  await expect(page.locator('iframe:visible')).toHaveAttribute('src',firstSession);
  const touch = await page.context().newCDPSession(page);
  async function swipe(from, to) {
    for (const [type,x] of [['touchStart',from],['touchMove',to],['touchEnd',null]]) {
      await touch.send('Input.dispatchTouchEvent',{type,touchPoints:x === null ? [] : [{x,y:22}]});
    }
  }
  await swipe(175,75);
  await expect(page.locator('iframe:visible')).toHaveAttribute('src',secondSession);
  await swipe(75,175);
  await expect(page.locator('iframe:visible')).toHaveAttribute('src',firstSession);
  const grainInput = page.frameLocator('iframe:visible').getByLabel('App state');
  await expect(grainInput).toHaveValue('background draft');
  await swipe(175,75);
  await expect(grainInput).toHaveValue('second draft');
  await touch.detach();
}

async function runWorkflow(name) {
  const started = performance.now();
  function progress(message) {
    const elapsed = ((performance.now() - started) / 1000).toFixed(1);
    console.log(`[${name} +${elapsed}s] ${message}`);
  }
  progress('Starting the bridge, Rust shell, and browser');
  const directory = await mkdtemp(join(tmpdir(), 'rust-shell-auth-'));
  const socket = join(directory, 'rust.sock');
  const bridgeSocket = join(directory, 'meteor.sock');
  let proxy, main, grainServer, bridgeServer, browser, rust, vite;
  let vitePort, context, page;
  let receivedFrames = 0;
  const liveGrains = new Set();
  const grainStates=new Map(), grainSessions=new Map();
  let restarts=0, backups=0;
  const firstBackup = Promise.withResolvers();
  let holdIdentity = false, releaseIdentity;
  const backupFiles = new Map();
  let managementFailure=false;
  let trashPageSize = 100;
  const responseReady = new Set(), responseEvents = new EventEmitter(), heldAssets = new Set();
  let stallAssets = false;
  const waitForResponse = async (handle, signal) => {
    if (!responseReady.has(handle)) await once(responseEvents, String(handle), {signal});
    return {loaded:true};
  };
  const releaseAssets = () => {stallAssets=false;for(const res of heldAssets)res.end('window.assetFinished=true;');heldAssets.clear();};
  let grainOrigin;
  let mainOrigin;
  let logoutMode = 'none';
  let serial = 0;
  let leaseClockOffset = 0;
  let renewals = 0;
  let templates = 0;
  const templateOptions = [];
  let uploadedPicture;
  const grainTitles = {};
  let creations = 0;
  let failCreation = false;
  let holdOpen = false;
  let releaseOpen;
  const fixtureAvatar = 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=';
  const users = { alice: { pictureUrl:fixtureAvatar, name: 'Alice', hash: 'alice-login', expires: Date.now() + 3600000 },
    bob: { name: 'Bob', hash: 'bob-login', expires: Date.now() + 3600000 } };
  const rows = new Map();
  const observers = new Map();
  let observationStarts = 0;
  const changed = () => { for (const notify of observers.keys()) notify(); };
  const add = (key, user, title) => { rows.set(key, { user, key, title, body: 'Shared notification',
    unread: true, ongoing: false, href: '', senderPictureUrl:fixtureAvatar, senderName: '<script>window.senderInjected = true</script>', timestamp: new Date().toISOString() }); changed(); };
  add('alice-real-id', 'alice', 'Alice notification');
  add('bob-real-id', 'bob', 'Bob notification');
  let failProfileRead = false;
  let activeMainAccount = 'alice';
  let bridgeOffline = false;
  const sessionStore = memorySessionStore();
  const profiles = {alice:{name:'Alice',handle:'alice',pronoun:'neutral'},bob:{name:'Bob',handle:'bob',pronoun:'neutral'}};
  const profileVersion = id => JSON.stringify(profiles[id]);
  const sharingGrants = [];
  let reportingAllowed = true;
  let shareCreations = 0;
  let providerComplete = false;
  let releaseProviderPoll;
  let holdProviderPoll = false;
  let failProviderReceipt = false;
  let providerAcks = 0;
  let pollsInFlight = 0;
  const nativeProviders = new Set();
  const installId = 'a'.repeat(32);
  const installPermissions = {canInstall:true,canUpload:true,installReason:'',uploadReason:''};
  const installState = {permissions:installPermissions,packageId:installId,status:'missing',appId:'test-app',title:'Install test app',description:'A verified package',version:'2.0',iconSrc:'',fingerprint:'test-key',progress:0,installed:false,newerInstalled:false,olderGrains:2};
  const installCalls = [];
  let denyInstall = true;
  let failInstallRead = false;
  let delayConfirm;
  const accountEmails = [{email:'alice@example.test',verified:true,primary:true},{email:'second@example.test',verified:true,primary:false}];
  const accountCredentials = [{id:'email-alice',service:'email',name:'alice@example.test',pictureUrl:fixtureAvatar,login:true}];
  const accountCalls = [];
  const oauthReady = {github:false,google:false,oidc:false,saml:false};
  const oauthUrl = provider => provider === 'saml' ? 'https://identity.example.test/saml?SAMLRequest=fixture' : provider === 'oidc' ? 'https://identity.example.test/authorize?state=fixture' : provider === 'google' ? 'https://accounts.google.com/o/oauth2/auth?state=fixture' : 'https://github.com/login/oauth/authorize?state=fixture';
  let grainSize = 5_000_000_000;
  let paginatedTotal = 101;
  let heldRead;
  let paginated = false, laterTitle = 'Older notification';
  let sessionGate;
  const bridgeOptions = {
    logoutDestination: async () => {
      if(logoutMode==='failure') throw new Error('private provider configuration detail');
      if(logoutMode==='unsafe') return 'javascript:alert(1)';
      if(logoutMode==='redirect') {
        await new Promise(resolve=>setTimeout(resolve,250));
        return 'https://idp.example/logout?SAMLRequest=fixture';
      }
      return null;
    },
    nativeAuth: async (operation,data) => {
      if(operation.startsWith('saml')) {operation=operation.replace('saml','oauth');data={...data,provider:'saml'};}
      if (operation === 'options') return {dev:true,email:false,ldap:false,github:true,google:true,oidc:true,saml:true};
      if (operation === 'oauthStart') {oauthReady[data.provider]=false;return {request:'a'.repeat(64),url:oauthUrl(data.provider)};}
      if (operation === 'oauthFinish') return oauthReady[data.provider] ? {accountId:'alice',loginHash:users.alice.hash} : {pending:true};
      if (operation === 'oauthCancel') return {};
      assert.equal(operation,'dev'); assert.equal(data.name,'Alice');
      return {accountId:'alice',loginHash:users.alice.hash};
    },
    accountSettings: async (id,operation,data,beforeWrite) => {
      await beforeWrite(); accountCalls.push(operation);
      if(operation.startsWith('saml')) {operation=operation.replace('saml','oauth');data={...data,provider:'saml'};}
      if (operation === 'primary') for (const email of accountEmails) email.primary=email.email===data.email;
      if (operation === 'verifyEmail') { assert.equal(data.code,'123456'); accountCredentials.push({id:'new-email',service:'email',name:data.email,pictureUrl:'',login:true}); }
      if (operation === 'unlink') accountCredentials.splice(accountCredentials.findIndex(item=>item.id===data.id),1);
      let oauth;
      if(operation === 'oauthStart'){oauthReady[data.provider]=false;oauth={request:'a'.repeat(64),url:oauthUrl(data.provider)};}
      if(operation === 'oauthFinish'){
        if(!oauthReady[data.provider]) oauth={request:data.request,pending:true};
        else if(!accountCredentials.some(c=>c.id==='oauth-'+data.provider)) accountCredentials.push({id:'oauth-'+data.provider,service:data.provider,name:data.provider+' fixture',pictureUrl:'',login:true});
      }
      return {emailEnabled:true,githubEnabled:true,googleEnabled:true,oidcEnabled:true,samlEnabled:true,authorization:oauth,emails:id==='alice'?accountEmails:[],credentials:id==='alice'?accountCredentials:[]};
    },
    install: async (id,operation,data,beforeWrite) => {
      assert.equal(id,'alice'); installCalls.push(operation);
      if (failInstallRead && (operation === 'status' || operation === 'catalog')) {
        throw Object.assign(new Error('Package lookup unavailable.'), {status:503});
      }
      if (operation === 'catalog') return {permissions:installPermissions,marketUrl:'https://apps.example.test/',updates:[{packageId:installId,title:'Install test app',version:'2.0',url:'https://packages.example.test/test.spk'}]};
      if (operation === 'upload') return {uploadUrl:'/upload-package'};
      assert.equal(data.packageId,installId);
      await beforeWrite();
      if (operation === 'download') { installState.status = 'download'; setTimeout(() => { installState.status = 'ready'; },200); }
      if (operation === 'confirm' && denyInstall) throw Object.assign(new Error('Your account needs an invitation before you can install apps. Ask the server administrator to grant you access.'),{status:403});
      if (operation === 'confirm') {
        installState.installed = true;
        if (delayConfirm) {
          const result = {...installState};
          await delayConfirm();
          return result;
        }
      }
      if (operation === 'upgrade') installState.olderGrains = 0;
      return {...installState};
    },
    uploadPicture: async (id,beforeWrite) => { await beforeWrite(); assert.equal(id,'alice'); return {uploadUrl:mainOrigin+'/picture-token'}; },
    getProfile: async id => {
      if (failProfileRead) throw Object.assign(new Error('Profile unavailable.'),{status:503});
      return {...profiles[id],version:profileVersion(id)};
    },
    updateProfile: async (id, profile, beforeWrite) => { await beforeWrite(); if (profile.handle === 'reserved_handle') throw Object.assign(new Error('That handle cannot be used.'), {status:400}); profiles[id] = {...profiles[id],...profile}; users[id].name = profile.name; changed(); },
    sessionStore,
    listApps: async (id, page, appId) => {
      if (appId === 'denied-test') throw Object.assign(new Error('App list denied.'),{status:403});
      const action = {key:id+'-action',title:'New document',appTitle:'Test app',appId:'test-app',grainCount:3,shortDescription:'A simple editor for notes and documents',iconSrc:'',lastUsed:'2026-01-01T00:00:00.000Z'};
      const late = {...action,key:'late',appId:'popular',appTitle:'Popular editor',grainCount:20};
      if (appId) return {actions:appId === 'popular' ? [late] : [action], limited:false};
      if (page === 0) {
        const others = Array.from({length:99}, (_,index) => ({
          ...action, key:'fixture-action-'+index, appId:'fixture-'+index,
          appTitle:'Fixture app '+index, grainCount:0,
        }));
        return {actions:[...others, action], limited:true};
      }
      return {actions:[{...action,key:'extra-action'},late], limited:false};
    },
    createGrain: async (id, action, title, beforeCreate) => {
      if (action !== id+'-action') throw Object.assign(new Error('Action not available to this account.'), {status:403});
      if (title === 'Denied creation') throw Object.assign(new Error('You must be invited to create grains.'), {status:403});
      assert.equal(title,'Created in Rust');
      await beforeCreate(); ++creations;
      if (failCreation) throw new Error('Simulated lost creation result');
      return id+'-created';
    },
    now: () => Date.now() + leaseClockOffset,
    grains: {
      waitForResponse,
      powerbox: {
        open: async (_parent,input) => ({handle:{},view:{status:'choices',candidates:[{key:'disabled',title:'Disabled Google',oauthProvider:'google',disabledReason:'An administrator must enable Google.'},{key:'person',title:'Pat Example',identity:true,roles:[{key:'2',title:'Contributor'}]},{key:'url',title:'Connect to a URL',urlInput:true},{key:'google',title:'Connect to Google',oauthProvider:'google',detail:'Read your Drive files'},{key:'provider',title:'Test provider',hostedObject:true},{key:'view',title:'Whole grain',uiView:true,roles:[]}],limited:false,legacy:!input.query.includes('supported')}}),
        select: async (request, input) => {
          if (input.key === 'person') {
            if (holdIdentity) await new Promise(resolve => { releaseIdentity = resolve; });
            assert.equal(input.mode,'identity'); assert.equal(input.role,'2'); return {status:'complete',token:'native-identity-token'}; }
          if (input.key === 'google') {
            if(input.mode === 'oauthStart') {oauthReady.google=false;return {status:'oauth',request:'a'.repeat(64),url:oauthUrl('google')};}
            assert.equal(input.mode,'oauthFinish');
            return oauthReady.google ? {status:'complete',token:'native-google-token'} : {status:'waiting'};
          }
          if (input.mode === 'nested') {
            if (input.nestedOperation === 'begin') return {status:'nested',view:{status:'choices',candidates:[{key:'child',title:'Nested grain',uiView:true,roles:[]}],limited:false,legacy:true}};
            if (input.nestedOperation === 'select') return {status:'nested',view:{status:'complete',token:'native-nested-token'}};
            return {status:'nested',view:{}};
          }
          if (input.key === 'url' && input.url.includes('#denied')) return selectionResult(() => { throw Object.assign(new Error('You do not have access to this capability.'), {status:403}); });
          if (input.key === 'url' && input.url.includes('#unavailable')) throw Object.assign(new Error('Internal backend detail'), {status:503});
          if (input.key === 'url') { assert.equal(input.mode,'url'); assert.equal(input.url,'https://example.com/#bearer-secret'); return {status:'complete',token:'native-url-token'}; }
          if (input.key === 'view') return {status:'complete',token:'native-view-token',descriptor:'view-descriptor'};
          assert.equal(input.key,'provider'); providerComplete = false; nativeProviders.add(request);
          return {status:'provider',title:'Test provider',origin:grainOrigin,url:grainOrigin+'/powerbox-provider'};
        },
        poll: async () => {
          assert.equal(++pollsInFlight,1);
          try {
            if (holdProviderPoll) {
              holdProviderPoll = false;
              await new Promise(resolve => { releaseProviderPoll = resolve; });
              throw Object.assign(new Error('Fixture lost the provider wait.'),{status:503});
            }
            return providerComplete ? {status:'complete',token:'native-provider-token',descriptor:'provider-descriptor'} : {status:'waiting'};
          } finally { --pollsInFlight; }
        },
        acknowledge: async (request,input) => {
          assert.ok(nativeProviders.has(request));
          assert.equal(input.deliveredToken,'native-provider-token');
          ++providerAcks;
          if (failProviderReceipt) {
            failProviderReceipt = false;
            throw Object.assign(new Error('Fixture lost the receipt reply.'),{status:503});
          }
          return {};
        },
        close: async request => { nativeProviders.delete(request); },
      },
      open: async (id, grainId) => {
        if (![`${id}-grain`, `${id}-hidden`, `${id}-created`, `${id}-extra`].includes(grainId)) throw Object.assign(new Error('Denied'), { status: 403 });
        if (holdOpen) await new Promise(resolve => { releaseOpen = resolve; });
        const handle = ++serial; liveGrains.add(handle); grainSessions.set(handle,grainId);
        return { handle, view: { grainId, owned: !grainId.endsWith('-extra'), backupWarning: grainId.endsWith('-hidden') ? 'Linked grains are not included.' : '', pinIconSrc: 'data:image/svg+xml,%3Csvg xmlns="http://www.w3.org/2000/svg" width="128" height="128"%3E%3Crect width="128" height="128" fill="blue"/%3E%3C/svg%3E', iconSrc: 'data:image/svg+xml,%3Csvg xmlns="http://www.w3.org/2000/svg" width="24" height="24"%3E%3Crect width="24" height="24" fill="orange"/%3E%3C/svg%3E', title: grainId.endsWith('-hidden') ? 'Hidden grain' : grainId.endsWith('-extra') ? 'Zebra shared' : '', ownerTitle: grainTitles[id] || 'Owner title', mainHref: mainOrigin + '/grain/' + grainId, origin: grainOrigin, url: grainOrigin + '/_sandstorm-init?sessionid=' + handle } };
      },
      keep: async (handle) => { ++renewals; if (!liveGrains.has(handle)) throw new Error('Session revoked'); },
      close: async (handle) => { liveGrains.delete(handle); },
      rename: async (_handle, title, beforeWrite) => { await beforeWrite(); if (title === 'Denied rename') throw Object.assign(new Error('You cannot rename this grain.'), {status:403}); grainTitles.alice = title; changed(); return { title, ownerTitle: title }; },
      sharing: async () => ({roles:[{key:'0',title:'Viewer',description:'Read only'},{key:'1',title:'Editor',description:'Can edit'},{key:'2',title:'Historical',description:'',obsolete:true}],defaultRole:'0',private:true,owner:true,
        grants:[...sharingGrants,{id:'downstream',kind:'person',recipient:'Bob',recipientPictureUrl:fixtureAvatar,label:'Via project link',role:'0',editable:false,inherited:true,created:''}],limited:false}),
      createShare: async (_handle, input, beforeWrite) => {
        await beforeWrite();
        if (input.label === 'Denied test link') throw Object.assign(new Error('You cannot share this grain.'), {status:403});
        ++shareCreations;
        sharingGrants.push({id:'share-'+shareCreations,kind:'link',label:input.label,role:input.role,editable:true,revocable:true,roleVersion:'test-role',inherited:false,created:'',recipient:'Anyone with the link'});
        return {id:'share-'+shareCreations,token:'native-share-'+shareCreations};
      },
      updateShare: async (_handle, input, beforeWrite) => {
        await beforeWrite();
        const index = sharingGrants.findIndex(row => row.id === input.id);
        assert.ok(index >= 0);
        if (input.changes.revoked) sharingGrants.splice(index,1);
        else Object.assign(sharingGrants[index],input.changes);
        return {};
      },
      template: async (_handle, options) => {
        templateOptions.push(options);
        return { id: ++templates, token: 'sensitive-template-token', host: new URL(grainOrigin).host };
      },
      revokeTemplate: async () => { --templates; },
    },
    backupDownload: async (account,id,consume,beforeWrite) => {
      if(backupFiles.get(id)!==account) throw Object.assign(new Error('Backup unavailable'),{status:404});
      await beforeWrite();
      if(consume) { backupFiles.delete(id); await rm(join(directory,id)); }
      return {name:'backup'};
    },
    manageGrain: async (account,id,operation,beforeWrite) => {
      const state=grainStates.get(id) || 'active';
      if(operation==='read') return {state};
      await beforeWrite();
      if(managementFailure && id==='alice-extra') throw Object.assign(new Error('You cannot change this grain.'),{status:403});
      assert.ok(id.startsWith(account+'-'));
      if (operation === 'backup') {
        assert.ok(!id.endsWith('-extra'));
        const key = 'backup-' + (++backups);
        if (backups === 1) await firstBackup.promise;
        backupFiles.set(key, account);
        await writeFile(join(directory,key),'PK-test-backup');
        return {id:key};
      }
      if(operation==='restart') { assert.ok(!id.endsWith('-extra')); restarts++; return {}; }
      if(operation==='remove') assert.equal(state,'trashed');
      grainStates.set(id,operation==='trash'?'trashed':operation==='restore'?'active':'unavailable');
      if(operation!=='restore') for(const [handle,key] of grainSessions) if(key===id)liveGrains.delete(handle);
      changed();return {};
    },
    authorize: async (id, hash) => {
      if (sessionGate) await sessionGate.promise;
      if (bridgeOffline) throw Object.assign(new Error('Main shell starting'), { status: 503 });
      return users[id]?.hash === hash ? users[id] : null;
    },
    notification: async (id,key,operation,enabled,beforeWrite) => {
      const notice = rows.get(key);
      if (!notice || notice.user !== id) throw Object.assign(new Error('Notification no longer available.'), {status:404});
      const kind = notice.nativeAction;
      if (operation === 'setStats' && kind !== 'stats') throw Object.assign(new Error('This notification cannot change reporting preferences.'), {status:400});
      if (kind === 'stats' && !reportingAllowed) throw Object.assign(new Error('Administrator access is required.'), {status:403});
      if (operation === 'setStats') { await beforeWrite(); rows.delete(key); changed(); return {kind:'stats',enabled,sample:''}; }
      if (kind === 'stats') return {kind,enabled:null,sample:'{}'};
      if (kind === 'referrals') return {kind,enabled:true,pending:[{name:'Pending person',pictureUrl:fixtureAvatar}],completed:[{name:'Completed person',pictureUrl:fixtureAvatar}]};
      return {kind};
    },
    observe: async (_id, notify, pages, query) => { ++observationStarts; observers.set(notify, {pages, query}); return () => observers.delete(notify); },
    snapshot: async (id, pages = {}, query) => {
      if (query?.search === 'denied-test' || pages.notifications===99) throw Object.assign(new Error('List access denied.'),{status:403});
      if (paginated) return {entries:(pages.notifications || 0)*100 >= paginatedTotal ? [] : [{key:'paged-'+(pages.notifications || 0),title:pages.notifications ? laterTitle : 'First page',body:'',href:'',unread:false,ongoing:false,timestamp:''}],total:paginatedTotal,notificationPage:pages.notifications || 0,grainPage:pages.grains || 0,hasUnread:true};
      const entries = [...rows.values()].filter(row => row.user === id && (!pages.unreadOnly || row.unread)).map(({ user, ...entry }) => entry);
      const snapshot = { hasUnread:entries.some(entry=>entry.unread), accountPictureUrl:profiles[id].pictureUrl || '', profileVersion:profileVersion(id), entries, total: entries.length, grains: [{ key: `${id}-grain`, title: grainTitles[id] || `${users[id].name} grain`, ownerTitle: grainTitles[id] || (id === 'alice' ? 'Alice grain' : 'Owner title'),
        href: `${mainOrigin}/grain/${id}-grain`, appTitle: 'Text Editor', appId: 'test-app', iconSrc: '/devmode.png', owned: id === 'alice', size: grainSize, lastUsed: new Date(0).toISOString() },
        ...(id === 'alice' ? [{ key: 'alice-extra', title: 'Zebra shared', href: `${mainOrigin}/grain/alice-extra`,
          owned: false, size: 123, appTitle: 'Spreadsheet', lastUsed: new Date(1000).toISOString() }] : [])], grainsLimited: false };
      snapshot.grains=snapshot.grains.filter(grain=>(grainStates.get(grain.key)||'active')===(query?.trash?'trashed':'active'));
      if (query) {
        snapshot.grains = snapshot.grains.filter(grain =>
          (!query.appId || grain.appId === query.appId) &&
          (query.ownership === 'all' || grain.owned === (query.ownership === 'owned')) &&
          `${grain.title} ${grain.appTitle}`.toLowerCase().includes(query.search.trim().toLowerCase()));
        snapshot.grains.sort((a, b) => query.sort === 'title' ? a.title.localeCompare(b.title) : b.lastUsed.localeCompare(a.lastUsed));
        if (query.trash) {
          const offset = (pages.grains || 0) * trashPageSize;
          snapshot.grainsLimited = snapshot.grains.length > offset + trashPageSize;
          snapshot.grains = snapshot.grains.slice(offset, offset + trashPageSize);
        }
      }
      return snapshot;
    },
    dismiss: async (id, key) => {
      if (key === 'concurrent-dismissal') rows.delete(key);
      if (!rows.has(key)) throw Object.assign(new Error('Notification not found.'), {status:404});
      if (rows.get(key)?.user !== id) throw Object.assign(new Error('Not your notification'), { status: 403 });
      rows.delete(key); changed();
    },
    markRead: async (id,key) => { if (key === "held-fallback" && heldRead) await heldRead(); for (const row of rows.values()) if (row.user === id && (key === undefined || row.key === key)) row.unread = false; changed(); },
  };
  let bridge = createRustShellBridge(bridgeOptions);
  try {
    if (name === viteSmoke || name === notices || name === installWatch) {
      const root=fileURLToPath(new URL('..',import.meta.url));
      vite=await createViteServer({root,cacheDir:join(directory,'vite'),configFile:join(root,'vite.config.ts'),logLevel:'silent',server:{host:'127.0.0.1',port:await availablePort(),fs:{allow:[root,join(directory,'vite')]}}});
      await vite.listen(); vitePort=vite.httpServer.address().port;
    }
    proxy = await httpsProxy(directory, socket);
    grainServer = httpsServer(proxy.tls, (_req, res) => {
      if (_req.url === '/slow-app.js') {
        res.setHeader('Content-Type','text/javascript');
        if(stallAssets){heldAssets.add(res);res.on('close',()=>heldAssets.delete(res));}else res.end('');
        return;
      }
      const handle=Number(new URL(_req.url,'https://grain.test').searchParams.get('sessionid'));
      if(handle){responseReady.add(handle);responseEvents.emit(String(handle));}

      if (_req.url === '/powerbox-complete') { providerComplete = true; res.end('ok'); return; }
      if (_req.url === '/powerbox-provider') {
        res.setHeader('Content-Type','text/html');
        res.end(`<button onclick="fetch('/powerbox-complete')">Select test object</button>`); return;
      }
      res.setHeader('Content-Type', 'text/html');
      res.end((stallAssets?'<script defer src="/slow-app.js"></script>':'')+'<h1>Embedded test grain</h1><input aria-label="App state"><script>window.addEventListener("message", event => { window.reply = event.data; });</script>');
    });
    grainServer.listen(0, '127.0.0.1'); await once(grainServer, 'listening');
    grainOrigin = `https://localhost:${grainServer.address().port}`;
    bridgeServer = httpServer((req, res) => {
      if (bridgeOffline) { res.writeHead(503, { 'Content-Type': 'application/json' }); res.end('{"error":"Main shell starting"}'); return; }
      return bridgeHandler(bridge)(req, res);
    });
    bridgeServer.listen(bridgeSocket); await once(bridgeServer, 'listening'); await chmod(bridgeSocket, 0o600);
    main = httpsServer(proxy.tls, async (req, res) => {
      try {
        if (req.url === '/picture-token' && req.method === 'POST') {
          assert.equal(req.headers.cookie,undefined);
          const chunks=[]; for await (const chunk of req) chunks.push(chunk);
          const uploaded = Buffer.concat(chunks); uploadedPicture=uploaded;
          assert.equal(uploaded[0],255); assert.equal(uploaded[1],216);
          assert.ok(uploaded.length <= 65536);
          assert.equal(req.headers['content-type'],'image/jpeg');
          profiles.alice.pictureUrl = 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=';
          changed();
          res.writeHead(204,{'Access-Control-Allow-Origin':'*'}); res.end(); return;
        }
        if (req.url === '/picture-token' && req.method === 'OPTIONS') {
          res.writeHead(204,{'Access-Control-Allow-Origin':'*','Access-Control-Allow-Headers':'content-type','Access-Control-Allow-Methods':'POST'}); res.end(); return;
        }
        if (req.url === '/rust-shell-powerbox') {
          res.setHeader('Content-Type', 'text/html');
          res.end(`<button id="choose">Choose test capability</button><script>
            window.addEventListener('message', event => {
              if (event.source !== opener || event.origin !== '${proxy.origin}' || event.data.type !== 'rust-powerbox-request') return;
              window.request = event.data;
            });
            opener.postMessage({type:'rust-powerbox-ready'}, '${proxy.origin}');
            document.getElementById('choose').onclick = () => opener.postMessage({type:'rust-powerbox-result',
              nonce:request.nonce, result:{rpcId:request.request.rpcId, token:'test-capability', descriptor:'test-descriptor'}}, '${proxy.origin}');
          </script>`);
          return;
        }
        const state = new URL(req.url, 'https://localhost').searchParams.get('state');
        const code = await bridge.issue(activeMainAccount, users[activeMainAccount].hash, state);
        res.setHeader('Content-Type', 'text/html');
        res.end(`<form method="POST" action="${proxy.origin}/auth/login"><input type="hidden" name="state" value="${state}"><input type="hidden" name="code" value="${code}"><button>Connect ${users[activeMainAccount].name}</button></form>`);
      } catch { res.writeHead(400); res.end(); }
    });
    main.listen(0, '127.0.0.1'); await once(main, 'listening');
    mainOrigin = `https://localhost:${main.address().port}`;
    rust = (await start(shellBinary, [], {
      RUST_SHELL_SOCKET: socket, RUST_SHELL_ORIGIN: proxy.origin, RUST_SHELL_DEV_PORT: vitePort?.toString(),
      RUST_SHELL_MAIN_URL: mainOrigin, RUST_SHELL_WILDCARD_HOST: new URL(mainOrigin).host, RUST_SHELL_BRIDGE_SOCKET: bridgeSocket,
      RUST_SHELL_FIXTURE_SOCKET: '', RUST_SHELL_BACKUP_DIR: directory,
    }, /Rust shell: (https:\/\/\S+)/)).child;
    const args = [`--ignore-certificate-errors-spki-list=${proxy.pin}`];
    const dark = name === 'Workspace and Powerbox';
    if (dark) args.push('--force-dark-mode');
    browser = await chromium.launch({ executablePath: process.env.CHROMIUM || '/usr/bin/chromium',
      headless: true, args });
    // Emulating a media query in each frame would bypass inheritance from the shell.
    context = await browser.newContext({colorScheme:dark ? null : 'light'});
    await context.route('https://identity.example.test/saml**', async route => { oauthReady.saml=true; await route.fulfill({contentType:'text/html',body:'Authorization complete'}); });
    await context.route('https://identity.example.test/authorize**', async route => { oauthReady.oidc=true; await route.fulfill({contentType:'text/html',body:'Authorization complete'}); });
    await context.route('https://github.com/login/oauth/authorize**', async route => { oauthReady.github=true; await route.fulfill({contentType:'text/html',body:'Authorization complete'}); });
    await context.route('https://accounts.google.com/o/oauth2/auth**', async route => { oauthReady.google=true; await route.fulfill({contentType:'text/html',body:'Authorization complete'}); });
    page = await context.newPage();
    await page.clock.install();
    const errors = [];
    page.on('websocket', (socket) => socket.on('framereceived', () => { ++receivedFrames; }));
    page.on('pageerror', (error) => errors.push(error.message));
    if (name !== 'Sign-in, account and apps') {
      await page.goto(proxy.origin + '/login');
      await page.getByRole('button', {name:'Alice (admin)', exact:true}).click();
      await expect(page).toHaveURL(proxy.origin + '/grains');
      await page.getByRole('link', {name:'Alice grain', exact:true}).waitFor();
      if (name === viteSmoke || name === notices || name === installWatch) {
        await viewAllNotifications(page);
        await page.getByRole('heading', {name:/Alice notification/}).waitFor();
      }
    }
    const workflows = {
      'Workspace and Powerbox': workspaceAndPowerbox,
      'Recovery and revocation': recoveryAndRevocation,
      'Sign-in, account and apps': signInAccountAndApps,
      'Grain management': grainManagement,
      [viteSmoke]: verifyViteReload,
      [installWatch]: verifyInstallWatch,
      [notices]: verifyNotifications,
    };
    await workflows[name]();
    assert.deepEqual(errors, []);
  } catch (error) {
    console.error("Grain browser test failed:", error.message);
    throw error;
  } finally {
    await browser?.close();
    await vite?.close(); await stop(rust);
    leaseClockOffset += 46000;
    await bridge.sweepGrains();
    await expect.poll(() => observers.size).toBe(0);
    await expect.poll(() => liveGrains.size).toBe(0);
    for (const server of [main, grainServer, bridgeServer]) if (server) { server.closeAllConnections(); await new Promise((resolve) => server.close(resolve)); }
    await proxy?.close();
    await rm(directory, { recursive: true, force: true });
  }

  async function verifyNotifications() {
    const bell = page.getByRole('button', {name:'Notifications', exact:true});
    const dot = bell.getByLabel('Unread notifications');
    const preview = page.getByRole('dialog', {name:'Notifications', exact:true});
    await expect(dot).toBeVisible();
    await bell.click();
    await expect(preview.getByText('Alice notification', {exact:true})).toBeVisible();
    await expect.poll(() => [...observers.values()].some(o => o.pages.unreadOnly)).toBe(true);
    assert.equal(rows.get('alice-real-id').unread, true);
    bridgeOffline = true;
    changed();
    await expect(preview).toBeHidden();
    bridgeOffline = false;
    await expect(page.locator('header')).toHaveJSProperty('inert', false);
    await bell.click();
    await expect(preview.getByText('Alice notification', {exact:true})).toBeVisible();
    rows.get('alice-real-id').unread = false;
    changed();
    await expect(preview.getByText('No unread notifications.')).toBeVisible();
    await expect(dot).toHaveCount(0);
    add('focus-detail', 'alice', 'Account change');
    rows.get('focus-detail').nativeAction = 'identity';
    add('focus-dismiss', 'alice', 'Temporary notice');
    rows.get('focus-dismiss').nativePath = '/grain/alice-grain';
    changed();
    await preview.getByRole('button', {name:'Account change',exact:true}).press('Enter');
    await page.getByRole('dialog',{name:'Account change'}).getByRole('button',{name:'Close',exact:true}).click();
    await expect(preview.getByRole('link',{name:'Shared notification'})).toBeFocused();
    await preview.getByRole('button',{name:/Dismiss Shared notification/}).press('Enter');
    await expect(preview.getByRole('link',{name:'View all notifications'})).toBeFocused();
    await expect(preview.getByText('No unread notifications.')).toBeVisible();
    rows.delete('focus-detail');
    add('new-notice', 'alice', 'New notice');
    await expect(dot).toBeVisible();
    await expect(preview.locator('.notification-item')).toHaveCount(1);
    await expect(preview.getByText('New notice', {exact:true})).toBeVisible();
    await preview.getByRole('link', {name:'View all notifications'}).click();
    await expect(preview).toBeHidden();
    await expect(page.getByRole('heading', {name:'Alice notification'})).toBeVisible();
    const mark = page.getByRole('button',{name:'Mark as read',exact:true});
    const dismiss = page.getByRole('button',{name:'Dismiss',exact:true});
    const all = page.getByRole('checkbox',{name:'Select all shown notifications'});
    const noticeTitle = page.getByRole('heading', {name:/New notice/});
    await expect(noticeTitle).toHaveCSS('font-weight', '700');
    await expect(page.getByText('0 / 2 selected')).toBeVisible();
    await expect(dismiss).toBeDisabled();
    await expect(mark).toHaveCount(0);
    await page.getByRole('checkbox',{name:'Select Alice notification'}).check();
    await expect(mark).toHaveCount(0);
    await expect(all).toHaveJSProperty('indeterminate',true);
    add('second-notice', 'alice', 'Another unread notice');
    await expect(page.getByText('1 / 3 selected')).toBeVisible();
    await all.check();
    await expect(page.getByText('3 / 3 selected')).toBeVisible();
    add('arrival', 'alice', 'Later arrival');
    await expect(page.getByText('3 / 4 selected')).toBeVisible();
    await mark.click();
    await expect(mark).toHaveCount(0);
    await expect(noticeTitle).toHaveCSS('font-weight', '400');
    assert.equal(rows.get('new-notice').unread,false);
    assert.equal(rows.get('second-notice').unread,false);
    assert.equal(rows.get('arrival').unread,true);
    await dismiss.click();
    await expect(page.getByText('0 / 1 selected')).toBeVisible();
    assert.ok(!rows.has('alice-real-id') && !rows.has('new-notice') && rows.has('arrival'));
    await expect(dismiss).toBeDisabled();
    add('activity', 'alice', 'Alice grain');
    Object.assign(rows.get('activity'), {ongoing:true, nativePath:'/grain/alice-grain', body:'Background job'});
    changed();
    await page.getByRole('checkbox', {name:'Select Later arrival'}).check();
    const cancel = page.getByRole('button', {name:'Cancel activity for Background job — Alice grain',exact:true});
    await expect(page.getByRole('checkbox',{name:'Select Background job — Alice grain'})).toBeVisible();
    const prompt = page.waitForEvent('dialog').then(async dialog => {
      await dialog.dismiss();
      assert.match(dialog.message(), /Background job — Alice grain/);
    });
    await cancel.click();
    await prompt;
    assert.ok(rows.has('activity'));
    page.once('dialog', dialog => dialog.accept());
    await cancel.click();
    await expect(cancel).toHaveCount(0);
    assert.ok(!rows.has('activity') && rows.has('arrival'));
    await page.getByRole('button', {name:'Dismiss Later arrival'}).click();
    await expect(page.getByText('You have no notifications.')).toBeVisible();
    add('concurrent-dismissal','alice','Already dismissed elsewhere');
    add('remaining-notice','alice','Still to dismiss');
    await expect(page.getByText('0 / 2 selected')).toBeVisible();
    await all.check();
    await dismiss.click();
    await expect(page.getByRole('alert')).toContainText('Dismissed 1 of 2 notifications');
    await expect(page.getByText('You have no notifications.')).toBeVisible();
    await page.getByRole('button',{name:'Dismiss message'}).click();
    add('alice-real-id','alice','Alice notification');
    paginated = true; changed();
    const pager = page.getByRole('navigation',{name:'Notifications pages'});
    await pager.getByRole('button',{name:'Next'}).click();
    await expect(page.getByRole('heading',{name:laterTitle})).toBeVisible();
    paginatedTotal = 100; changed();
    await expect(page.getByRole('heading',{name:'First page'})).toBeVisible();
    await expect(pager).toHaveCount(0);
    paginated = false;
    add('held-fallback','alice','Main shell target');
    rows.get('held-fallback').href = mainOrigin + '/admin';
    add('action','alice','Update reporting');
    rows.get('action').nativeAction = 'stats'; changed();
    await page.route(mainOrigin + '/admin', route => route.fulfill({body:'Main shell target'}));
    const link = page.getByRole('link',{name:'Open in main shell ↗'});
    async function startRead() {
      let release, started;
      const pending = new Promise(resolve => { release = resolve; });
      const ready = new Promise(resolve => { started = resolve; });
      heldRead = () => { started(); return pending; };
      await link.click(); await ready;
      return () => { heldRead = undefined; release(); };
    }
    let finish = await startRead();
    await page.getByRole('button',{name:'Update reporting',exact:true}).click();
    await expect(page.getByRole('dialog')).toBeVisible();
    finish();
    await expect(page.locator('.notification-item').filter({has:link}).getByLabel('Unread',{exact:true})).toHaveCount(0);
    await page.keyboard.press('Escape');
    finish = await startRead();
    await page.getByRole('link',{name:'Grains',exact:true}).click();
    finish();
    await expect(page.getByRole('link',{name:'Alice grain',exact:true})).toBeVisible();
    await viewAllNotifications(page);
    // Prepare the other tab before holding the read. Loading the sign-in UI
    // can otherwise exhaust the bridge's five-second request deadline.
    const switcher = await context.newPage();
    activeMainAccount = 'bob';
    await switcher.goto(proxy.origin + '/login');
    await switcher.getByRole('link',{name:'Use main shell sign-in'}).click();
    const connectBob = switcher.getByRole('button',{name:'Connect Bob'});
    await expect(connectBob).toBeVisible();
    finish = await startRead();
    try {
      await connectBob.click();
      await expect(page.getByRole('heading',{name:'Bob notification'})).toBeVisible();
    } finally {
      finish();
      await switcher.close();
    }
    rows.get('bob-real-id').href = mainOrigin + '/admin'; changed();
    await link.click();
    await page.waitForURL(mainOrigin + '/admin');
  }

  async function verifyInstallWatch() {
    const retry = page.getByRole('button', {name:'Retry loading app details'});
    const install = page.getByRole('button', {name:'Install app', exact:true});
    failInstallRead = true;
    await page.goto(proxy.origin + '/install');
    await retry.waitFor();
    await expect(page.getByRole('button', {name:'Review update'})).toHaveCount(0);
    failInstallRead = false;
    await retry.click();
    await page.getByRole('button', {name:'Review update'}).waitFor();

    failInstallRead = true;
    await page.getByRole('button', {name:'Review update'}).click();
    await retry.waitFor();
    failInstallRead = false;
    installState.status = 'ready';
    await retry.click();
    await install.waitFor();
    failInstallRead = true;
    await retry.waitFor();
    await expect(install).toHaveCount(0);
    assert.equal(installCalls.includes('confirm'), false);
    failInstallRead = false;
    await retry.click();
    await install.waitFor();

    // A later state is observed while an older action result is in flight.
    denyInstall = false;
    const held = Promise.withResolvers();
    delayConfirm = () => held.promise;
    await install.click();
    await page.getByText('Installed for your account.', {exact:true}).waitFor();
    installState.olderGrains = 0;
    const upgrade = page.getByRole('button', {name:/Upgrade .*existing grains/});
    await expect(upgrade).toHaveCount(0);
    held.resolve();
    await expect(page.getByRole('button', {name:'Open app'})).toBeEnabled();
    await expect(upgrade).toHaveCount(0);
    assert.equal(installCalls.filter(call => call === 'confirm').length, 1);
  }

  function emulateIPhone(pinOnly = false) {
    if (pinOnly && !location.search.includes('sandstorm-pin=')) return;
    Object.defineProperties(navigator, {
      userAgent: {value:'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 Version/18.0 Mobile/15E148 Safari/604.1'},
      maxTouchPoints: {value:5},
    });
  }

  async function verifyViteReload() {
    await expect(page.locator('script[src="/@vite/client"]')).toHaveCount(1);
    await expect(page.getByRole('heading', {name:'Bob notification'})).toHaveCount(0);
    // Change the fixture without notifying the browser so reload must read it over RPC.
    rows.get('alice-real-id').title = 'Private notification after reload';
    await page.reload();
    await expect(page.getByRole('heading', {name:'Private notification after reload'})).toBeVisible();
    await expect(page.getByRole('button', {name:'Account: Alice', exact:true})).toBeVisible();

    // Exercise the Apple instructions through the Vite proxy, without relying
    // on a native install event or claiming a real Home Screen installation.
    await page.setViewportSize({width:390, height:844});
    await page.evaluate(emulateIPhone);
    await page.getByRole('button', {name:'Account: Alice', exact:true}).click();
    await page.getByRole('button', {name:'Install Sandstorm'}).click();
    const apple = page.locator('pwa-install');
    await expect(apple).toHaveJSProperty('isAppleMobilePlatform', true);
    await expect(apple).toHaveJSProperty('isInstallAvailable', true);
    await expect(apple.getByText('Press "Add to Home Screen"', {exact:true})).toBeVisible();
  }

  async function verifyAssetDelivery() {
    const get = (path, encoding = 'identity') => context.request.get(proxy.origin + path, {
      ignoreHTTPSErrors: true, headers: { 'Accept-Encoding': encoding },
    });
    const index = await get('/grains');
    assert.equal(index.headers()['cache-control'], 'no-store');
    const files = [...(await index.text()).matchAll(/(?:href|src)="(\/_sandstorm\/viewer\/assets\/[^"]+\.(?:js|css|svg))"/g)];
    assert.ok(files.some(([, path]) => path.endsWith('.svg')));
    for (const [, path] of files) {
      const original = await get(path);
      assert.equal(original.status(), 200);
      assert.equal(original.headers()['content-encoding'], undefined);
      assert.match(original.headers()['cache-control'], /immutable/);
      for (const [accept, encoding] of [['gzip, br', 'br'], ['gzip', 'gzip']]) {
        const encoded = await get(path, accept);
        assert.equal(encoded.headers()['content-encoding'], encoding);
        assert.match(encoded.headers().vary, /accept-encoding/i);
        assert.match(encoded.headers()['cache-control'], /immutable/);
        // Playwright decodes the response body but preserves the transfer headers.
        assert.ok((await encoded.body()).equals(await original.body()));
      }
    }
    const missing = await get('/_sandstorm/viewer/assets/missing-12345678.js');
    assert.equal(missing.status(), 404);
    assert.equal((await get('/auth/session')).status(), 404);
    assert.equal((await get('/api/shell-configuration')).status(), 404);
    for (const response of [missing, await get('/offer-template.js')]) {
      assert.equal(response.headers()['cache-control'], 'no-store');
    }
  }

  async function signInAccountAndApps() {
    await verifyAssetDelivery();
    progress('Sign-in and provider handoffs');
    await page.goto(proxy.origin);
    await expect(page).toHaveTitle('Sign in · Sandstorm');
    await expect(page.getByRole('heading', {name:'Sign in to Sandstorm'})).toBeVisible();
    await expect(page.locator('header .brand')).toBeVisible();
    await expect(page.locator('#shell-sidebar')).toHaveCount(0);
    await expect(page.getByRole('button', {name:'Alice (admin)'})).toBeVisible();
    const card = await page.locator('.login section').boundingBox();
    assert.ok(Math.abs(card.x + card.width / 2 - page.viewportSize().width / 2) < 1);
    const buttons = await page.locator('.login button').evaluateAll(items => items.map(item => item.getBoundingClientRect()));
    assert.ok(buttons.length > 1 && buttons.slice(1).every((button,i) => button.top >= buttons[i].bottom));

    assert.equal(await page.getByRole('button', { name: 'Add test notification' }).count(), 0);
    assert.equal((await rpcSession(context, proxy.origin)).account, null);
    const bad = await page.evaluate(async () => (await fetch('/auth/login', { method: 'POST',
      headers: { 'Content-Type': 'application/x-www-form-urlencoded' }, body: `code=${'a'.repeat(64)}&state=${'b'.repeat(64)}` })).status);
    assert.equal(bad, 403);
    const verificationPage = await context.newPage();
    const accountKey = createHash('sha256').update('alice').digest('hex');
    await verificationPage.goto(proxy.origin+'/account#'+new URLSearchParams({
      email:'recovery@example.test',code:'123456',account:accountKey,allowLogin:'true',
    }));
    const signIn = verificationPage.getByRole('link',{name:'Sign in to the account that requested verification'});
    await expect(signIn).toBeVisible();
    assert.equal(new URL(verificationPage.url()).hash,'');
    const [loginPage] = await Promise.all([context.waitForEvent('page'),signIn.click()]);
    failProfileRead = true;
    await loginPage.getByRole('button',{name:'Alice (admin)',exact:true}).click();
    await loginPage.getByRole('link',{name:'Alice grain',exact:true}).waitFor();
    const accountButton = loginPage.getByRole('button', {name:'Account: Alice', exact:true});
    await expect(accountButton).toContainText('Alice');
    await accountButton.click();
    await expect(loginPage.getByRole('button', {name:'Sign out', exact:true})).toBeVisible();
    await loginPage.keyboard.press('Escape');
    await verificationPage.bringToFront();
    await verificationPage.evaluate(()=>window.dispatchEvent(new Event('focus')));
    await expect(verificationPage.getByLabel('Verification code for recovery@example.test')).toHaveValue('123456');
    await expect(verificationPage.getByRole('button',{name:'Log out all other sessions'})).toBeEnabled();
    await expect(verificationPage.getByText('This email can be used to sign in.')).toBeVisible();
    assert.ok(!accountCalls.includes('verifyEmail'));
    const retryProfile = verificationPage.getByRole('button',{name:'Reload profile'});
    await expect(retryProfile).toBeVisible();
    failProfileRead = false;
    await retryProfile.click();
    await expect(verificationPage.getByLabel('Display name',{exact:true})).toHaveValue('Alice');
    await verificationPage.getByRole('button',{name:'Verify email',exact:true}).click();
    const recovered = verificationPage.getByRole('listitem').filter({hasText:'recovery@example.test'});
    await recovered.getByRole('button',{name:'Remove',exact:true}).click();
    await recovered.getByRole('button',{name:'Confirm removal'}).click();
    await expect(recovered).toHaveCount(0);
    await verificationPage.evaluate(()=>fetch('/auth/logout',{method:'POST'}));
    await loginPage.close();
    await verificationPage.close();

    const samlPage=await context.newPage();
    await samlPage.goto(proxy.origin+'/login');
    await samlPage.getByRole('button',{name:'Sign in with SAML',exact:true}).click();
    await samlPage.getByRole('link',{name:'Alice grain',exact:true}).waitFor();
    await samlPage.evaluate(()=>fetch('/auth/logout',{method:'POST'}));
    await samlPage.close();
    const oidcPage=await context.newPage();
    await oidcPage.goto(proxy.origin+'/login');
    await oidcPage.getByRole('button',{name:'Sign in with OpenID Connect',exact:true}).click();
    await oidcPage.getByRole('link',{name:'Alice grain',exact:true}).waitFor();
    await oidcPage.evaluate(()=>fetch('/auth/logout',{method:'POST'}));
    await oidcPage.close();
    const googlePage=await context.newPage();
    await googlePage.goto(proxy.origin+'/login');
    await context.clearCookies({name:'__Host-sandstorm-rust-flow'}); // An idle page outlived its flow cookie.
    await googlePage.getByRole('button',{name:'Sign in with Google',exact:true}).click();
    await googlePage.getByRole('link',{name:'Alice grain',exact:true}).waitFor();
    await googlePage.evaluate(()=>fetch('/auth/logout',{method:'POST'}));
    await googlePage.close();
    await page.getByRole('button',{name:'Sign in with GitHub',exact:true}).click();
    await expect(page).toHaveURL(proxy.origin + '/grains');
    await page.getByRole('link',{name:'Alice grain',exact:true}).waitFor();
    await viewAllNotifications(page);
    await page.getByRole('heading', { name: /Alice notification/ }).waitFor();
    assert.equal(await page.getByRole('heading', { name: /Bob notification/ }).count(), 0);
    await page.getByText('From <script>window.senderInjected = true</script>', { exact: true }).waitFor();
    assert.equal(await page.evaluate(() => window.senderInjected), undefined);
    await expect(page.locator('.notification-item .avatar img')).toHaveAttribute('src',fixtureAvatar);
    paginated = true; changed();
    await page.getByRole('heading',{name:'First page',exact:true}).waitFor();
    progress('Notification paging and actions');
    const pager = page.getByRole('navigation',{name:'Notifications pages'});
    await pager.getByRole('button',{name:'Next',exact:true}).click();
    await page.getByRole('heading',{name:'Older notification',exact:true}).waitFor();
    await expect(page.getByLabel('Unread notifications')).toBeVisible();
    laterTitle = 'Older notification updated'; changed();
    await page.getByRole('heading',{name:laterTitle,exact:true}).waitFor();
    await pager.getByRole('button',{name:'Previous',exact:true}).click();
    await page.getByRole('heading',{name:'First page',exact:true}).waitFor();
    paginated = false; changed();
    await page.getByRole('heading',{name:/Alice notification/}).waitFor();
    rows.get('alice-real-id').nativePath = '/grain/alice-grain/folder?mode=read#comment';
    add('alice-update','alice','App updates available');
    rows.get('alice-update').nativePath = '/install';
    add('alice-admin','alice','Administration');
    rows.get('alice-admin').href = mainOrigin + '/admin';
    changed();
    for (const [key,title,kind] of [['stats','Share usage statistics','stats'],['referrals','Referral update','referrals'],['identity','Account identities have changed','identity']]) {
      add(key,'alice',title); rows.get(key).nativeAction = kind;
    }
    changed();
    await page.getByRole('button',{name:'Share usage statistics',exact:true}).click();
    await page.getByText('Not yet chosen', {exact:true}).waitFor();
    reportingAllowed = false;
    await page.getByRole('button',{name:'Enable reporting',exact:true}).click();
    await expect(page.getByRole('dialog').getByRole('alert')).toHaveText('Administrator access is required.');
    assert.ok(rows.has('stats'), 'a denied write must not dismiss the notice');
    reportingAllowed = true;
    await page.getByRole('button',{name:'Disable reporting',exact:true}).click();
    await page.getByText('Reporting preference saved.',{exact:true}).waitFor();
    await page.getByRole('button',{name:'Close',exact:true}).click();
    await serveProbe(page, './result-probe.ts', 'result-probe.js');
    assert.equal(await page.evaluate(async ()=>(await import('/result-probe.js')).checkResults()),true,'catalog, factory validation and query denials are typed');
    await page.getByRole('button',{name:'Referral update',exact:true}).click();
    await page.getByText('Completed person',{exact:true}).waitFor();
    await expect.poll(() => rows.get('referrals').unread).toBe(false);
    assert.equal(rows.get('identity').unread,true,'Opening a notice must not read other notices');
    assert.equal(rows.get('bob-real-id').unread,true,'Opening a notice must not read another account’s notices');
    await page.getByText('Pending person',{exact:true}).waitFor();
    await expect(page.getByRole('dialog').locator('li .avatar img')).toHaveCount(2);
    await page.getByRole('button',{name:'Close',exact:true}).click();
    await page.getByRole('button',{name:'Account identities have changed',exact:true}).click();
    await page.getByText(/No action is required for this notice/).waitFor();
    await page.getByRole('button',{name:'Close',exact:true}).click();
    assert.equal(await page.getByRole('button',{name:'Reconnect',exact:true}).count(),0);
    rows.delete('referrals'); rows.delete('identity'); changed();
    rows.get('alice-admin').ongoing = true; changed();
    const ongoing = page.getByRole('row').filter({hasText:'Ongoing'});
    await ongoing.getByRole('checkbox',{name:'Select Administration',exact:true}).check();
    const confirmation = page.waitForEvent('dialog').then(async dialog => {
      await dialog.dismiss();
      assert.match(dialog.message(), /Administration/);
    });
    await page.getByRole('button',{name:'Dismiss',exact:true}).click();
    await confirmation;
    await ongoing.getByRole('checkbox').uncheck();
    const datePositions = await page.locator('.notification-item time').evaluateAll(nodes => nodes.map(node => node.getBoundingClientRect().x));
    assert.ok(datePositions.every(x => Math.abs(x-datePositions[0]) < 1),'Dates align even when action buttons have different labels');
    const notificationCount = context.pages().length;
    const activityRow = page.getByRole('row').filter({hasText:'Alice notification'});
    await expect(activityRow.locator('.message p').getByRole('link',{name:'Alice notification',exact:true})).toHaveAttribute('href','/grain/alice-grain');
    await expect(page.getByRole('row').filter({hasText:'App updates available'}).locator('.message p a')).toHaveCount(0);
    await expect(activityRow.getByRole('link',{name:'Shared notification',exact:true})).toHaveAttribute('href','/grain/alice-grain/folder?mode=read#comment');
    await expect(page.getByRole('link',{name:'Open in main shell ↗',exact:true})).toHaveAttribute('href',mainOrigin+'/admin');
    await page.getByRole('button',{name:'Notifications',exact:true}).click();
    const popdown = page.getByRole('dialog',{name:'Notifications',exact:true});
    const activity = popdown.getByRole('heading').getByRole('link',{name:'Shared notification',exact:true});
    await expect(activity).toHaveAttribute('href','/grain/alice-grain/folder?mode=read#comment');
    await expect(popdown.locator('p').getByRole('link',{name:'Alice notification',exact:true})).toHaveAttribute('href','/grain/alice-grain');
    await activity.click();
    await expect(popdown).toBeHidden();
    await page.waitForURL('**/grain/alice-grain/folder?mode=read#comment');
    await expect.poll(() => rows.get('alice-real-id').unread).toBe(false);
    assert.equal(rows.get('alice-update').unread,true);
    await page.frameLocator('iframe').getByRole('heading',{name:'Embedded test grain'}).waitFor();
    assert.equal(await prefersDark(page.locator('iframe')), false);
    assert.equal(new URL(await page.locator('iframe').getAttribute('src')).searchParams.get('path'),'/folder?mode=read#comment');
    await page.locator('.open-grains li.current button').click();
    await viewAllNotifications(page);
    await page.getByRole('link',{name:'Review updates',exact:true}).click();
    await page.waitForURL('**/install');
    await page.getByRole('heading',{name:'Available updates',exact:true}).waitFor();
    assert.equal(context.pages().length,notificationCount,'native notification navigation must not open legacy windows');
    rows.delete('alice-update'); rows.delete('alice-admin'); delete rows.get('alice-real-id').nativePath; changed();
    await viewAllNotifications(page);

    await page.getByRole('button', {name:'Account: Alice',exact:true}).click();
    await page.getByRole('link', {name:'Account',exact:true}).click();
    progress('Credentials and profile edits');
    await expect(page).toHaveTitle('Account · Sandstorm');
    await expect(page.locator('.route-content')).toBeFocused();
    const settings = page.getByRole('region',{name:'Login methods'});
    await settings.getByText('second@example.test',{exact:true}).waitFor();
    await settings.getByRole('button',{name:'Make primary',exact:true}).click();
    await expect(settings.getByRole('listitem').filter({has:page.getByText('second@example.test',{exact:true})})).toContainText('Primary');
    await expect(settings.getByRole('button',{name:'Remove',exact:true})).toBeDisabled();
    await settings.getByLabel('Add an email address').fill('new@example.test');
    await settings.getByRole('button',{name:'Send verification code'}).click();
    await settings.getByLabel('Verification code for new@example.test').fill('123456');
    await settings.getByRole('button',{name:'Verify email',exact:true}).click();
    const credential = settings.getByRole('listitem').filter({has:page.getByText('new@example.test',{exact:true})});
    await credential.getByRole('button',{name:'Remove',exact:true}).click();
    await credential.getByRole('button',{name:'Confirm removal'}).click();
    await expect(credential).toHaveCount(0);
    assert.ok(accountCalls.includes('verifyEmail'));
    await settings.getByRole('button',{name:'Link Google account',exact:true}).click();
    await settings.getByText('google fixture',{exact:true}).waitFor();
    await settings.getByRole('button',{name:'Link GitHub account',exact:true}).click();
    await settings.getByText('github fixture',{exact:true}).waitFor();
    await settings.getByRole('button',{name:'Link OpenID Connect account',exact:true}).click();
    await settings.getByText('oidc fixture',{exact:true}).waitFor();
    await settings.getByRole('button',{name:'Link SAML account',exact:true}).click();
    await settings.getByText('saml fixture',{exact:true}).waitFor();


    await expect(page.getByLabel('Display name', {exact:true})).toHaveValue('Alice');
    await page.getByLabel('Choose an image',{exact:true}).setInputFiles({name:'broken.png',mimeType:'image/png',buffer:Buffer.from('not an image')});
    await expect(page.locator('.picture [role=alert]')).toContainText('could not be opened');
    await expect(page.getByRole('button',{name:'Upload picture',exact:true})).toBeDisabled();
    const source = await page.evaluate(async () => {
      const canvas=document.createElement('canvas'); canvas.width=900; canvas.height=600;
      const ctx=canvas.getContext('2d'); const pixels=ctx.createImageData(900,600);
      for (let i=0;i<pixels.data.length;i+=4) { pixels.data[i]=Math.random()*255; pixels.data[i+1]=Math.random()*255; pixels.data[i+2]=Math.random()*255; pixels.data[i+3]=255; }
      ctx.putImageData(pixels,0,0);
      return canvas.toDataURL('image/png').split(',')[1];
    });
    assert.ok(Buffer.from(source,'base64').length > 65536);
    await page.getByLabel('Choose an image',{exact:true}).setInputFiles({name:'avatar.png',mimeType:'image/png',buffer:Buffer.from(source,'base64')});
    const thumbnail = page.getByRole('img',{name:'New avatar preview'});
    await expect(thumbnail).toBeVisible();
    assert.equal(uploadedPicture,undefined,'Choosing an image does not upload it');
    await page.getByRole('button',{name:'Cancel',exact:true}).click();
    await expect(thumbnail).toHaveCount(0);
    await expect(page.getByRole('button',{name:'Upload picture',exact:true})).toBeDisabled();
    await page.getByLabel('Choose an image',{exact:true}).setInputFiles({name:'avatar.png',mimeType:'image/png',buffer:Buffer.from(source,'base64')});
    await expect(thumbnail).toBeVisible();
    profiles.alice = {...profiles.alice,name:'Remote avatar edit'}; changed();
    await page.getByText('The profile was updated by someone else.',{exact:true}).waitFor();
    await expect(thumbnail).toBeVisible();
    profiles.alice = {...profiles.alice,name:'Alice'}; changed();
    await expect(page.getByText('The profile was updated by someone else.',{exact:true})).toHaveCount(0);
    const previewBytes = Buffer.from((await thumbnail.getAttribute('src')).split(',')[1],'base64');
    await page.getByRole('button',{name:'Upload picture',exact:true}).click();
    await page.getByText('Profile picture updated.',{exact:true}).waitFor();
    assert.ok(uploadedPicture.equals(previewBytes),'Uploaded bytes must exactly match the preview');
    await expect(thumbnail).toHaveCount(0);
    const dimensions = await page.evaluate(async base64 => {
      const bytes=Uint8Array.from(atob(base64), c=>c.charCodeAt(0));
      const image=await createImageBitmap(new Blob([bytes],{type:'image/jpeg'}));
      const result=[image.width,image.height]; image.close(); return result;
    },uploadedPicture.toString('base64'));
    assert.deepEqual(dimensions,[512,512]);
    await expect(page.locator('.picture [role=alert]')).toHaveCount(0);
    await expect(page.getByText('The profile was updated by someone else.',{exact:true})).toHaveCount(0);
    await expect(page.getByRole('img',{name:'Current avatar'})).toHaveAttribute('src',profiles.alice.pictureUrl);
    await expect(page.locator('.trigger .avatar img')).toHaveAttribute('src',profiles.alice.pictureUrl);
    assert.equal(profiles.bob.pictureUrl,undefined);
    await page.getByLabel('Handle', {exact:true}).fill('reserved_handle');
    await page.getByRole('button', {name:'Save profile',exact:true}).click();
    await expect(page.getByRole('alert')).toHaveText('That handle cannot be used.');
    assert.equal(profiles.alice.handle, 'alice', 'rejected profile edits do not change persisted values');
    await page.getByLabel('Display name', {exact:true}).fill('Alice renamed');
    await page.getByLabel('Handle', {exact:true}).fill('alice_renamed');
    await page.getByLabel('Pronouns', {exact:true}).selectOption('female');
    await page.getByRole('button', {name:'Save profile',exact:true}).click();
    await page.getByText('Profile saved.', {exact:true}).waitFor();
    await page.getByRole('button', {name:'Account: Alice renamed',exact:true}).waitFor();
    assert.equal((await rpcSession(context, proxy.origin)).account.key, accountKey);
    assert.equal(profiles.bob.name,'Bob');
    assert.equal(profiles.alice.pronoun,'female', 'typed pronouns map to the canonical profile option');
    await page.reload();
    await expect(page.getByLabel('Display name', {exact:true})).toHaveValue('Alice renamed');
    await expect(page.getByRole('button',{name:'Refresh',exact:true})).toHaveCount(0);
    await page.getByLabel('Display name',{exact:true}).fill('Unsaved draft');
    profiles.alice = {name:'Legacy edit',handle:'alice',pronoun:'neutral'}; changed();
    await page.getByText('The profile was updated by someone else.',{exact:true}).waitFor();
    await expect(page.getByLabel('Display name',{exact:true})).toHaveValue('Unsaved draft');
    await expect(page.getByRole('button',{name:'Save profile',exact:true})).toBeDisabled();
    await page.getByRole('button', {name:'Refresh',exact:true}).click();
    await expect(page.getByLabel('Display name', {exact:true})).toHaveValue('Legacy edit');
    await page.getByLabel('Display name', {exact:true}).fill('Alice');
    await page.getByRole('button', {name:'Save profile',exact:true}).click();
    await page.getByText('Profile saved.', {exact:true}).waitFor();
    await page.getByRole('link', {name:'Apps',exact:true}).click();
    await page.getByRole('heading', {name:'All apps'}).waitFor();
    assert.equal(new URL(page.url()).pathname,'/apps');
    await expect(page).toHaveTitle('Apps · Sandstorm');
    await expect(page.locator('.route-content')).toBeFocused();
    await expect(page.getByRole('link', {name:'Apps',exact:true})).toHaveAttribute('aria-current','page');
    await expect(page.getByRole('heading',{name:'Most used',exact:true})).toBeVisible();
    await expect(page.locator('[aria-labelledby=installed-apps-title] .app-tile').first()).toHaveAttribute('aria-label','Install from App Market');
    await expect(page.locator('[aria-labelledby=most-used-apps-title] .app-tile').first()).toHaveAttribute('aria-label','Open Popular editor');
    await expect(page.locator('#installed-apps-title .count')).toHaveText('101');
    const appPages = page.getByRole('navigation',{name:'Apps pages'});
    await appPages.getByRole('button',{name:'Next'}).click();
    await expect(appPages).toContainText('Page 2');
    await page.getByRole('searchbox',{name:'Search apps'}).fill('popular');
    await expect(page.locator('[aria-labelledby=installed-apps-title]').getByRole('link',{name:'Open Popular editor'})).toBeVisible();
    await page.getByRole('searchbox',{name:'Search apps'}).fill('');
    progress('Apps, installation, and grain creation');
    await page.screenshot({path:'/tmp/sandstorm-rust-ui-apps.png',fullPage:true});
    const shellOrigin = new URL(page.url()).origin;
    await page.route('https://apps.example.test/**', route => route.fulfill({body:'App market fixture'}));
    await page.getByRole('link',{name:'Install from App Market',exact:true}).click();
    await expect(page).toHaveURL('https://apps.example.test/?' + new URLSearchParams({host:shellOrigin}));
    await page.goBack();
    await page.getByRole('link',{name:'Available updates',exact:true}).click();
    await page.getByRole('button',{name:'Review update'}).click();
    await page.reload();
    installPermissions.canInstall = false;
    installPermissions.installReason = 'An invitation is required to install apps.';
    await expect(page.getByRole('button',{name:'Download app',exact:true})).toBeDisabled();
    await expect(page.getByText(installPermissions.installReason,{exact:true})).toBeVisible();
    assert.equal(installCalls.includes('download'), false);
    installPermissions.canInstall = true;
    installPermissions.installReason = '';
    await page.getByRole('button',{name:'Download app',exact:true}).click();
    await page.getByRole('button',{name:'Install app',exact:true}).waitFor();
    assert.equal(installState.installed,false,'download does not install without confirmation');
    await page.screenshot({path:'/tmp/sandstorm-rust-ui-install.png',fullPage:true});
    await page.getByRole('button',{name:'Install app',exact:true}).click();
    await expect(page.getByRole('alert')).toHaveText('Your account needs an invitation before you can install apps. Ask the server administrator to grant you access.');
    assert.equal(installState.installed,false);
    denyInstall = false;
    await page.getByRole('button',{name:'Install app',exact:true}).click();
    await page.getByText('Installed for your account.',{exact:true}).waitFor();
    await page.getByRole('button',{name:'Upgrade 2 existing grains',exact:true}).click();
    await expect(page.getByRole('button',{name:'Upgrade 2 existing grains',exact:true})).toHaveCount(0);
    await page.reload();
    await page.getByText('Installed for your account.',{exact:true}).waitFor();
    assert.equal(installCalls.filter(op=>op==='confirm').length,2);
    assert.equal(installCalls.filter(op=>op==='upgrade').length,1);
    await page.getByRole('button',{name:'Back to apps'}).click();
    await page.route('**/upload-package',route => route.fulfill({status:200,body:installId,headers:{'Access-Control-Allow-Origin':'*'}}));
    const chooser = page.waitForEvent('filechooser');
    await page.getByRole('button',{name:'Upload an SPK'}).click();
    await (await chooser).setFiles({name:'test.spk',mimeType:'application/octet-stream',buffer:Buffer.from('test package')});
    await page.getByText('Installed for your account.',{exact:true}).waitFor();
    assert.equal(installCalls.filter(op=>op==='upload').length,1);
    await page.getByRole('link', {name:'Apps',exact:true}).click();

    await page.reload();
    await page.getByRole('link', {name:'Open Test app',exact:true}).first().click();
    await expect.poll(() => new URL(page.url()).pathname).toBe('/apps/test-app');
    await expect(page.locator('.grain-item')).toHaveCount(1);
    await page.screenshot({path:'/tmp/sandstorm-rust-ui-app-detail.png',fullPage:true});
    await page.reload();
    await expect(page.locator('.grain-item')).toHaveCount(1);
    await page.getByRole('button', {name:'New grain',exact:true}).click();
    await page.getByLabel('Installed app action').selectOption('alice-action');
    await page.getByLabel('Grain title').fill('Denied creation');
    await page.getByRole('button', {name:'Create grain',exact:true}).click();
    await expect(page.getByRole('alert')).toHaveText('You must be invited to create grains.');
    assert.equal(creations,0,'a policy denial must not create or replay a grain');
    await expect(page.getByText('The request was not retried. Check your grains before creating another.')).toHaveCount(0);
    await page.getByRole('button', {name:'Dismiss',exact:true}).click();
    await page.getByLabel('Grain title').fill('Created in Rust');
    await page.getByRole('button', {name:'Create grain',exact:true}).click();
    await expect.poll(() => new URL(page.url()).pathname).toBe('/grain/alice-created');
    await page.locator('.open-grains li.current button').waitFor();
    await expect.poll(()=>liveGrains.size).toBe(1);
    assert.equal(creations,1);
    await page.locator('.open-grains li.current button').click();
    failCreation = true;
    await page.getByRole('link', {name:'Apps',exact:true}).click();
    await expect(page.getByText('Grain created.', {exact:true})).toHaveCount(0);
    await expect(page.getByRole('button', {name:'Open created grain',exact:true})).toHaveCount(0);
    await expect(page.getByRole('button', {name:'Create another grain',exact:true})).toHaveCount(0);
    await page.getByRole('link', {name:'Open Test app',exact:true}).first().click();
    await page.getByRole('button', {name:'New grain',exact:true}).click();
    await page.getByLabel('Installed app action').selectOption('alice-action');
    await page.getByLabel('Grain title').fill('Created in Rust');
    await page.getByRole('button', {name:'Create grain',exact:true}).click();
    await page.getByText('The request was not retried. Check your grains before creating another.').waitFor();
    await expect(page.getByRole('button', {name:'Create grain',exact:true})).toBeDisabled();
    assert.equal(creations,2);
    await page.getByRole('button', {name:'Check grains',exact:true}).click();
    assert.equal(creations,2);
    failCreation = false;
    await page.getByRole('link', {name:'Apps',exact:true}).click();
    await page.getByText('The request was not retried. Check your grains before creating another.').waitFor();
    await expect(page.getByRole('button', {name:'Create grain',exact:true})).toHaveCount(0);
    await page.getByRole('link', { name: 'Grains', exact: true }).click();
    await page.getByRole('link', { name: 'Alice grain', exact: true }).waitFor();
    sessionGate = Promise.withResolvers();
    await page.reload({waitUntil:'domcontentloaded'});
    await page.getByRole('status').filter({hasText:'Connecting to Sandstorm…'}).waitFor();
    await expect(page.getByText('You have no grains to show.', {exact:true})).toHaveCount(0);
    await page.screenshot({path:'/tmp/sandstorm-rust-ui-grains-loading.png'});
    sessionGate.resolve();
    sessionGate = undefined;
    await page.getByRole('link', { name: 'Alice grain', exact: true }).waitFor();
    await expect(page.locator('.grain-skeleton')).toHaveCount(0);
    assert.equal(new URL(page.url()).pathname, '/grains');
    assert.equal(await page.getByRole('link', { name: 'Alice grain', exact: true }).getAttribute('href'), '/grain/alice-grain');
    assert.equal(await page.getByRole('link', { name: 'Bob grain', exact: true }).count(), 0);
    await page.locator('.grain-item').getByText('Owned by you', { exact: true }).waitFor();
    assert.equal(await page.locator('.grain-item .grain-name').first().innerText(), 'Zebra shared');
    await expect(page.getByText('0 / 2 selected', {exact:true})).toBeVisible();
    await page.screenshot({path:'/tmp/sandstorm-rust-ui-grains.png',fullPage:true});
    await page.getByLabel('Sort by').selectOption('title');
    assert.equal(await page.locator('.grain-item .grain-name').first().innerText(), 'Alice grain');
    await page.getByRole('checkbox', {name:'Select Alice grain',exact:true}).check();
    await expect(page.getByText('1 / 2 selected', {exact:true})).toBeVisible();
    await page.getByLabel('Filter shown grains').fill('editor');
    await expect(page.getByText('0 / 1 selected', {exact:true})).toBeVisible();
    await expect(page.locator('.grain-item')).toHaveCount(1);
    await page.getByLabel('Filter shown grains').fill('');
    await page.getByLabel('Show', { exact: true }).selectOption('shared');
    assert.equal(await page.locator('.grain-item .grain-name').innerText(), 'Zebra shared');
    await page.getByLabel('Show', { exact: true }).selectOption('all');
    await page.getByLabel('Filter shown grains').fill('nothing matches');
    await page.getByText('No matching grains.', { exact: true }).waitFor();
    await page.getByLabel('Filter shown grains').fill('');
    await serveProbe(page, './resource-probe.ts', 'resource-probe.js');
    assert.equal(await page.evaluate(() => import('/resource-probe.js').then(probe => probe.resources())), true,
      'action selectors are account-bound and view references open independent reusable leases');
    await expect.poll(() => liveGrains.size).toBe(0);
    await serveProbe(page, './grain-session-probe.ts', 'grain-session-probe.js');
    await page.evaluate(() => import('/grain-session-probe.js').then((probe) => probe.open()));
    await expect.poll(() => liveGrains.size).toBe(1);
    await page.evaluate(() => import('/grain-session-probe.js').then((probe) => probe.release()));
    await expect.poll(() => liveGrains.size).toBe(0);
    await page.evaluate(() => import('/grain-session-probe.js').then((probe) => probe.disconnect()));
    assert.equal(await page.evaluate(() => import('/grain-session-probe.js').then(probe => probe.closedSharing())), true,
      'retained sharing capabilities lose authority when their grain closes');
    await expect.poll(() => liveGrains.size).toBe(0);

    const collection = await context.newPage();
    await collection.goto(proxy.origin+'/grain/alice-hidden');
    await collection.getByRole('button',{name:'Download backup',exact:true}).click();
    const warningDialog = collection.getByRole('dialog',{name:'Download backup',exact:true});
    await expect(warningDialog).toContainText('Linked grains are not included.');
    assert.equal(backups,0);
    await warningDialog.getByRole('button',{name:'Close',exact:true}).click();
    assert.equal(backups,0);
    await collection.close();
  }

  async function grainManagement() {
    progress('Grain management and backups');
    // Bulk management, explicit permanent deletion, partial failure, and a
    // legacy-side change arriving through the existing list subscription.
    const management=await context.newPage();
    // Track distinct scripts. Chromium may retry the deliberately aborted
    // Powerbox request, which is still the same lazy import.
    const grainChunks = new Map();
    management.on('request', request => {
      const chunk = new URL(request.url()).pathname.match(/\/(GrainFrame|SharedGrain|PowerboxDialog|SharingDialog)-[^/]+\.js$/);
      if (chunk) grainChunks.set(request.url(), chunk[1]);
    });
    // Make the pre-session layout visible even on a fast local connection.
    sessionGate = Promise.withResolvers();
    await management.goto(proxy.origin+'/grains');
    await expect(management.locator('.connection-loading')).toBeVisible();
    const content = management.locator('.route-content');
    const loading = await content.boundingBox();
    sessionGate.resolve();
    sessionGate = undefined;
    const move = management.getByRole('button',{name:'Move to Trash',exact:true});
    const restoreBackup = management.getByRole('button',{name:'Restore backup',exact:true});
    const trashLink = management.getByRole('link',{name:'Trash',exact:true});
    await expect(restoreBackup).toBeVisible();
    const logoUrl = await management.locator('.brand-logo').getAttribute('src');
    await expect(management.locator('link[rel="icon"]')).toHaveAttribute('href', logoUrl);
    await expect.poll(() => management.locator('.brand-logo').evaluate(img => img.naturalWidth)).toBeGreaterThan(0);
    await expect(management.locator('.grain-item .grain-name img').first()).toHaveAttribute('loading', 'lazy');
    const loaded = await content.boundingBox();
    assert.equal(loaded.x, loading.x, 'loading content reserves the sidebar width');
    assert.equal(loaded.y, loading.y, 'the top bar stays the same height');
    await expect(management.getByRole('columnheader',{name:'Size'})).toBeVisible();
    const size = management.locator('.grain-item').filter({hasText:'Alice grain'}).locator('.size');
    await expect(size).toHaveText('5 GB');
    await expect(management.locator('.grain-item').filter({hasText:'Zebra shared'}).locator('.size')).toHaveText('—');
    const appHeader = management.getByRole('columnheader',{name:'App',exact:true});
    const viewport = management.viewportSize();
    for (const width of [viewport.width, 430, 375, 320]) {
      await management.setViewportSize({...viewport,width});
      const heading = management.locator('th.last-used');
      await expect(heading).toHaveText('Last used');
      if (width === viewport.width) {
        await expect(appHeader).toBeVisible();
        const title = management.locator('.grain-item .grain-name > span').first();
        const fits = await title.evaluate(span => {
          const original = span.firstChild.data;
          try {
            span.firstChild.data = 'Quarterly planning and budget review — notes and follow-up tasks';
            return span.scrollWidth <= span.clientWidth;
          } finally { span.firstChild.data = original; }
        });
        assert.ok(fits, 'a long grain name fits when metadata is short');
      } else {
        await expect(heading).toHaveCSS('position','static');
        await expect(management.locator('th.size')).toHaveCSS('position','absolute');
        await expect(appHeader).toHaveCount(0);
        await expect(management.locator('td.app-name').first()).toBeHidden();
      }
      await expect(size).toBeVisible();
      const bounds = await size.boundingBox();
      assert.ok(bounds.x >= 0 && bounds.x + bounds.width <= width);
      const [left,restore,trash,row,count] = await Promise.all(
        [move,restoreBackup,trashLink,management.locator('.grain-tools'),management.locator('.selection-count')].map(item => item.boundingBox()));
      const aligned = (a,b) => Math.abs(a.y + a.height/2 - b.y - b.height/2) < 1;
      const suffix = management.locator('.selection-count span');
      assert.ok(aligned(count,left) && aligned(left,restore));
      assert.ok(count.x + count.width <= left.x && left.x + left.width <= restore.x);
      assert.ok(Math.abs(trash.x + trash.width - row.x - row.width) < 1);
      if (width === viewport.width) {
        await expect(suffix).toHaveCSS('position','static');
        assert.ok(aligned(restore,trash) && restore.x + restore.width <= trash.x);
        await management.getByRole('button',{name:'Collapse sidebar'}).click();
      } else {
        await expect(suffix).toHaveCSS('clip-path','inset(50%)');
        const [search,show,sort,check,name,last] = await Promise.all(
          ['#grain-search','#grain-ownership','#grain-sort','thead th:first-child','thead th:nth-child(2)','th.last-used']
            .map(selector => management.locator(selector).boundingBox()));
        assert.equal(check.height, name.height);
        assert.equal(check.height, last.height);
        assert.ok(search.y + search.height <= show.y && trash.y + trash.height <= left.y);
        assert.ok(aligned(show,sort) && aligned(sort,trash));
        assert.ok(show.x + show.width <= sort.x && sort.x + sort.width <= trash.x);
        assert.ok(Math.abs(restore.x + restore.width - row.x - row.width) < 1);
      }
    }
    await management.setViewportSize(viewport);
    await management.getByRole('button',{name:'Expand sidebar'}).click();
    await expect(appHeader).toBeVisible();
    grainSize = 0; changed();
    await expect(size).toHaveText('0 B');
    grainSize = undefined; changed();
    await expect(size).toHaveText('—');
    assert.equal(grainChunks.size, 0);
    await management.getByRole('link',{name:'Alice grain',exact:true}).click();
    await management.frameLocator('iframe').getByRole('heading',{name:'Embedded test grain'}).waitFor();
    assert.equal(grainChunks.size, 0);

    await expect(management.locator('link[rel=manifest]')).toHaveAttribute('href', '/manifest.json');
    await expect.poll(() => management.evaluate(() => !!navigator.serviceWorker.controller)).toBe(true);
    // Capture a browser prompt before loading the component. Headless Chromium
    // does not offer an OS installation prompt on its own.
    await management.evaluate(() => {
      Object.defineProperty(navigator, 'install', {value:undefined});
      const event = Object.assign(new Event('beforeinstallprompt', {cancelable:true}), {
        platforms:['webapp'], userChoice:Promise.resolve({outcome:'dismissed'}),
        prompt:async () => { window.promptShown = true; },
      });
      window.dispatchEvent(event);
    });
    await management.getByRole('button', {name:'Account: Alice'}).click();
    assert.equal(await management.evaluate(() => !!customElements.get('pwa-install')), false);
    await management.getByRole('button', {name:'Install Sandstorm'}).click();
    const shellDialog = management.locator('pwa-install');
    await expect(shellDialog).toHaveJSProperty('name', 'Sandstorm');
    await shellDialog.getByRole('button',{name:'Install',exact:true}).click({timeout:5000});
    await expect.poll(() => management.evaluate(() => window.promptShown)).toBe(true);

    await context.addInitScript(() => {
      if (location.search.includes('sandstorm-pin=')) {
        Object.defineProperty(navigator, 'install', {value:async (...args) => { window.installArgs = args; }});
      }
    });
    const installation = context.waitForEvent('page');
    await management.getByRole('button', {name:'Pin to home screen'}).click();
    const pin = await installation;
    await expect(pin.getByRole('heading', {name:'Alice grain'})).toBeVisible();
    await expect(pin).toHaveURL(proxy.origin + '/grain/alice-grain/');
    const manifest = await pin.evaluate(async () => {
      const response = await fetch(document.querySelector('link[rel=manifest]').href);
      return response.json();
    });
    assert.equal(manifest.name, 'Alice grain');
    assert.equal(manifest.start_url, '/grain/alice-grain/');
    assert.deepEqual(manifest.icons.map(icon => icon.sizes), ['192x192','512x512']);
    // The grid artwork is blue. The small toolbar icon is orange.
    await expect(pin.locator('link[rel=apple-touch-icon]')).toHaveAttribute('href', manifest.icons[1].src);
    for (const {src} of manifest.icons) {
      const pixel = await pin.evaluate(async url => {
        const image = new Image();
        image.src = url;
        await image.decode();
        const ctx = document.createElement('canvas').getContext('2d');
        ctx.drawImage(image, 0, 0, 100, 100);
        return [...ctx.getImageData(50, 50, 1, 1).data];
      }, src);
      assert.deepEqual(pixel, [0, 0, 255, 255]);
    }
    const grainDialog = pin.locator('pwa-install');
    await expect(grainDialog).toHaveJSProperty('name', 'Alice grain');
    await expect(grainDialog).toHaveJSProperty('icon', manifest.icons[0].src);
    await expect(grainDialog).toHaveJSProperty('isDialogHidden', true);
    assert.equal(await pin.evaluate(() => window.installArgs), undefined);
    await pin.locator('main').getByRole('button',{name:'Install',exact:true}).click({timeout:5000});
    await expect.poll(() => pin.evaluate(() => window.installArgs)).toEqual([]);
    await expect(pin.getByRole('status')).toHaveText('Shortcut installed.');
    // The handler calls window.close() before Chromium may acknowledge the click.
    const back = pin.getByRole('link', {name:'Back to grain'});
    await expect(back).toBeVisible();
    await Promise.all([
      pin.waitForEvent('close', {timeout:5000}),
      back.click({noWaitAfter:true, timeout:5000}).catch(error => {
        if (!pin.isClosed() || !error.message.includes('Target page, context or browser has been closed')) throw error;
      }),
    ]);
    await expect(management.frameLocator('iframe').getByRole('heading',{name:'Embedded test grain'})).toBeVisible();

    // Model an installed app with copied cookies and no other browser storage.
    const installed = await browser.newContext({storageState:{cookies:await context.cookies(proxy.origin), origins:[]}});
    await installed.addInitScript(() => Object.defineProperty(navigator, 'standalone', {value:true}));
    const launch = await installed.newPage();
    await launch.goto(proxy.origin + manifest.start_url);
    await launch.frameLocator('iframe').getByRole('heading',{name:'Embedded test grain'}).waitFor();
    await expect(launch).toHaveURL(proxy.origin + manifest.start_url);
    await launch.getByRole('button', {name:'Account: Alice'}).click();
    await expect(launch.getByRole('button', {name:'Install Sandstorm'})).toHaveCount(0);
    await installed.clearCookies();
    const deepLink = proxy.origin + manifest.start_url + 'notes?setup=1#email=notes&code=section';
    await launch.goto(deepLink);
    await expect(launch.getByText('Sign in to open this grain.')).toBeVisible();
    await launch.getByRole('button', {name:'Alice (admin)', exact:true}).click();
    await launch.frameLocator('iframe').getByRole('heading',{name:'Embedded test grain'}).waitFor();
    await expect(launch).toHaveURL(deepLink);
    await installed.close();

    // A failed lazy import must answer the app instead of leaving its RPC pending.
    const powerboxDownload = Promise.withResolvers();
    await management.route('**/PowerboxDialog-*.js', async route => {
      await powerboxDownload.promise;
      await route.abort();
    });
    const appBody = management.frameLocator('iframe').locator('body');
    const loadingDialog = management.getByRole('dialog',{name:'Capability request'});
    await appBody.evaluate(() => parent.postMessage({powerboxRequest:{rpcId:'load-cancel',query:[]}}, '*'));
    await expect(loadingDialog.getByRole('status')).toContainText('Loading connection options');
    await loadingDialog.getByRole('button',{name:'Close request'}).click();
    await expect.poll(() => appBody.evaluate(() => window.reply)).toEqual({rpcId:'load-cancel',canceled:true});
    await appBody.evaluate(() => parent.postMessage({powerboxRequest:{rpcId:'load-failure',query:[]}}, '*'));
    await expect(loadingDialog).toBeVisible();
    powerboxDownload.resolve();
    await expect.poll(() => appBody.evaluate(() => window.reply)).toEqual({
      rpcId: 'load-failure', error: 'Could not load the Powerbox dialog.',
    });
    await expect(loadingDialog).toHaveCount(0);
    const tasksButton = management.getByRole('button',{name:'Scheduled tasks',exact:true});
    const grainHeader = management.locator('header.has-grain');
    const grainMenu = management.getByRole('button',{name:'Grain actions',exact:true});
    async function checkToolbar(width, collapsed) {
      await management.setViewportSize({...viewport, width});
      await expect(grainHeader.locator('.account-name')).toBeVisible();
      await expect(grainHeader.locator('.caret')).toBeVisible({visible: width > 600});
      await expect.poll(() => grainHeader.evaluate(header => {
        const box = selector => header.querySelector(selector).getBoundingClientRect();
        const brand = box('.brand');
        const title = box('.grain-title h2');
        const tools = box('.grain-actions');
        const account = box('.topbar-actions');
        return {
          singleRow: title.top < brand.bottom && tools.top < brand.bottom && tools.bottom > brand.top,
          fits: title.width > 0 && title.right <= tools.left && tools.right <= account.left && header.scrollWidth <= innerWidth,
          collapsed: box('.menu-trigger').width > 0,
        };
      })).toEqual({singleRow:true, fits:true, collapsed});
    }
    await checkToolbar(768, false);
    await checkToolbar(640, true);
    const logo = grainHeader.locator('.brand-logo');
    const grainIcon = grainHeader.locator('.grain-icon');
    const logoBox = await logo.boundingBox();
    for (const width of [601, 600, 599]) {
      await checkToolbar(width, true);
      assert.deepEqual(await logo.boundingBox(), logoBox);
      await expect(grainIcon).toBeVisible({visible: width >= 600});
    }
    await checkToolbar(601, true);
    await management.getByRole('button',{name:'Collapse sidebar'}).click();
    await checkToolbar(640, false);
    await checkToolbar(320, true);
    await checkToolbar(640, false);
    await management.getByRole('button',{name:'Expand sidebar'}).click();
    await checkToolbar(375, true);
    await grainMenu.click();
    const actionPanel = management.getByRole('dialog',{name:'Grain actions'});
    await expect(actionPanel.getByRole('button')).toHaveText([
      'Open debug log', 'Scheduled tasks', 'Clone grain', 'Download backup', 'Restart app', 'Pin to home screen', 'Share', 'Who has access', 'Move to Trash',
    ]);
    await context.addInitScript(emulateIPhone, true);
    const mobileInstallation = context.waitForEvent('page');
    await actionPanel.getByRole('button',{name:'Pin to home screen'}).click();
    const mobilePin = await mobileInstallation;
    await expect(mobilePin.getByRole('status')).toContainText('Tap Share');
    await expect(mobilePin.locator('pwa-install')).toHaveJSProperty('isDialogHidden', true);
    await expect(mobilePin.locator('main button')).toBeHidden();
    await mobilePin.close();
    await grainMenu.click();
    assert.deepEqual([...grainChunks.values()], ['PowerboxDialog']);
    await actionPanel.getByRole('button',{name:'Share',exact:true}).click();
    await expect(actionPanel).toBeHidden();
    const mobileSharing = management.getByRole('dialog',{name:'Sharing'});
    await mobileSharing.getByLabel('Link label').fill('Preserve this draft');
    assert.deepEqual([...grainChunks.values()], ['PowerboxDialog', 'SharingDialog']);
    await management.setViewportSize(viewport);
    await expect(mobileSharing.getByLabel('Link label')).toHaveValue('Preserve this draft');
    await management.keyboard.press('Escape');
    await expect(mobileSharing).toBeHidden();
    await expect(tasksButton).not.toHaveAttribute('title');
    await tasksButton.hover();
    const tip = management.getByRole('tooltip');
    await expect(tip).toHaveText('Scheduled tasks');
    const taskBox = await tasksButton.boundingBox();
    assert.ok((await tip.boundingBox()).y > taskBox.y + taskBox.height);
    const bar = await management.locator('header').first().boundingBox();
    const notch = await tip.locator('svg').boundingBox();
    assert.ok(notch.y < bar.y + bar.height && notch.y + notch.height > bar.y + bar.height);
    await management.keyboard.press('Escape');
    await expect(tip).toHaveCount(0);
    await expect(tasksButton).toHaveText('');
    await expect(tasksButton.locator('svg')).toBeVisible();
    const tasksDialog = management.getByRole('dialog',{name:'Scheduled tasks'});
    const accountMenu = management.locator('.account-menu');
    await management.getByRole('button',{name:'Account: Alice',exact:true}).click();
    await expect(accountMenu).toBeVisible();
    await tasksButton.hover();
    await expect(tip).toHaveText('Scheduled tasks');
    await tasksButton.click();
    await expect(tasksDialog).toBeVisible();
    await expect(accountMenu).toBeHidden();
    await management.getByRole('button',{name:'Notifications',exact:true}).click();
    const preview = management.getByRole('dialog',{name:'Notifications',exact:true});
    await expect(preview).toBeVisible();
    await expect(tasksDialog).toBeHidden();
    await tasksButton.click();
    await expect(preview).toBeHidden();
    await expect(tasksDialog).toBeVisible();
    await expect(management.locator('[data-dialog-overlay]')).toHaveCount(0);
    await expect(tasksDialog.locator('[data-arrow]')).toBeVisible();
    await expect.poll(async () => (await tasksDialog.boundingBox()).y).toBeGreaterThan(taskBox.y + taskBox.height);
    await management.frameLocator('iframe').locator('body').click({position:{x:5,y:5}});
    await expect(tasksDialog).toHaveCount(0);
    await management.getByRole('button',{name:'Rename grain',exact:true}).click();
    const renameDialog = management.getByRole('dialog',{name:'Rename grain',exact:true});
    await expect(renameDialog).toBeVisible();
    // Press on the backdrop above the cross-origin grain. The shell must
    // receive the release, even when the mouse button is held down.
    const frameBox = await management.locator('iframe').boundingBox();
    await management.mouse.move(frameBox.x + 12, frameBox.y + 12);
    await management.mouse.down();
    await management.clock.runFor(100);
    await expect(renameDialog).toBeVisible({timeout:500});
    await management.mouse.up();
    await expect(renameDialog).toHaveCount(0);
    await management.mouse.move(50, 20, {steps:12});
    assert.equal(await management.evaluate(() => getSelection().toString()), '');
    await tasksButton.click();
    await tasksDialog.getByRole('button',{name:'Close',exact:true}).click();
    await expect(tasksDialog).toHaveCount(0);
    await tasksButton.click();
    await expect(tasksDialog).toBeVisible();
    await management.keyboard.press('Escape');
    await expect(tasksDialog).toHaveCount(0);
    await context.route('**/api/grains/alice-grain/log', route =>
      route.fulfill({contentType:'text/plain',body:'Sample grain output'}));
    const grainUrl = management.url();
    const debugLog = management.getByRole('button',{name:'Open debug log'});
    await debugLog.hover();
    await expect(tip).toHaveText('Open debug log');
    await debugLog.click();
    const logPanel = management.getByRole('dialog',{name:'Grain debug log'});
    await expect(logPanel.getByRole('region')).toHaveText('Sample grain output');
    await expect(tip).toHaveCount(0);
    await expect(management).toHaveURL(grainUrl);
    await management.keyboard.press('Escape');
    await expect(logPanel).toHaveCount(0);
    await expect(debugLog).toBeFocused();
    await debugLog.click();
    await expect(logPanel.getByText('Alice grain')).toHaveCount(0);
    const [popup] = await Promise.all([
      management.waitForEvent('popup'),
      logPanel.getByRole('button',{name:'Pop out debug log'}).click(),
    ]);
    await expect(logPanel).toHaveCount(0);
    await expect(popup).toHaveURL(proxy.origin + '/grainlog/alice-grain');
    for (const reload of [false,true]) {
      if (reload) await popup.reload();
      await expect(popup.getByRole('region',{name:'Grain debug log'})).toHaveText('Sample grain output');
      await expect(popup.getByRole('heading',{name:'Debug log for Alice grain'})).toBeVisible();
      await expect(popup.getByRole('button',{name:'Pop out debug log'})).toHaveCount(0);
      await expect(popup.locator('header,aside,nav,iframe')).toHaveCount(0);
    }
    await popup.close();
    await expect(management).toHaveURL(grainUrl);
    await management.setViewportSize({width:375,height:600});
    await grainMenu.click();
    await actionPanel.getByRole('button',{name:'Open debug log'}).click();
    await expect(logPanel.getByRole('region')).toHaveText('Sample grain output');
    await expect.poll(async () => {
      const box = await logPanel.boundingBox();
      return box.x >= 0 && box.x + box.width <= 375 && box.y + box.height <= 600;
    }).toBe(true);
    await logPanel.getByRole('button',{name:'Close debug log'}).click();
    await expect(logPanel).toHaveCount(0);
    await expect(grainMenu).toBeFocused();
    await management.setViewportSize(viewport);
    await debugLog.click();
    await expect(logPanel).toBeVisible();
    await management.frameLocator('iframe').locator('body').click({position:{x:5,y:5}});
    await expect(logPanel).toHaveCount(0);
    const panels = management.getByRole('dialog');
    for (const name of ['Share', 'Who has access', 'Open debug log', 'Scheduled tasks']) {
      const trigger = management.getByRole('button',{name,exact:true});
      await trigger.click();
      await expect(trigger).toHaveAttribute('aria-expanded','true');
      await expect(panels).toHaveCount(1);
    }
    await expect(tasksDialog).toBeVisible();
    await management.getByRole('button',{name:'Download backup',exact:true}).hover();
    await expect(tip).toHaveText('Download backup');
    // Check the actual stacking order where the tooltip overlaps the open panel.
    await expect.poll(() => tip.evaluate(el => {
      const {x, y, width, height} = el.getBoundingClientRect();
      return document.elementsFromPoint(x + width / 2, y + height / 2)
        .filter(node => node.matches('[role="tooltip"], [role="dialog"]'))
        .map(node => node.getAttribute('role'));
    })).toEqual(['tooltip', 'dialog']);
    await management.mouse.down();
    await management.clock.runFor(100); // Hold through the outside-pointer dismissal delay.
    await expect(tasksDialog).toBeVisible();
    await management.mouse.up();
    const backupDialog = management.getByRole('dialog',{name:'Download backup',exact:true});
    await expect(backupDialog).toHaveCSS('animation-name','none');
    await expect.poll(() => backups).toBe(1);
    await tasksButton.click();
    await expect(tasksDialog).toBeVisible();
    await management.getByRole('button',{name:'Download backup',exact:true}).click();
    await expect(backupDialog.getByText('Preparing backup…')).toBeVisible();
    firstBackup.resolve();
    const backupLink = backupDialog.getByRole('link',{name:'Download ZIP',exact:true});
    await backupLink.waitFor();
    await expect(tasksDialog).toHaveCount(0);
    await expect(tasksButton).toHaveAttribute('aria-expanded','false');
    await expect(panels).toHaveCount(1);
    await expect(backupDialog.locator('[data-arrow]')).toBeVisible();
    await expect(management.locator('[data-dialog-overlay]')).toHaveCount(0);
    assert.equal(backups, 1, 'reopening the pending backup must reuse its request');
    const abandonedPath = await backupLink.getAttribute('href');
    await management.keyboard.press('Escape');
    await expect(backupDialog).toHaveCount(0);
    await expect(panels).toHaveCount(0);
    await tasksButton.click();
    await expect(tasksDialog).toBeVisible();
    await tasksButton.click();
    await expect(panels).toHaveCount(0);
    const expiredId = abandonedPath.split('/').pop();
    assert.ok(backupFiles.delete(expiredId));
    await rm(join(directory,expiredId));
    await management.getByRole('button',{name:'Download backup',exact:true}).click();
    await backupLink.waitFor();
    const backupPath = await backupLink.getAttribute('href');
    assert.notEqual(backupPath,abandonedPath);
    assert.match(backupPath,/^\/download-backup\//);
    assert.equal((await context.request.head(proxy.origin+backupPath,{ignoreHTTPSErrors:true})).status(),405);
    const stranger = await browser.newContext({ignoreHTTPSErrors:true});
    assert.equal((await stranger.request.get(proxy.origin+backupPath)).status(),401);
    await stranger.close();
    const downloadEvent = management.waitForEvent('download');
    await backupDialog.getByRole('link',{name:'Download ZIP',exact:true}).click();
    const download = await downloadEvent;
    assert.equal(download.suggestedFilename(),'backup.zip');
    assert.equal(await download.failure(),null);
    assert.equal(backups,2);
    assert.equal((await context.request.get(proxy.origin+backupPath,{ignoreHTTPSErrors:true})).status(),404);
    await expect(management.locator('iframe')).toHaveCount(1);
    const beforeRestart = await management.locator('iframe').getAttribute('src');
    await management.frameLocator('iframe').getByLabel('App state').fill('unsaved');
    await management.frameLocator('iframe').locator('body').evaluate(()=>parent.postMessage({setPath:'/current?edit=1#section'},'*'));
    await management.waitForURL('**/grain/alice-grain/current?edit=1#section');
    const restartButton = management.getByRole('button',{name:'Restart app',exact:true});
    const frame = management.locator('iframe');
    const originalFrame = await frame.elementHandle();
    stallAssets = true;
    await restartButton.click();
    await expect.poll(()=>restarts).toBe(1);
    await expect(management.frameLocator('iframe').getByLabel('App state')).toHaveValue('');
    const afterRestart = new URL(await frame.getAttribute('src'));
    assert.equal(afterRestart.searchParams.get('sessionid'),new URL(beforeRestart).searchParams.get('sessionid'));
    assert.equal(afterRestart.searchParams.get('path'),'/current?edit=1#section');
    await expect(restartButton).toBeDisabled();
    await originalFrame.evaluate(node => node.dispatchEvent(new Event('load')));
    await expect(frame).toHaveAttribute('aria-busy','true');

    await management.clock.fastForward(15_000);
    const retry = management.getByRole('button',{name:'Retry reload'});
    await expect(retry).toBeVisible();
    const firstReload = await frame.elementHandle();
    await retry.click();
    await expect.poll(() => firstReload.evaluate(node => node.isConnected)).toBe(false);
    await management.frameLocator('iframe').getByRole('heading',{name:'Embedded test grain'}).waitFor();
    assert.equal(await frame.getAttribute('src'),afterRestart.href);
    assert.equal(restarts,1,'Retry reload must reuse the session without restarting the supervisor');
    await firstReload.evaluate(node => node.dispatchEvent(new Event('load')));
    await expect(restartButton).toBeDisabled();
    await management.clock.fastForward(15_000);
    await management.getByRole('button',{name:'Show app',exact:true}).click();
    await expect(management.locator('.frame-loading')).toHaveCount(0);
    await expect(restartButton).toBeEnabled();
    releaseAssets();
    await expect.poll(() => management.frameLocator('iframe').locator('body').evaluate(() => document.readyState)).toBe('complete');

    stallAssets = true;
    await restartButton.click();
    await expect.poll(() => restarts).toBe(2);
    await expect(frame).toHaveAttribute('aria-busy','true');
    releaseAssets();
    await expect(restartButton).toBeEnabled();
    await expect(management.locator('.frame-loading')).toHaveCount(0);

    await management.getByRole('link',{name:'Grains',exact:true}).click();
    await management.getByLabel('Sort by',{exact:true}).selectOption('title');
    await management.getByRole('checkbox',{name:'Select all shown grains'}).check();
    managementFailure=true;
    await management.getByRole('button',{name:'Move to Trash',exact:true}).click();
    await expect(management.getByRole('alert')).toContainText('You cannot change this grain');
    await expect(management.getByText('1 grain moved to Trash.',{exact:true})).toBeVisible();
    managementFailure=false;
    await management.getByRole('checkbox',{name:'Select Zebra shared',exact:true}).check();
    await management.getByRole('button',{name:'Move to Trash',exact:true}).click();
    await expect(management.locator('iframe')).toHaveCount(0);
    await expect(management.getByRole('checkbox',{name:'Select Zebra shared',exact:true})).toHaveCount(0);
    await management.getByRole('link',{name:'Trash',exact:true}).click();
    await management.getByRole('checkbox',{name:'Select all shown grains'}).check();
    await management.getByRole('button',{name:'Restore',exact:true}).click();
    await expect(management.getByText('2 grains restored.',{exact:true})).toBeVisible();
    const backToGrains = management.getByRole('link',{name:'Back to Grains',exact:true});
    await expect(backToGrains).toHaveAttribute('href','/grains');
    await backToGrains.click();
    await expect(management).toHaveURL(proxy.origin+'/grains');
    await expect(trashLink).toBeVisible();
    await management.getByRole('checkbox',{name:'Select all shown grains'}).check();
    await management.getByRole('button',{name:'Move to Trash',exact:true}).click();
    await expect(management.getByText('2 grains moved to Trash.',{exact:true})).toBeVisible();
    await management.getByRole('link',{name:'Trash',exact:true}).click();
    await management.reload();
    await management.getByRole('checkbox',{name:'Select all shown grains'}).check();
    await management.getByRole('button',{name:'Delete permanently',exact:true}).click();
    const removeDialog=management.getByRole('dialog',{name:'Delete permanently?',exact:true});
    await expect(removeDialog).toContainText('Forget access');
    await removeDialog.getByRole('button',{name:'Cancel',exact:true}).click();
    assert.equal(grainStates.get('alice-grain'),'trashed');
    await management.getByRole('button',{name:'Delete permanently',exact:true}).click();
    await removeDialog.getByRole('button',{name:'Confirm permanent deletion',exact:true}).click();
    await expect(management.getByText('Trash is empty.',{exact:true})).toBeVisible();
    assert.equal(grainStates.get('alice-extra'),'unavailable');
    trashPageSize = 1;
    grainStates.set('alice-extra','trashed');
    for (const operation of ['Restore','Delete permanently']) {
      grainStates.set('alice-grain','trashed');
      changed();
      const pager = management.getByRole('navigation',{name:'Grains pages'});
      await pager.getByRole('button',{name:'Next'}).click();
      await expect(pager).toContainText('Page 2');
      await management.getByRole('checkbox',{name:'Select Alice grain',exact:true}).check();
      await management.getByRole('button',{name:operation,exact:true}).click();
      if (operation === 'Delete permanently') {
        await removeDialog.getByRole('button',{name:'Confirm permanent deletion'}).click();
      }
      await expect(management.getByRole('checkbox',{name:'Select Zebra shared',exact:true})).toBeVisible();
      await expect(pager).toHaveCount(0);
    }
    grainStates.clear();changed();
    await management.getByRole('link',{name:'Grains',exact:true}).click();
    await management.getByRole('link',{name:'Alice grain',exact:true}).click();
    await management.frameLocator('iframe').getByRole('heading',{name:'Embedded test grain'}).waitFor();
    await management.getByRole('link',{name:'Grains',exact:true}).click();
    grainStates.set('alice-grain','trashed');
    for(const [handle,id] of grainSessions)if(id==='alice-grain')liveGrains.delete(handle);
    changed();
    await expect(management.getByRole('link',{name:'Alice grain',exact:true})).toHaveCount(0);
    await expect(management.locator('iframe')).toHaveCount(0,{timeout:20000});
    await expect.poll(()=>management.evaluate(()=>Object.keys(sessionStorage).filter(key=>key.startsWith('sandstorm.workspace.grains.')).flatMap(key=>JSON.parse(sessionStorage.getItem(key))).some(tab=>tab.id==='alice-grain'))).toBe(false);
    grainStates.clear();changed();
    await management.reload();
    await management.getByRole('link',{name:'Alice grain',exact:true}).waitFor();
    await expect(management.locator('iframe')).toHaveCount(0);
    await management.getByRole('link', {name:'Zebra shared', exact:true}).click();
    const toolbarTrash = management.locator('header').getByRole('button', {name:'Move to Trash', exact:true});
    await toolbarTrash.click();
    const confirmTrash = management.getByRole('dialog', {name:'Move to Trash?'});
    await expect(confirmTrash).toContainText('Zebra shared');
    await confirmTrash.getByRole('button', {name:'Cancel'}).click();
    await expect(confirmTrash).toHaveCount(0);
    await expect(management.locator('iframe')).toHaveCount(1);
    await toolbarTrash.click();
    managementFailure = true;
    await confirmTrash.getByRole('button', {name:'Move to Trash'}).click();
    await expect(confirmTrash.getByRole('alert')).toContainText('You cannot change this grain');
    managementFailure = false;
    await confirmTrash.getByRole('button', {name:'Move to Trash'}).click();
    await expect(management).toHaveURL(proxy.origin + '/grains');
    await expect(management.locator('iframe')).toHaveCount(0);
    await trashLink.click();
    await expect(management.getByRole('checkbox', {name:'Select Zebra shared'})).toBeVisible();
    await management.close();
  }

  async function workspaceAndPowerbox() {
    progress('Workspace restoration and iframe loading');
    // Each browser tab owns its reload workspace; shared authentication does
    // not share the open-grain list.
    const workspacePage=await context.newPage();
    await workspacePage.goto(proxy.origin+'/grains');
    await expect(workspacePage.locator('iframe')).toHaveCount(0);
    await workspacePage.getByRole('link',{name:'Alice grain',exact:true}).click();
    await workspacePage.frameLocator('iframe').getByRole('heading',{name:'Embedded test grain'}).waitFor();
    await workspacePage.frameLocator('iframe').locator('body').evaluate(()=>parent.postMessage({setPath:'/saved?edit=1#part'},'*'));
    await workspacePage.waitForURL('**/grain/alice-grain/saved?edit=1#part');
    await workspacePage.getByRole('link',{name:'Grains',exact:true}).click();
    await workspacePage.getByRole('link',{name:'Zebra shared',exact:true}).click();
    await expect(workspacePage.locator('iframe')).toHaveCount(2);
    const oldFrames=await workspacePage.locator('iframe').evaluateAll(frames=>frames.map(frame=>frame.src));
    await workspacePage.reload();
    await expect(workspacePage.locator('iframe')).toHaveCount(2);
    await expect(workspacePage.locator('iframe:visible')).toHaveAttribute('title','Zebra shared');
    await expect(workspacePage.getByRole('button',{name:'Open debug log'})).toHaveCount(0);
    await expect(workspacePage.getByRole('link',{name:'Switch to Alice grain'})).toHaveAttribute('href','/grain/alice-grain/saved?edit=1#part');
    const restoredFrames=await workspacePage.locator('iframe').evaluateAll(frames=>frames.map(frame=>frame.src));
    assert.ok(restoredFrames.every(url=>!oldFrames.includes(url)),'reload establishes fresh sessions');
    await workspacePage.getByRole('button',{name:'Collapse sidebar'}).click();
    await expect(workspacePage.locator('#shell-sidebar')).toHaveCSS('width','44px');
    const aliceLink = workspacePage.getByRole('link',{name:'Switch to Alice grain'});
    const aliceIcon = aliceLink.locator('svg, img').first();
    const closeAlice = workspacePage.getByRole('button',{name:'Close Alice grain',exact:true});
    const closeOverlay = workspacePage.locator('.close-grain').filter({has:closeAlice});
    const otherLink = workspacePage.getByRole('link',{name:'Switch to Zebra shared'});
    const beforeHover = await otherLink.boundingBox();
    await otherLink.hover();
    await expect(closeOverlay).toHaveCSS('opacity','0');
    await aliceLink.hover({position:{x:2,y:22}});
    await expect(closeOverlay).toHaveCSS('opacity','1');
    await aliceIcon.hover();
    await expect(closeOverlay).toHaveCSS('opacity','1');
    const iconBox = await aliceIcon.boundingBox();
    const closeBox = await closeAlice.boundingBox();
    assert.ok(closeBox.width <= 16 && closeBox.height <= 16);
    assert.ok(closeBox.x < iconBox.x && closeBox.y < iconBox.y);
    const colors = locator => locator.evaluate(element => {
      const style = getComputedStyle(element);
      return [style.color, style.backgroundColor];
    });
    const [light, dark] = await colors(workspacePage.locator('header'));
    assert.deepEqual(await colors(closeAlice), [light, dark]);
    await workspacePage.mouse.move(closeBox.x + 4, iconBox.y + iconBox.height/2);
    await expect(closeOverlay).toHaveCSS('opacity','1');
    await closeAlice.hover();
    await expect(closeOverlay).toHaveCSS('opacity','1');
    assert.deepEqual(await colors(closeAlice), [dark, light]);
    assert.deepEqual(await otherLink.boundingBox(),beforeHover);
    await aliceIcon.click();
    await expect(workspacePage.locator('iframe:visible')).toHaveAttribute('title','Alice grain');
    await otherLink.click();
    await expect(closeOverlay).toHaveCSS('opacity','0');
    await aliceIcon.hover();
    await closeAlice.click();
    await expect(workspacePage.locator('iframe:visible')).toHaveAttribute('title','Zebra shared');
    await workspacePage.getByRole('button',{name:'Expand sidebar'}).click();
    await viewAllNotifications(workspacePage);
    await workspacePage.reload();
    await expect(workspacePage.locator('iframe')).toHaveCount(1);
    assert.equal(new URL(workspacePage.url()).pathname,'/notifications');
    await expect(workspacePage.locator('iframe:visible')).toHaveCount(0);
    await expect(workspacePage.getByRole('link',{name:'Switch to Alice grain'})).toHaveCount(0);
    await expect(page.locator('iframe')).toHaveCount(0);
    await workspacePage.close();
    await expect.poll(()=>liveGrains.size).toBe(0);

    stallAssets=true;
    await page.getByRole('link',{name:'Alice grain',exact:true}).click();
    await page.frameLocator('iframe').getByRole('heading',{name:'Embedded test grain'}).waitFor();
    assert.equal(await prefersDark(page.locator('iframe')), true);
    await expect(page.locator('.frame-loading')).toHaveCount(0);
    assert.notEqual(await page.frames().find(frame=>frame.url().startsWith(grainOrigin)).evaluate(()=>document.readyState),'complete','gateway readiness reveals the frame before assets finish');
    releaseAssets();
    await page.getByRole('button',{name:'Close Alice grain',exact:true}).click();
    await page.getByRole('link',{name:'Grains',exact:true}).click();
    await page.getByRole('link',{name:'Alice grain',exact:true}).waitFor();

    progress('Slow-grain message and manual reveal');
    let releaseFrame;
    const frameGate = new Promise(resolve => { releaseFrame = resolve; });
    await page.route(grainOrigin+'/**', async route => { await frameGate; await route.continue(); });
    await page.getByRole('link', { name: 'Alice grain', exact: true }).click();
    await page.getByRole('status').filter({hasText:'Loading app…'}).waitFor();
    await expect(page.locator('iframe')).toHaveAttribute('aria-busy','true');
    await page.screenshot({path:'/tmp/sandstorm-rust-ui-grain-loading.png'});
    await page.clock.fastForward(15_000);
    await page.getByText('Still loading this app…', {exact:true}).waitFor();
    const stalledFrame = await page.locator('iframe').elementHandle();
    const stalledLease = new URL(await stalledFrame.getAttribute('src')).searchParams.get('sessionid');
    await page.getByRole('button', {name:'Retry reload',exact:true}).click();
    await expect.poll(() => stalledFrame.evaluate(node => node.isConnected)).toBe(false);
    assert.equal(new URL(await page.locator('iframe').getAttribute('src')).searchParams.get('sessionid'), stalledLease);
    assert.equal(restarts, 0);
    await page.clock.fastForward(15_000);
    await page.getByText('The app page hasn’t finished loading.', {exact:true}).waitFor();
    await page.getByRole('button', {name:'Show app',exact:true}).click();
    await expect(page.locator('.frame-loading')).toHaveCount(0);
    releaseFrame();
    await page.frameLocator('iframe').getByRole('heading', { name: 'Embedded test grain' }).waitFor();
    await page.unroute(grainOrigin+'/**');
    await expect(page.locator('iframe')).toHaveAttribute('aria-busy','false');
    assert.equal(liveGrains.size, 1);
    assert.equal(new URL(page.url()).pathname, '/grain/alice-grain');
    const originalUrl = await page.locator('iframe').getAttribute('src');
    await page.frames().find(frame => frame.url().startsWith(grainOrigin)).evaluate(() =>
      parent.postMessage({setPath:'/folder/document?mode=edit#heading'}, '*'));
    await page.waitForURL('**/grain/alice-grain/folder/document?mode=edit#heading');
    await expect(page.locator('iframe')).toHaveAttribute('aria-busy','false');
    await expect(page.locator('.frame-loading')).toHaveCount(0);
    await page.reload();
    await page.frameLocator('iframe').getByRole('heading', { name: 'Embedded test grain' }).waitFor();
    const restoredUrl = new URL(await page.locator('iframe').getAttribute('src'));
    assert.equal(restoredUrl.searchParams.get('path'), '/folder/document?mode=edit#heading');
    assert.notEqual(restoredUrl.searchParams.get('sessionid'), new URL(originalUrl).searchParams.get('sessionid'));
    assert.equal(page.url().includes('sessionid'), false);
    await page.goBack();
    await page.getByRole('link', { name: 'Alice grain', exact: true }).waitFor();
    await expect.poll(() => liveGrains.size).toBe(1);
    await page.goForward();
    await page.frameLocator('iframe').getByRole('heading', { name: 'Embedded test grain' }).waitFor();
    const app = page.frames().find((frame) => frame.url().startsWith(grainOrigin));
    await app.evaluate(() => { window.renameFrameMarker = 'still here'; });
    await app.getByLabel('App state').fill('background draft');
    const firstSession = await page.locator('iframe').getAttribute('src');
    await page.getByRole('link', {name:'Grains',exact:true}).click();
    await page.getByRole('link', { name: 'Zebra shared', exact: true }).click();
    await expect(page.locator('iframe')).toHaveCount(2);
    await expect.poll(() => liveGrains.size).toBe(2);
    await expect(page.locator('iframe:visible')).toHaveAttribute('title','Zebra shared');
    const secondSession = await page.locator('iframe:visible').getAttribute('src');
    await page.frameLocator('iframe:visible').getByLabel('App state').fill('second draft');
    await app.evaluate(() => parent.postMessage({setPath:'/background-path',setTitle:'Background draft'}, '*'));
    await expect(page.getByRole('link',{name:'Switch to Alice grain'})).toHaveAttribute('href','/grain/alice-grain/background-path');
    assert.equal(new URL(page.url()).pathname, '/grain/alice-extra');
    await expect(page).toHaveTitle('Zebra shared · Sandstorm');
    await page.getByRole('link',{name:'Switch to Alice grain'}).click();
    await expect(page).toHaveTitle('Background draft · Sandstorm');
    await app.evaluate(() => parent.postMessage({setTitle:''}, '*'));
    await expect(page.locator('iframe:visible')).toHaveAttribute('src',firstSession);
    assert.equal(await app.getByLabel('App state').inputValue(),'background draft');
    await page.getByRole('link',{name:'Switch to Zebra shared'}).click();
    await expect(page.locator('iframe:visible')).toHaveAttribute('src',secondSession);
    await expect(page.frameLocator('iframe:visible').getByLabel('App state')).toHaveValue('second draft');
    await expect.poll(() => page.getByRole('link',{name:'Switch to Zebra shared'}).locator('img').evaluate(img => img.complete && img.naturalWidth > 0)).toBe(true);
    // This bridge fixture has no native offer storage. Reconnecting reports
    // the failure again and leaves the existing app session available.
    const offerAlert = page.getByRole('alert').filter({hasText:'Could not open the offered grain'});
    await offerAlert.getByRole('button', {name:'Reconnect grain links'}).click();
    await expect(offerAlert).toBeVisible();
    const frameBox = await page.locator('iframe:visible').boundingBox();
    const headerBox = await page.locator('header').boundingBox();
    const sideBox = await page.getByRole('complementary').boundingBox();
    assert.equal(frameBox.x,sideBox.width);
    assert.equal(frameBox.y,headerBox.height + (await offerAlert.boundingBox()).height);
    assert.equal(frameBox.width,page.viewportSize().width-sideBox.width);
    assert.equal(frameBox.height,page.viewportSize().height-frameBox.y);
    const accountTrigger = page.getByRole('button',{name:'Account: Alice',exact:true});
    await accountTrigger.click();
    const menu = page.locator('.account-menu');
    await expect(menu).not.toContainText('Connected as');
    const accountBounds = await menu.boundingBox();
    const signOut = menu.getByRole('button', {name:'Sign out', exact:true});
    await signOut.hover();
    const row = await signOut.boundingBox();
    assert.equal(row.x, accountBounds.x + 1);
    assert.equal(row.width, accountBounds.width - 2);
    const triggerBounds = await accountTrigger.boundingBox();
    assert.ok(accountBounds.y >= triggerBounds.y + triggerBounds.height);
    assert.ok(accountBounds.y < triggerBounds.y + triggerBounds.height + 12);
    assert.ok(accountBounds.y + accountBounds.height <= page.viewportSize().height);
    await page.getByRole('complementary').click({position: {x: 8, y: 400}});
    await expect(menu).toBeHidden();
    await accountTrigger.click();
    await expect(menu).toBeVisible();
    const grainInput = page.frameLocator('iframe:visible').getByLabel('App state');
    await grainInput.click();
    await expect(menu).toBeHidden();
    await expect(grainInput).toBeFocused();
    await page.screenshot({path:'/tmp/sandstorm-rust-ui-workspace.png'});
    await page.setViewportSize({width:390,height:844});
    await checkMobileTabSwitcher(page, firstSession, secondSession);
    const mobileFrame = await page.locator('iframe:visible').boundingBox();
    assert.equal(mobileFrame.x,0);
    assert.equal(mobileFrame.width,390);
    assert.equal(mobileFrame.y,(await page.locator('header').boundingBox()).height + (await offerAlert.boundingBox()).height);
    assert.equal(mobileFrame.y+mobileFrame.height,844);
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth),true);
    await page.screenshot({path:'/tmp/sandstorm-rust-ui-workspace-mobile.png'});
    await page.getByRole('button',{name:'Grain actions',exact:true}).click();
    const sharedActions = page.getByRole('dialog',{name:'Grain actions'});
    await expect(sharedActions.getByRole('button')).toHaveText(['Pin to home screen', 'Share', 'Who has access', 'Move to Trash']);
    await sharedActions.getByRole('button', {name:'Move to Trash'}).click();
    const trashDialog = page.getByRole('dialog', {name:'Move to Trash?'});
    await expect(trashDialog).toContainText('Zebra shared');
    await trashDialog.getByRole('button', {name:'Cancel'}).click();
    await expect(sharedActions).toBeHidden();
    await page.setViewportSize({width:1280,height:720});
    await expect(page.getByRole('button',{name:'Collapse sidebar',exact:true})).toBeVisible();
    // Losing one background lease must not discard another grain's iframe state.
    liveGrains.delete(Number(new URL(secondSession).searchParams.get('sessionid')));
    await expect(page.locator('iframe')).toHaveCount(1, {timeout:20000});
    assert.equal(await app.getByLabel('App state').inputValue(), 'background draft');
    await expect(page.getByRole('alert')).toContainText('This grain session ended');
    await page.getByRole('button',{name:'Reopen grain',exact:true}).click();
    await expect(page.locator('iframe')).toHaveCount(2);
    await expect.poll(() => liveGrains.size).toBe(2);
    await page.locator('.open-grains li.current button').click();
    await expect.poll(() => liveGrains.size).toBe(1);
    await expect(page.locator('iframe')).toHaveCount(1);
    await page.getByRole('link',{name:'Switch to Alice grain'}).click();
    assert.equal(await app.evaluate(() => window.renameFrameMarker),'still here');
    await page.getByRole('button',{name:'Notifications',exact:true}).hover();
    await expect(page.locator('.grain-title:visible .rename-action')).toHaveCSS('opacity','0');
    await page.locator('.grain-title:visible').hover();
    await expect(page.locator('.grain-title:visible .rename-action')).toHaveCSS('opacity','1');
    const currentRow = page.locator('.open-grains li.current');
    await expect(currentRow.locator('.close-grain')).toHaveCSS('opacity','0');
    await currentRow.hover();
    await expect(currentRow.locator('.close-grain')).toHaveCSS('opacity','1');
    await expect(currentRow.locator('a span')).toHaveCSS('text-overflow','ellipsis');
    const grainIcon = await currentRow.locator('svg, img').first().boundingBox();
    const navIcon = await page.getByRole('link',{name:'Grains',exact:true}).locator('svg').boundingBox();
    assert.equal(grainIcon.x,navIcon.x);
    assert.equal(grainIcon.width,navIcon.width);
    assert.equal(await page.locator('header').getByRole('link',{name:/Main shell/}).count(),0);
    await page.screenshot({path:'/tmp/sandstorm-rust-ui-grain.png',fullPage:true});
    await page.locator('.grain-title:visible').hover();
    await page.getByRole('button', {name:'Rename grain',exact:true}).click();
    const dialog = page.getByRole('dialog', {name:'Rename grain',exact:true});
    await expect(dialog).toBeVisible();
    await expect(page.getByLabel('Grain title', {exact:true})).toBeFocused();
    await page.keyboard.press('Shift+Tab');
    await expect(page.getByRole('button', {name:'Cancel rename',exact:true})).toBeFocused();
    await page.keyboard.press('Tab');
    await expect(page.getByLabel('Grain title', {exact:true})).toBeFocused();
    assert.equal(await dialog.evaluate(element => getComputedStyle(element).backgroundColor), 'rgb(255, 255, 255)');
    await page.screenshot({path:'/tmp/sandstorm-rust-ui-dialog.png'});
    await page.keyboard.press('Escape');
    await expect(dialog).toHaveCount(0);
    await expect(page.getByRole('button', {name:'Rename grain',exact:true})).toBeFocused();
    await page.locator('.grain-title:visible').hover();
    await page.getByRole('button', {name:'Rename grain',exact:true}).click();

    await page.getByLabel('Grain title', {exact:true}).fill('Denied rename');
    await page.getByRole('button', {name:'Save title',exact:true}).click();
    await expect(dialog.getByRole('alert')).toHaveText('You cannot rename this grain.');
    assert.equal(grainTitles.alice,undefined,'a denied rename must not change the title');
    await page.getByLabel('Grain title', {exact:true}).fill('Renamed in Rust with a long title that must fit in the sidebar');
    await page.getByRole('button', {name:'Save title',exact:true}).click();
    await page.getByRole('heading', {name:'Renamed in Rust with a long title that must fit in the sidebar',exact:true}).waitFor();
    assert.equal(grainTitles.alice,'Renamed in Rust with a long title that must fit in the sidebar');
    await page.screenshot({path:'/tmp/sandstorm-rust-ui-long-title.png'});
    assert.ok(await page.locator('.open-grains li.current a span').evaluate(label => label.scrollWidth > label.clientWidth));
    assert.equal(await app.evaluate(() => window.renameFrameMarker),'still here');
    grainTitles.alice = 'Legacy rename'; changed();
    await page.getByRole('heading', {name:'Legacy rename',exact:true}).waitFor();
    assert.equal(await app.evaluate(() => window.renameFrameMarker),'still here');
    await page.locator('.grain-title:visible').hover();
    await page.getByRole('button', {name:'Rename grain',exact:true}).click();
    await page.getByLabel('Grain title', {exact:true}).fill('Alice grain');
    await page.getByRole('button', {name:'Save title',exact:true}).click();
    await page.getByRole('heading', {name:'Alice grain',exact:true}).waitFor();

    const pathBeforeForged = page.url();
    await app.evaluate(() => parent.postMessage({setPath:'//untrusted.test/'}, '*'));
    await page.evaluate(() => new Promise(requestAnimationFrame));
    assert.equal(page.url(), pathBeforeForged);
    await app.getByLabel('App state').fill('keep this iframe alive');
    await page.evaluate((origin) => window.dispatchEvent(new MessageEvent('message', {
      origin, source: window, data: { setTitle: 'Forged title' },
    })), grainOrigin);
    assert.equal(await page.getByRole('heading', { name: 'Forged title' }).count(), 0);
    await page.evaluate(() => window.dispatchEvent(new MessageEvent('message', {
      origin: 'https://untrusted.test', source: document.querySelector('iframe').contentWindow,
      data: { setTitle: 'Wrong origin' },
    })));
    assert.equal(await page.getByRole('heading', { name: 'Wrong origin' }).count(), 0);
    await app.evaluate(() => parent.postMessage({ setTitle: 'App page title', setPath: '/document?x=1#section' }, '*'));
    await page.getByRole('heading', { name: 'App page title' }).waitFor();
    await expect(page).toHaveURL(proxy.origin + '/grain/alice-grain/document?x=1#section');
    await expect(page).toHaveTitle('App page title · Sandstorm');
    // Clearing an app title restores the owner's title in the Rust toolbar.
    await app.evaluate(() => parent.postMessage({setTitle:''}, '*'));
    await expect(page).toHaveTitle('· Sandstorm');
    await expect(page.locator('.title-text h2:visible')).toHaveText('Alice grain');
    await app.evaluate(() => parent.postMessage({ getGrainTitle: {}, rpcId: 'title' }, '*'));
    await expect.poll(() => app.evaluate(() => window.reply?.grainTitle)).toBe('Alice grain');
    await app.evaluate(() => parent.postMessage({ getGrainTitle: {}, subscribe: true, rpcId:'subscribed-title' }, '*'));
    await expect.poll(() => app.evaluate(() => window.reply?.rpcId)).toBe('subscribed-title');
    grainTitles.alice = 'Owner rename'; changed();
    await expect.poll(() => app.evaluate(() => window.reply?.grainTitle)).toBe('Owner rename');
    grainTitles.alice = 'Alice grain'; changed();
    await expect.poll(() => app.evaluate(() => window.reply?.grainTitle)).toBe('Alice grain');
    progress('App messages and API templates');
    await app.evaluate(() => parent.postMessage({ renderTemplate: { rpcId: 'template',
      template: '<script>window.injected=true</script> $API_TOKEN $API_HOST $GRAIN_TITLE_SLUG',
      clipboardButton: 'right', style: { color: '#123456' } } }, '*'));
    await expect.poll(() => app.evaluate(() => window.reply?.uri)).toContain('/offer-template.html#');
    const offered = await app.evaluate(() => {
      const reply = window.reply;
      const iframe = document.createElement('iframe'); iframe.id = 'offer'; iframe.src = reply.uri;
      document.body.appendChild(iframe);
      return reply;
    });
    assert.deepEqual(Object.keys(offered).sort(), ['rpcId', 'uri']);
    assert.equal(offered.uri.includes('sensitive'), false);
    const offer = app.frameLocator('#offer');
    await expect(offer.locator('#text')).toContainText('sensitive-template-token');
    await expect(offer.locator('#text')).toContainText('alice-grain');
    await expect(offer.getByRole('button', { name: 'Copy API instructions' })).toBeVisible();
    assert.equal(await app.evaluate(() => {
      try { return !!document.getElementById('offer').contentWindow.document.body; } catch { return false; }
    }), false, 'app must not read shell-origin token text');
    assert.equal(await page.evaluate(() => window.injected), undefined);
    await app.evaluate(() => parent.postMessage({renderTemplate:{rpcId:'client',template:'Connect desktop client',clientapp:'DaVrOs'}}, '*'));
    await expect.poll(() => app.evaluate(() => window.reply?.rpcId)).toBe('client');
    const clientOffer = await app.evaluate(() => {
      const iframe = document.createElement('iframe'); iframe.id = 'client-offer'; iframe.src = window.reply.uri;
      document.body.appendChild(iframe);
      return window.reply;
    });
    assert.deepEqual(Object.keys(clientOffer).sort(), ['rpcId', 'uri']);
    assert.equal(clientOffer.uri.includes('sensitive'), false);
    const clientFrame = app.frameLocator('#client-offer');
    await expect(clientFrame.getByRole('link', {name:'Connect desktop client'})).toHaveAttribute('href',
      `clientapp-davros:https://${new URL(grainOrigin).host}#sensitive-template-token`);
    await expect(clientFrame.locator('#link')).toHaveAttribute('rel', 'noopener noreferrer');
    assert.equal(await app.evaluate(() => {
      try { return !!document.getElementById('client-offer').contentWindow.document.body; } catch { return false; }
    }), false, 'app must not read the desktop client credential');
    // Display options share the same canonical token; invalid schemes issue nothing.
    assert.equal(templates, 1);
    for (const clientapp of ['javascript:alert(1)', 'foo/bar', 'foo\\bar', 'foo\nbar', 42, {}]) {
      await app.evaluate(clientapp => parent.postMessage({renderTemplate:{rpcId:'invalid-client',template:'Connect',clientapp}}, '*'), clientapp);
      await expect.poll(() => app.evaluate(() => window.reply?.rpcId)).toBe('invalid-client');
      assert.match(await app.evaluate(() => window.reply.error), /Invalid template request/);
      await app.evaluate(() => { window.reply = null; });
    }
    assert.equal(templates, 1);
    await page.evaluate(uri => sessionStorage.removeItem('rustOfferTemplate:' + new URL(uri).hash.slice(1)), clientOffer.uri);
    await expect(clientFrame.locator('#link')).toHaveCount(0);
    await expect(clientFrame.locator('#text')).toContainText('expired');
    // Davros renders these simultaneously; token-specific host and password must match.
    await app.evaluate(() => {
      window.templateReplies = {};
      window.addEventListener('message', e => { if (e.data?.rpcId?.startsWith('davros-')) window.templateReplies[e.data.rpcId] = e.data; });
      const unauthenticated = { resources: { '/status.php': { type: 'text/json', language: 'en', body: '{"installed":true}' } },
        options: { dav: ['1', '2', '3', 'mkcol-extended'] } };
      for (const [id, template] of [['host','$API_HOST'],['user','$GRAIN_TITLE_SLUG'],['password','$API_TOKEN']]) {
        parent.postMessage({renderTemplate:{rpcId:'davros-'+id, template, unauthenticated,
          roleAssignment:{roleId:1,addPermissions:[false,true],removePermissions:[true]}, clipboardButton:'right'}}, '*');
      }
    });
    await expect.poll(() => app.evaluate(() => Object.keys(window.templateReplies).length)).toBe(3);
    const davrosReplies = await app.evaluate(() => window.templateReplies);
    for (const reply of Object.values(davrosReplies)) assert.ok(reply.uri, JSON.stringify(reply));
    assert.equal(templates, 2, 'three matching requests issue only one additional token');
    assert.deepEqual(templateOptions.at(-1), {
      petname:'connected external app',forSharing:false,
      roleAssignment:{roleId:1,addPermissions:[false,true],removePermissions:[true]},
      unauthenticated:{resources:{'/status.php':{type:'text/json',language:'en',body:'{"installed":true}'}},
        options:{dav:['1','2','3','mkcol-extended']}},
    });
    const records = await page.evaluate(replies => Object.values(replies).map(reply =>
      JSON.parse(sessionStorage.getItem('rustOfferTemplate:' + new URL(reply.uri).hash.slice(1)))), davrosReplies);
    assert.equal(new Set(records.map(record => record.token)).size, 1);
    assert.equal(new Set(records.map(record => record.host)).size, 1);

    progress('Sharing grants and access');
    // Native sharing stays in the trusted shell, including app-supplied paths.
    const pageCount = context.pages().length;
    const sharingDialog = page.getByRole('dialog', {name:'Sharing',exact:true});
    for (const [message, tab] of [['startSharing', 'Create link'], ['showConnectionGraph', 'Who has access']]) {
      await app.evaluate(key => parent.postMessage({[key]:{}}, '*'), message);
      await expect(sharingDialog.getByRole('tab', {name:tab,exact:true})).toHaveAttribute('aria-selected','true');
      await sharingDialog.getByRole('button', {name:'Done',exact:true}).click();
      await expect(sharingDialog).toHaveCount(0);
    }
    await app.evaluate(() => { window.sharingMessages = []; addEventListener('message', event => window.sharingMessages.push(event.data));
      parent.postMessage({startSharing:{pathname:'/folder',hash:'#document'}}, '*'); });
    await expect(sharingDialog.getByLabel('Permissions', {exact:true}).locator('option[value="2"]')).toHaveCount(0);
    await sharingDialog.getByLabel('Link label', {exact:true}).fill('Denied test link');
    await sharingDialog.getByRole('button', {name:'Create link',exact:true}).click();
    await expect(sharingDialog.getByRole('alert')).toHaveText('You cannot share this grain.');
    assert.equal(shareCreations, 0, 'permission denial must not create a token');
    await sharingDialog.getByLabel('Link label', {exact:true}).fill('Project team');
    await sharingDialog.getByLabel('Permissions', {exact:true}).selectOption('1');
    await sharingDialog.getByRole('button', {name:'Create link',exact:true}).click();
    await expect(sharingDialog.getByLabel('New sharing link', {exact:true})).toHaveValue(proxy.origin + '/shared/native-share-1/folder#document');
    await page.screenshot({path:'/tmp/sandstorm-rust-ui-sharing.png'});
    assert.equal(shareCreations, 1);
    assert.equal(context.pages().length,pageCount,'sharing must not open a legacy window');
    assert.equal(JSON.stringify(await app.evaluate(() => window.sharingMessages)).includes('native-share-1'), false, 'bearer token stays out of app messages');
    assert.equal(await page.evaluate(() => JSON.stringify({...sessionStorage,...localStorage}).includes('native-share-1')), false);
    await expect(sharingDialog.getByRole('table')).toHaveCount(0);
    await expect(sharingDialog.locator('.heading')).toHaveText('Share');
    await sharingDialog.getByRole('tab', {name:'Create link',exact:true}).focus();
    await page.keyboard.press('ArrowRight');
    await expect(sharingDialog.getByRole('tab', {name:'Who has access',exact:true})).toHaveAttribute('aria-selected','true');
    await expect(sharingDialog.locator('.heading')).toHaveText('Who has access');
    await expect(sharingDialog.getByRole('table', {name:'Current access'})).toBeVisible();
    await expect(sharingDialog.locator('.recipient .avatar img')).toHaveAttribute('src',fixtureAvatar);
    await sharingDialog.getByText('Bob',{exact:true}).waitFor();
    await page.screenshot({path:'/tmp/sandstorm-rust-ui-access.png'});
    await sharingDialog.getByRole('button', {name:'Edit',exact:true}).click();
    await sharingDialog.getByLabel('Edit label', {exact:true}).fill('Renamed link');
    await sharingDialog.getByLabel('Edit permissions', {exact:true}).selectOption('0');
    await sharingDialog.getByRole('button', {name:'Save changes',exact:true}).click();
    await sharingDialog.getByText('Renamed link',{exact:true}).waitFor();
    assert.equal(sharingGrants[0].role,'0');
    await sharingDialog.getByRole('button', {name:'Edit',exact:true}).click();
    sharingGrants[0].label = 'Renamed by another editor';
    await sharingDialog.getByLabel('Edit permissions', {exact:true}).selectOption('1');
    await sharingDialog.getByRole('button', {name:'Save changes',exact:true}).click();
    await sharingDialog.getByText('Renamed by another editor',{exact:true}).waitFor();
    assert.equal(sharingGrants[0].role, '1');
    await sharingDialog.getByRole('button', {name:'Edit',exact:true}).click();
    await sharingDialog.getByLabel('Edit label', {exact:true}).fill('Edited while refreshed');
    sharingGrants[0].role = '0';
    await sharingDialog.getByRole('button', {name:'Refresh sharing',exact:true}).click();
    const refreshedRow = sharingDialog.getByRole('row').filter({hasText:'Renamed by another editor'});
    await expect(refreshedRow.locator('.permission')).toHaveText('Viewer');
    await sharingDialog.getByRole('button', {name:'Save changes',exact:true}).click();
    await sharingDialog.getByText('Edited while refreshed',{exact:true}).waitFor();
    assert.equal(sharingGrants[0].role, '0');
    sharingGrants[0].role = 'custom';
    await sharingDialog.getByRole('button', {name:'Refresh sharing',exact:true}).click();
    await sharingDialog.getByText('Custom permissions',{exact:true}).waitFor();
    await sharingDialog.getByRole('button', {name:'Edit',exact:true}).click();
    await sharingDialog.getByLabel('Edit label', {exact:true}).fill('Custom grant renamed');
    await expect(sharingDialog.getByLabel('Edit permissions', {exact:true})).toHaveValue('custom');
    await sharingDialog.getByRole('button', {name:'Save changes',exact:true}).click();
    await sharingDialog.getByText('Custom grant renamed',{exact:true}).waitFor();
    assert.equal(sharingGrants[0].role,'custom','label edits preserve custom permission settings');
    await sharingDialog.getByRole('button', {name:'Revoke',exact:true}).click();
    assert.equal(sharingGrants.length,1,'revocation requires confirmation');
    await sharingDialog.getByRole('button', {name:'Confirm revoke',exact:true}).click();
    await expect(sharingDialog.getByRole('button', {name:'Revoke',exact:true})).toHaveCount(0);
    assert.equal(sharingGrants.length,0);
    sharingGrants.push({id:'grain-grant',kind:'grain',label:'Connected',recipient:'Connected grain',role:'2',
      editable:false,revocable:true,inherited:false,created:''});
    await sharingDialog.getByRole('button', {name:'Refresh sharing',exact:true}).click();
    const connected = sharingDialog.getByRole('row').filter({hasText:'Connected grain'});
    await expect(connected.getByText('Historical',{exact:true})).toBeVisible();
    await expect(connected.getByRole('button', {name:'Edit',exact:true})).toHaveCount(0);
    await connected.getByRole('button', {name:'Revoke',exact:true}).click();
    await sharingDialog.getByRole('button', {name:'Confirm revoke',exact:true}).click();
    await expect(connected).toHaveCount(0);
    await sharingDialog.getByRole('button', {name:'Done',exact:true}).click();
    await expect(sharingDialog).toHaveCount(0);
    await app.evaluate(() => parent.postMessage({startSharing:{pathname:'/%2e%2e/escape'}}, '*'));
    await expect(sharingDialog).toHaveCount(0);
    await page.getByRole('button', {name:'Share',exact:true}).click();
    await expect(sharingDialog.locator('[data-arrow]')).toBeVisible();
    await expect(page.locator('[data-dialog-overlay]')).toHaveCount(0);
    await expect(sharingDialog.getByLabel('Link label', {exact:true})).toHaveValue('');
    await page.getByRole('button', {name:'Who has access',exact:true}).click();
    await expect(sharingDialog.getByRole('tab',{name:'Who has access'})).toHaveAttribute('aria-selected','true');
    await expect(sharingDialog.locator('[data-arrow]')).toBeVisible();
    await sharingDialog.getByText('Bob',{exact:true}).waitFor();
    await expect(sharingDialog.getByRole('button',{name:'Revoke',exact:true})).toHaveCount(0);
    await sharingDialog.getByRole('button', {name:'Done',exact:true}).click();
    await expect(sharingDialog).toHaveCount(0);

    progress('Powerbox selection, nested providers, and cancellation');
    // Native selection and embedded provider completion do not open a popup.
    const nativeDialog = page.getByRole('dialog',{name:'Capability request',exact:true});
    for (const kind of ['identity','url']) {
      await app.evaluate(kind => parent.postMessage({powerboxRequest:{rpcId:'native-'+kind,query:['supported']}},'*'),kind);
      await expect(nativeDialog.getByRole('button',{name:'Choose payment card in main shell'})).toHaveCount(0);
      if (kind === 'identity') {
        await nativeDialog.getByRole('button',{name:'Disabled Google',exact:true}).click();
        await expect(nativeDialog.getByRole('status')).toContainText('An administrator must enable Google.');
        await expect(nativeDialog.getByRole('button',{name:'Authorize Google'})).toBeDisabled();
        await nativeDialog.getByRole('button',{name:'Back',exact:true}).click();
      }
      await nativeDialog.getByRole('button',{name:kind === 'identity' ? 'Pat Example' : 'Connect to a URL',exact:true}).click();
      if (kind === 'identity') await expect(nativeDialog.getByLabel('Connection permissions')).toHaveValue('2');
      else await nativeDialog.getByLabel('URL',{exact:true}).fill('https://example.com/#bearer-secret');
      await nativeDialog.getByRole('button',{name:kind === 'identity' ? 'Share with person' : 'Allow connection',exact:true}).click();
      await expect.poll(() => app.evaluate(() => window.reply?.token)).toBe('native-'+kind+'-token');
      await expect(nativeDialog).toHaveCount(0);
    }
    for (const mode of ['view','provider','cancel-provider']) {
      await app.evaluate(mode => parent.postMessage({powerboxRequest:{rpcId:'native-'+mode,query:[]}},'*'), mode);
      holdProviderPoll = mode === 'provider';
      failProviderReceipt = mode === 'provider';
      await nativeDialog.getByRole('button',{name:mode === 'view' ? 'Whole grain' : 'Test provider',exact:true}).click();
      const pagesBefore = context.pages().length;
      if (mode === 'view') await nativeDialog.getByRole('button',{name:'Connect grain',exact:true}).click();
      else {
        await nativeDialog.frameLocator('iframe').getByRole('button',{name:'Select test object'}).waitFor();
        if (mode === 'provider') {
          await expect.poll(() => typeof releaseProviderPoll).toBe('function');
          assert.equal(await prefersDark(nativeDialog.locator('iframe')), true);
          const providerFrame = nativeDialog.frameLocator('iframe');
          await providerFrame.locator('body').evaluate(() => {
            window.nestedReplies=[];
            window.addEventListener('message',event=>window.nestedReplies.push(event.data));
            parent.postMessage({powerboxRequest:{rpcId:'nested-request',query:[]}},'*');
          });
          const childDialog = page.getByRole('dialog',{name:'Capability request',exact:true}).last();
          await expect(childDialog.getByText('Payment cards are unavailable inside another app’s picker.')).toBeVisible();
          await expect(childDialog.getByRole('button',{name:'Choose payment card in main shell'})).toHaveCount(0);
          await childDialog.getByRole('button',{name:'Nested grain',exact:true}).click();
          await childDialog.getByRole('button',{name:'Connect grain',exact:true}).click();
          await expect.poll(() => providerFrame.locator('body').evaluate(() => window.nestedReplies.some(reply=>reply.rpcId==='nested-request' && reply.token==='native-nested-token'))).toBe(true);
        }
        if (mode === 'provider') {
          releaseProviderPoll();
          const retry = nativeDialog.getByRole('button',{name:'Retry connection result'});
          await expect(retry).toBeVisible();
          await nativeDialog.frameLocator('iframe').getByRole('button',{name:'Select test object'}).click();
          await expect.poll(() => providerComplete).toBe(true);
          await retry.click();
          await expect.poll(() => providerAcks).toBe(1);
          await expect(retry).toBeVisible();
          assert.notEqual(await app.evaluate(() => window.reply?.rpcId),'native-provider');
          await retry.click();
          await expect.poll(() => providerAcks).toBe(2);
        }
        if (mode === 'cancel-provider') await nativeDialog.getByRole('button',{name:'Close request',exact:true}).click();
      }
      await expect.poll(() => app.evaluate(() => window.reply?.rpcId)).toBe('native-'+mode);
      assert.equal(context.pages().length,pagesBefore);
      if (mode === 'cancel-provider') assert.equal(await app.evaluate(() => window.reply.canceled),true);
      else assert.equal(await app.evaluate(() => window.reply.token),mode === 'view' ? 'native-view-token' : 'native-provider-token');
      await expect.poll(() => nativeProviders.size).toBe(0);
      await expect(nativeDialog).toHaveCount(0);
    }

    for (const failure of ['denied', 'unavailable']) {
      await app.evaluate(failure => parent.postMessage({powerboxRequest:{rpcId:failure,query:[]}},'*'), failure);
      await nativeDialog.getByRole('button',{name:'Connect to a URL',exact:true}).click();
      await nativeDialog.getByLabel('URL',{exact:true}).fill('https://example.com/#' + failure);
      await nativeDialog.getByRole('button',{name:'Allow connection',exact:true}).click();
      await expect(nativeDialog.getByRole('alert')).toHaveText(failure === 'denied'
        ? 'You do not have access to this capability.'
        : 'Could not confirm the connection. Cancel and check the current status before trying again.');
      if (failure === 'denied') {
        await nativeDialog.getByLabel('URL',{exact:true}).fill('https://example.com/#bearer-secret');
        await nativeDialog.getByRole('button',{name:'Allow connection',exact:true}).click();
        await expect.poll(() => app.evaluate(() => window.reply?.rpcId)).toBe('denied');
        assert.equal(await app.evaluate(() => window.reply.token),'native-url-token');
      } else {
        await nativeDialog.getByRole('button',{name:'Close request',exact:true}).click();
      }
      await expect(nativeDialog).toHaveCount(0);
      assert.equal(await page.locator('iframe').count(), 1, 'a request failure must not close the app');
    }
    await app.evaluate(() => {
      window.googleResult = new Promise(resolve => addEventListener('message',event => {if(event.data?.rpcId==='google-powerbox') resolve(event.data);}));
      parent.postMessage({powerboxRequest:{rpcId:'google-powerbox',query:[]}},'*');
    });
    await nativeDialog.getByRole('button',{name:/Connect to Google/}).click();
    const authorizeGoogle = nativeDialog.getByRole('button',{name:'Authorize Google',exact:true});
    await page.evaluate(() => {
      const open = window.open;
      window.open = () => { window.open = open; return null; };
    });
    await authorizeGoogle.click();
    await expect(nativeDialog.getByRole('alert')).toHaveText('Allow popups to authorize your account.');
    await context.route('https://accounts.google.com/o/oauth2/auth**', route =>
      route.fulfill({contentType:'text/html',body:'<script>window.close()</script>'}), {times:1});
    await authorizeGoogle.click();
    await expect(nativeDialog.getByRole('alert')).toHaveText('Authorization was canceled.');
    await nativeDialog.getByRole('button',{name:/Connect to Google/}).click();
    await authorizeGoogle.click();
    assert.equal((await app.evaluate(()=>window.googleResult)).token,'native-google-token');

    await app.evaluate(() => parent.postMessage({powerboxRequest:{rpcId:'cancel-url',query:[]}},'*'));
    await nativeDialog.getByRole('button',{name:'Connect to a URL',exact:true}).click();
    await nativeDialog.getByLabel('URL',{exact:true}).fill('https://example.com/#bearer-secret');
    await nativeDialog.getByRole('button',{name:'Back',exact:true}).click();
    await nativeDialog.getByRole('button',{name:'Connect to a URL',exact:true}).click();
    await expect(nativeDialog.getByLabel('URL',{exact:true})).toHaveValue('');
    await nativeDialog.getByRole('button',{name:'Close request',exact:true}).click();
    await expect.poll(() => app.evaluate(() => window.reply?.rpcId)).toBe('cancel-url');

    await app.evaluate(() => parent.postMessage({ powerboxRequest: { rpcId: 'powerbox' } }, '*'));
    await page.getByRole('button', { name: 'Choose payment card in main shell' }).waitFor();
    await app.evaluate(() => parent.postMessage({ powerboxRequest: { rpcId: 'duplicate' } }, '*'));
    await expect.poll(() => app.evaluate(() => window.reply?.rpcId)).toBe('duplicate');
    assert.match(await app.evaluate(() => window.reply.error), /already open/);
    const popupPromise = context.waitForEvent('page');
    await page.getByRole('button', { name: 'Choose payment card in main shell' }).click();
    const popup = await popupPromise;
    await popup.waitForURL(mainOrigin + '/rust-shell-powerbox');
    await popup.waitForLoadState('domcontentloaded');
    await expect.poll(() => popup.evaluate(() => !!window.request)).toBe(true);
    assert.equal(await popup.evaluate(() => window.request.sessionId), new URL(firstSession).searchParams.get('sessionid'));
    assert.equal(new URL(popup.url()).search, '');
    await page.evaluate(origin => window.dispatchEvent(new MessageEvent('message', {
      origin, source: window, data: { type: 'rust-powerbox-result', result: {rpcId:'powerbox', token:'forged'} },
    })), mainOrigin);
    await popup.evaluate(() => opener.postMessage({type:'rust-powerbox-result', nonce:'wrong',
      result:{rpcId:'powerbox', token:'forged'}}, '*'));
    await popup.getByRole('button', { name: 'Choose test capability' }).click();
    await expect.poll(() => app.evaluate(() => window.reply?.token)).toBe('test-capability');
    assert.equal(await app.evaluate(() => window.reply.descriptor), 'test-descriptor');
    await expect.poll(() => popup.isClosed()).toBe(true);
    await app.evaluate(() => parent.postMessage({ powerboxRequest: { rpcId: 'cancel' } }, '*'));
    await nativeDialog.getByRole('button', { name: 'Close request' }).click();
    await expect.poll(() => app.evaluate(() => window.reply?.canceled)).toBe(true);
    assert.equal(await app.evaluate(() => window.reply.rpcId), 'cancel');
    await app.evaluate(() => parent.postMessage({ powerboxRequest: { rpcId: 'window-close' } }, '*'));
    const closedPopupPromise = context.waitForEvent('page');
    await page.getByRole('button', { name: 'Choose payment card in main shell' }).click();
    const closedPopup = await closedPopupPromise;
    await closedPopup.close();
    await expect.poll(() => app.evaluate(() => window.reply?.rpcId)).toBe('window-close');
    assert.equal(await app.evaluate(() => window.reply.canceled), true);
    // An in-flight identity share may commit after its requester leaves the foreground.
    holdIdentity = true;
    await app.evaluate(() => parent.postMessage({powerboxRequest:{rpcId:'identity-hidden'}}, '*'));
    await nativeDialog.getByRole('button',{name:'Pat Example',exact:true}).click();
    await nativeDialog.getByRole('button',{name:'Share with person',exact:true}).click();
    await expect.poll(() => !!releaseIdentity).toBe(true);
    await page.evaluate(() => { history.pushState(null,'','/grains'); dispatchEvent(new PopStateEvent('popstate')); });
    await expect(nativeDialog).toHaveCount(0);
    await expect.poll(() => app.evaluate(() => window.reply?.rpcId)).toBe('identity-hidden');
    assert.match(await app.evaluate(() => window.reply.error), /could not confirm whether access was shared/i);
    releaseIdentity(); holdIdentity = false;
    await page.getByRole('link',{name:'Switch to Alice grain'}).click();
    await app.evaluate(() => parent.postMessage({powerboxRequest:{rpcId:'popup-hide'}}, '*'));
    const hiding = context.waitForEvent('page');
    await page.getByRole('button',{name:'Choose payment card in main shell'}).click();
    const hiddenPopup = await hiding;
    await page.getByRole('link',{name:'Grains',exact:true}).click();
    await expect.poll(() => hiddenPopup.isClosed()).toBe(true);
    await expect.poll(() => app.evaluate(() => window.reply)).toMatchObject({rpcId:'popup-hide',canceled:true});
    await page.getByRole('link',{name:'Switch to Alice grain'}).click();
    const beforeUpdate = receivedFrames;
    add('while-open', 'alice', 'Notification while grain is open');
    await expect.poll(() => receivedFrames).toBeGreaterThan(beforeUpdate);
    await page.evaluate(() => new Promise(requestAnimationFrame));
    await expect(app.getByLabel('App state')).toHaveValue('keep this iframe alive');
    await expect.poll(() => renewals, { timeout: 15000 }).toBeGreaterThan(0);
    // A navigation can replace the requester document while retaining its WindowProxy.
    await app.evaluate(() => parent.postMessage({powerboxRequest:{rpcId:'document-replaced'}}, '*'));
    await nativeDialog.getByRole('button',{name:'Pat Example',exact:true}).waitFor();
    await app.goto(app.url());
    await expect(nativeDialog).toHaveCount(0);
    assert.equal(await app.evaluate(() => window.reply), undefined);
    await app.evaluate(() => parent.postMessage({powerboxRequest:{rpcId:'popup-restart'}}, '*'));
    const restartingPopup = context.waitForEvent('page');
    await page.getByRole('button',{name:'Choose payment card in main shell'}).click();
    const beforeRestartPopup = await restartingPopup;
    await page.getByRole('button',{name:'Restart app'}).click();
    await expect.poll(() => beforeRestartPopup.isClosed()).toBe(true);
    await page.frameLocator('iframe').getByRole('heading',{name:'Embedded test grain'}).waitFor();
    await page.frameLocator('iframe').locator('body').evaluate(() => parent.postMessage({ powerboxRequest: { rpcId: 'grain-close' } }, '*'));
    const grainClosePopupPromise = context.waitForEvent('page');
    await page.getByRole('button', { name: 'Choose payment card in main shell' }).click();
    const grainClosePopup = await grainClosePopupPromise;
    await page.locator('.open-grains li.current button').click();
    await expect.poll(() => grainClosePopup.isClosed()).toBe(true);
    assert.equal(await page.evaluate(() => Object.keys(sessionStorage).filter(k => k.startsWith('rustOfferTemplate:')).length), 0);
    await expect.poll(() => liveGrains.size).toBe(0);
  }

  async function recoveryAndRevocation() {
    await page.getByRole('link', { name: 'Alice grain', exact: true }).click();
    await page.frameLocator('iframe').getByRole('heading', { name: 'Embedded test grain' }).waitFor();
    progress('Rust restart and bridge reconnect');
    // The independent iframe document stays mounted while the shell reconnects.
    // Its server-side lease can still expire during that time.
    const interruptedApp = page.frames().find(frame => frame.url().startsWith(grainOrigin));
    await interruptedApp.evaluate(() => { window.unsavedDraft = 'local draft'; });
    rust.kill('SIGKILL'); await stop(rust);
    await page.getByRole('status').filter({hasText:'Reconnecting to Sandstorm…'}).waitFor();
    assert.equal(await interruptedApp.evaluate(() => window.unsavedDraft), 'local draft');
    assert.equal(await page.locator('main').evaluate(el => el.inert),true);
    leaseClockOffset += 46000;
    await bridge.sweepGrains();
    assert.equal(liveGrains.size, 0);
    await rm(socket, { force: true });
    rust = (await start(shellBinary, [], {
      RUST_SHELL_SOCKET: socket, RUST_SHELL_ORIGIN: proxy.origin, RUST_SHELL_DEV_PORT: vitePort?.toString(),
      RUST_SHELL_MAIN_URL: mainOrigin, RUST_SHELL_WILDCARD_HOST: new URL(mainOrigin).host, RUST_SHELL_BRIDGE_SOCKET: bridgeSocket,
      RUST_SHELL_FIXTURE_SOCKET: '', RUST_SHELL_BACKUP_DIR: directory,
    }, /Rust shell: (https:\/\/\S+)/)).child;
    await page.reload();
    await page.frameLocator('iframe').getByRole('heading', { name: 'Embedded test grain' }).waitFor();
    // Recreate Meteor's bridge over the same durable store while an app and
    // chooser are active. Startup discards UI sessions, never the linked login.
    const loginBeforeRestart = (await context.cookies()).find(c => c.name === '__Host-sandstorm-rust-session').value;
    const restartApp = page.frames().find(frame => frame.url().startsWith(grainOrigin));
    await restartApp.evaluate(() => parent.postMessage({powerboxRequest:{rpcId:'restart'}}, '*'));
    const restartPopupPromise = context.waitForEvent('page');
    await page.getByRole('button', {name:'Choose payment card in main shell'}).click();
    const restartPopup = await restartPopupPromise;
    bridgeOffline = true;
    changed();
    await page.getByRole('status').filter({hasText:'Reconnecting to Sandstorm…'}).waitFor();
    await expect.poll(() => restartPopup.isClosed()).toBe(true);
    bridge = createRustShellBridge(bridgeOptions);
    liveGrains.clear(); // Production removes marked Mongo UI sessions at startup.
    bridgeOffline = false;
    await page.getByRole('button', {name:'Reopen grain', exact:true}).waitFor();
    assert.equal(await page.locator('iframe').count(), 0, 'restart must not replay grain opening');
    assert.equal((await context.cookies()).find(c => c.name === '__Host-sandstorm-rust-session').value, loginBeforeRestart);
    await page.reload();
    await page.frameLocator('iframe').getByRole('heading', {name:'Embedded test grain'}).waitFor();
    await viewAllNotifications(page);
    await page.getByRole('heading', { name: /Alice notification/ }).waitFor();
    await expect.poll(() => liveGrains.size).toBe(1);
    const cookie = (await context.cookies()).find((cookie) => cookie.name === '__Host-sandstorm-rust-session');
    assert.equal((await rpcSession(context, proxy.origin, cookie.value)).account.name, 'Alice');
    assert.ok(Math.abs(cookie.expires - Date.now() / 1000 - 90 * 86400) < 300, 'login cookie lasts 90 days');
    assert.equal(cookie.httpOnly, true); assert.equal(cookie.secure, true); assert.equal(cookie.sameSite, 'Lax');
    assert.equal(await page.evaluate(() => document.cookie.includes('__Host-sandstorm-rust-session')), false);
    await page.evaluate(() => sessionStorage.setItem('rustOfferTemplate:orphaned-before-reload', 'stale credential'));
    await page.reload();
    await page.getByRole('heading', { name: /Alice notification/ }).waitFor();
    assert.equal(await page.evaluate(() => Object.keys(sessionStorage).filter(key => key.startsWith('rustOfferTemplate:')).length), 0,
      'a shell reload must clear stale template credentials even without opening a grain');
    assert.equal((await context.cookies()).find((entry) => entry.name === cookie.name).value, cookie.value,
      'ordinary reload must preserve the linked session');
    await expect.poll(() => [...observers.values()]).toEqual(expect.arrayContaining([
      {pages:{grains:0,notifications:0},query:undefined},
      {pages:{grains:0,notifications:0},query:undefined},
    ]));
    await expect.poll(() => [...observers.values()]).toHaveLength(2);
    progress('Idle subscription across the five-second transport timeout');
    const starts = observationStarts;
    await new Promise((resolve) => setTimeout(resolve, 6000));
    assert.equal(observationStarts, starts, 'idle watch must survive the ordinary five-second HTTP timeout');
    add('from-legacy', 'alice', 'Written by main shell');
    await page.getByRole('heading', { name: /Written by main shell/ }).waitFor();
    await page.getByRole('checkbox', {name:'Select Written by main shell'}).check();
    await page.getByRole('button', {name:'Dismiss', exact:true}).click();
    await page.getByRole('heading', { name: /Written by main shell/ }).waitFor({ state: 'detached' });
    assert.equal(rows.has('from-legacy'), false);
    await page.getByRole('checkbox', {name:'Select Alice notification'}).check();
    await page.getByRole('button', { name: 'Mark as read' }).click();
    await expect.poll(() => rows.get('alice-real-id').unread).toBe(false);
    assert.equal(rows.get('bob-real-id').unread, true);
    const deep = await context.newPage();
    await deep.goto(proxy.origin + '/grain/alice-hidden/deep?q=1#part');
    await deep.frameLocator('iframe').getByRole('heading', {name:'Embedded test grain'}).waitFor();
    await deep.getByRole('heading', {name:'Hidden grain', exact:true}).waitFor();
    await deep.goto(proxy.origin + '/grain/bob-grain');
    await expect(deep.getByRole('alert')).toContainText('Denied');
    await expect(deep.getByRole('alert')).not.toContainText('CAPNP');
    await expect(deep.locator('iframe:visible')).toHaveCount(0);
    await expect(deep.locator('iframe')).toHaveCount(1);
    await expect(deep.getByRole('link',{name:'Switch to Hidden grain'})).toBeVisible();
    await deep.close();
    const racing = await context.newPage();
    await racing.goto(proxy.origin + '/grains');
    holdOpen = true;
    await racing.getByRole('link', { name: 'Alice grain', exact: true }).click();
    await expect.poll(() => !!releaseOpen).toBe(true);
    await viewAllNotifications(racing);
    holdOpen = false; releaseOpen();
    await racing.waitForURL('**/notifications');
    await racing.getByRole('heading', {name:/Alice notification/}).waitFor();
    assert.equal(await racing.locator('iframe').count(), 0);
    // Only the original browser tab's restored background grain remains.
    await expect.poll(() => liveGrains.size).toBe(1);
    assert.equal(await racing.evaluate(async () => (await fetch('/auth/unknown')).status), 404);
    assert.equal(await racing.evaluate(async () => (await fetch('/missing.js')).status), 404);
    await racing.close();
    progress('Account switching, revocation, and logout');
    const other = await context.newPage();
    await other.goto(proxy.origin);
    await other.getByRole('heading', { name: /Alice notification/ }).waitFor();
    activeMainAccount = 'bob';
    await page.getByRole('button', {name:'Account: Alice',exact:true}).click();
    await expect(page.getByRole('link', { name: 'Switch account' })).toHaveCount(0);
    // Direct sign-in can still replace the session in other open tabs.
    await page.goto(proxy.origin + '/login');
    await page.getByRole('link',{name:'Use main shell sign-in'}).click();
    await page.getByRole('button', { name: 'Connect Bob' }).click();
    await viewAllNotifications(page);
    await page.getByRole('heading', { name: /Bob notification/ }).waitFor();
    await other.getByRole('heading', { name: /Bob notification/ }).waitFor();
    assert.equal(await other.getByRole('heading', { name: /Alice notification/ }).count(), 0);
    await other.getByRole('link', { name: 'Grains', exact: true }).click();
    await other.getByRole('link', { name: 'Bob grain', exact: true }).waitFor();
    await other.locator('.grain-item').getByText('Shared with you', { exact: true }).waitFor();
    assert.equal(await other.getByRole('link', { name: 'Alice grain', exact: true }).count(), 0);
    await other.getByRole('link', { name: 'Bob grain', exact: true }).click();
    await other.frameLocator('iframe').getByRole('heading', { name: 'Embedded test grain' }).waitFor();
    await other.frameLocator('iframe').locator('body').evaluate(() => parent.postMessage({ getGrainTitle: {}, rpcId: 'shared-title' }, '*'));
    await expect.poll(() => other.frameLocator('iframe').locator('body').evaluate(() => window.reply?.grainTitle)).toBe('Owner title');
    await page.getByRole('button', {name:'Account: Bob',exact:true}).click();
    await page.getByRole('button', { name: 'Sign out', exact: true }).click();
    await expect.poll(() => liveGrains.size).toBe(0);
    await expect.poll(() => other.locator('iframe').count()).toBe(0);
    await other.getByText('Sign in to open this grain.').waitFor();
    assert.equal(await other.locator('.grain-item').count(), 0);
    await expect(page).toHaveURL(proxy.origin + '/login');
    await page.getByRole('link',{name:'Use main shell sign-in'}).click();
    await page.getByRole('button', { name: 'Connect Bob' }).click();
    await viewAllNotifications(page);
    await page.getByRole('heading', { name: /Bob notification/ }).waitFor();
    users.bob.hash = 'revoked-by-main-shell';
    await page.getByRole('link', { name: 'Sign in with Sandstorm' }).waitFor();
    assert.equal(await page.locator('.notification-item').count(), 0);
    const freshContext = await browser.newContext();
    const fresh = await freshContext.newPage();
    activeMainAccount = 'alice';
    await fresh.goto(proxy.origin + '/grain/alice-hidden/clients?tab=sync#url');
    await fresh.getByText('Sign in to open this grain.').waitFor();
    await fresh.getByRole('link',{name:'Use main shell sign-in'}).click();
    await fresh.getByRole('button', {name:'Connect Alice'}).click();
    await fresh.frameLocator('iframe').getByRole('heading', {name:'Embedded test grain'}).waitFor();
    assert.equal(new URL(fresh.url()).pathname + new URL(fresh.url()).search + new URL(fresh.url()).hash,
      '/grain/alice-hidden/clients?tab=sync#url');
    for (const mode of ['failure','unsafe','redirect']) {
      logoutMode=mode;
      if(mode==='redirect') await freshContext.route('https://idp.example/logout**',route=>route.fulfill({contentType:'text/html',body:'Identity provider signed out'}));
      await fresh.getByRole('button',{name:'Account: Alice',exact:true}).click();
      await fresh.getByRole('button',{name:'Sign out',exact:true}).click();
      if(mode==='redirect') {
        await fresh.waitForURL('https://idp.example/logout?SAMLRequest=fixture');
        assert.equal((await freshContext.cookies(proxy.origin)).some(cookie=>cookie.name==='__Host-sandstorm-rust-session'),false);
        assert.equal((await rpcSession(freshContext, proxy.origin)).account, null);
      } else {
        await expect(fresh.getByRole('alert')).toContainText('Signed out of Sandstorm, but identity-provider logout could not start.');
        assert.equal((await rpcSession(freshContext, proxy.origin)).account, null);
        await expect(fresh).toHaveURL(proxy.origin + '/login');
        await fresh.getByRole('button',{name:'Alice (admin)',exact:true}).click();
        await fresh.getByRole('link',{name:'Alice grain',exact:true}).waitFor();
      }
    }
    logoutMode='none';
    await freshContext.close();
  }
}
