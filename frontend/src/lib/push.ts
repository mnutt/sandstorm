import { writable } from 'svelte/store';
import type { ShellService } from './shell';
import { installedWindow, pinned } from './pwa';

export type Preferences = {
  publicKey: string; registered: boolean; matches: boolean; revision: string | null;
  scope: string; enabled: boolean; preview: string; hasPins: boolean; disabled?: boolean;
};
export async function pushRequest<T>(account:string, action:string, data:object = {}): Promise<T> {
  const response = await fetch('/api/push', {
    method:'POST', headers:{'Content-Type':'application/json'}, redirect:'error',
    body:JSON.stringify({account, action, grain:pinned, lang:navigator.language, ...data}),
  });
  if (!response.ok) {
    const errors:Record<number,string> = {
      401:'Sign in again to continue.',403:'Access denied.',409:'Settings changed in another window. Refresh and try again.',
      429:'Too many requests. Try again in a minute.',503:'Push is unavailable on this server.',
    };
    throw new Error(errors[response.status] || 'Could not update notification settings.');
  }
  return response.json();
}

export function unavailable(checkPermission=true) {
  if (!window.isSecureContext) return 'Open Sandstorm over HTTPS to use push.';
  if (!installedWindow() && (/iPhone|iPad|iPod/.test(navigator.userAgent) ||
      (navigator.platform === 'MacIntel' && navigator.maxTouchPoints > 1))) {
    return 'Use Share → Add to Home Screen, then open Sandstorm from the Home Screen.';
  }
  if (!navigator.serviceWorker || !window.PushManager || !window.Notification) return 'Push is unavailable in this browser.';
  if (checkPermission && Notification.permission === 'denied') return 'Notifications are blocked. Allow them in browser or device settings.';
  return '';
}

async function manager() {
  const registration = await Promise.race([navigator.serviceWorker.ready,
    new Promise<never>((_,reject)=>setTimeout(()=>reject(new Error('Service worker unavailable.')),10000))]);
  return registration.pushManager;
}

function decode(key:string) {
  return Uint8Array.from(atob(key.replace(/-/g,'+').replace(/_/g,'/')), c=>c.charCodeAt(0));
}
function sameKey(sub:PushSubscription, key:string) {
  const old = sub.options.applicationServerKey;
  if (!old) return true;
  const current = new Uint8Array(old);
  const bytes = decode(key);
  return bytes.length === current.length && bytes.every((b,i)=>b===current[i]);
}
function save(account:string, revision:string|null, sub:PushSubscription) {
  return pushRequest(account,revision ? 'renew' : 'enable',{revision,endpoint:sub.endpoint,...sub.toJSON().keys});
}

// An existing browser permission alone never opts another login into push.
async function inspect(account:string):Promise<Preferences> {
  const problem = unavailable(false);
  if (problem) throw new Error(problem);
  const sub = Notification.permission === 'granted' ? await (await manager()).getSubscription() : null;
  const status = () => pushRequest<Preferences>(account,'status',{endpoint:sub?.endpoint || '',...sub?.toJSON().keys});
  const info = await status();
  if (!info.registered) return info;
  if (!sub || Notification.permission !== 'granted') {
    await pushRequest(account,'disable',{revision:info.revision});
    return status();
  }
  if (info.disabled) return info;
  if (!sameKey(sub,info.publicKey)) return {...info,matches:false};
  if (!info.matches) {
    await save(account,info.revision,sub);
    return status();
  }
  return info;
}

export async function enable(account:string, info:Preferences) {
  if (await Notification.requestPermission() !== 'granted') throw new Error('Notification permission was not granted.');
  const m = await manager();
  const previous = await m.getSubscription();
  if (previous && !sameKey(previous,info.publicKey)) await previous.unsubscribe();
  const sub = await m.subscribe({userVisibleOnly:true,applicationServerKey:decode(info.publicKey)});
  await save(account,info.revision,sub);
  return inspect(account);
}

export async function disable(account:string, info:Preferences) {
  const m = await manager();
  const sub = await m.getSubscription();
  await pushRequest(account,'disable',{revision:info.revision});
  if (sub && (await m.getSubscription())?.endpoint===sub.endpoint) await sub.unsubscribe();
}

export const desktopKey = (account:string) => 'sandstorm.desktop.'+account;
export function desktopEnabled(account:string) {
  try { return localStorage.getItem(desktopKey(account))==='on' && Notification.permission==='granted'; }
  catch { return false; }
}
export function badge(count:number) {
  if (!installedWindow() || !navigator.setAppBadge) return;
  if (!(navigator as Navigator & {standalone?:boolean}).standalone &&
      (pinned ? !location.pathname.startsWith('/grain/'+pinned+'/') : location.pathname.startsWith('/grain/'))) return;
  void (count ? navigator.setAppBadge(count) : navigator.clearAppBadge()).catch(()=>{});
}
type State = { info?: Preferences; busy: boolean; problem: string; desktop: boolean };

// All consumers in a window share one reconciliation and one mutation at a time.
function createPushState(account: string) {
  let busy = false;
  let pending = false;
  async function run(action?: () => Promise<void>) {
    if (busy) { pending = true; return; }
    busy = true;
    state.update(s => ({...s, busy:true}));
    let notice = '';
    try { await action?.(); }
    catch (e) { notice = e instanceof Error ? e.message : 'Could not change notifications.'; }
    try {
      const info = await inspect(account);
      const problem = info.disabled ? 'Web Push is disabled by the administrator.' : unavailable();
      state.set({info, problem, busy:false, desktop:desktopEnabled(account)});
    } catch (e) {
      const problem = e instanceof Error ? e.message : 'Could not load push settings.';
      state.set({problem, busy:false, desktop:desktopEnabled(account)});
    } finally {
      busy = false;
      if (pending) { pending = false; void run(); }
    }
    return notice;
  }
  const state = writable<State>({busy:true, problem:'', desktop:desktopEnabled(account)}, () => {
    const refresh = () => { if (!document.hidden) void run(); };
    const changed = (e:MessageEvent) => { if (e.data?.type === 'pushChanged') refresh(); };
    const stored = (e:StorageEvent) => { if (e.key === desktopKey(account)) refresh(); };
    refresh();
    window.addEventListener('languagechange',refresh);
    window.addEventListener('storage',stored);
    document.addEventListener('visibilitychange',refresh);
    navigator.serviceWorker?.addEventListener?.('message',changed);
    return () => {
      window.removeEventListener('languagechange',refresh);
      window.removeEventListener('storage',stored);
      document.removeEventListener('visibilitychange',refresh);
      navigator.serviceWorker?.removeEventListener?.('message',changed);
    };
  });
  return { account, subscribe: state.subscribe, run };
}

let current: ReturnType<typeof createPushState> | undefined;
export function pushState(account:string) {
  if (current?.account !== account) current = createPushState(account);
  return current;
}

async function displayAlert(account:string, id:string, signal:AbortSignal) {
  const registration = await navigator.serviceWorker?.getRegistration();
  if (signal.aborted || !desktopEnabled(account)) return;
  const navigate = location.origin+(pinned?'/grain/'+pinned+'/.sandstorm':'')+'/notification/'+id;
  const options = {tag:'activity-'+id,body:'Open to view details.',data:{navigate}};
  if (registration?.active) await registration.showNotification('New activity',options);
  else new Notification('New activity',options).onclick=()=>location.assign(navigate);
}

export function watchDelivery(service:ShellService, account:string, update:(count:number)=>void) {
  const signal = service.connection.signal;
  let stop: (()=>void) | undefined;
  let desktop: boolean | undefined;
  let retry: ReturnType<typeof setTimeout> | undefined;
  function observe() {
    stop?.();
    clearTimeout(retry);
    if (signal.aborted || (!installedWindow() && !desktop)) return;
    stop = service.watchNotifications({page:0, unreadOnly:true, grainId:pinned, summaryOnly:true, desktop},
      (_, count, alerts) => {
        update(count);
        badge(count);
        for (const id of alerts) void displayAlert(account,id,signal).catch(()=>{});
      }, () => { retry = setTimeout(observe,5000); });
  }
  const unsubscribe = pushState(account).subscribe(state => {
    if (desktop === state.desktop) return;
    desktop = state.desktop;
    observe();
  });
  return () => { unsubscribe(); stop?.(); clearTimeout(retry); };
}
