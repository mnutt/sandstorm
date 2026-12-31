import { installedWindow, activityLink, pinned } from './pwa';
import {adminPages, isAdminSection, type AdminSection} from './admin-pages';
export type Route = {page:'admin'; section?:AdminSection} | { page: 'users'; id?: string } | { page: 'signup'; key: string } | { page: 'install'; packageId?: string; url: string } | { page: 'apps'; appId?: string } | { page: 'transfers' | 'invite-users' | 'notifications' | 'grains' | 'trash' | 'account' | 'login' | 'oauth-complete' | 'missing' } | { page: 'grainlog'; grainId: string } | { page: 'grain'; grainId: string; path: string } | { page: 'shared'; webkey: string; path: string };
export function appPath(value: string): string | null {
  if (!value || !value.startsWith('/') || value.startsWith('//') || /[\\\u0000-\u001f\u007f]/.test(value)) return null;
  const url = new URL(value, 'https://app.invalid');
  return url.origin === 'https://app.invalid' && !url.pathname.startsWith('//')
    ? url.pathname + url.search + url.hash : null;
}
function currentUrl() {
  const url = new URL(location.href);
  if (url.pathname === '/' || url.pathname === '/grains') {
    url.pathname = '/grain';
    history.replaceState(history.state, '', url);
  }
  return url;
}
export function readRoute(url = currentUrl()): Route {
  if (activityLink(url.pathname) || url.pathname === '/notifications') return { page: 'notifications' };
  const signup = url.pathname.match(/^\/signup\/([a-zA-Z0-9_-]+)$/);
  if (signup) return {page:'signup', key:signup[1]};
  if (url.pathname === '/transfers') return {page:'transfers'};
  if (url.pathname === '/trash') return { page: 'trash' };
  if (url.pathname === '/' || url.pathname === '/grains' || url.pathname === '/grain') return { page: 'grains' };
  if (url.pathname === '/oauth-complete') return {page:'oauth-complete'};
  if (url.pathname === '/login') return {page:'login'};
  if (url.pathname === '/admin') return {page:'admin'};
  const admin = url.pathname.match(/^\/admin\/([^/]+)$/);
  if(admin && isAdminSection(admin[1])) return {page:'admin',section:admin[1]};
  if (url.pathname === '/admin/users/invite') return {page:'invite-users'};
  if (url.pathname === '/admin/users') return {page:'users'};
  const user = url.pathname.match(/^\/admin\/users\/([a-zA-Z0-9_-]+)$/);
  if (user) return {page:'users', id:user[1]};
  if (url.pathname === '/account') return { page: 'account' };
  if (url.pathname === '/install') return { page: 'install', url: '' };
  const install = url.pathname.match(/^\/install\/([a-f0-9]{32})\/?$/);
  if (install) return { page: 'install', packageId: install[1], url: url.searchParams.get('url') || '' };
  if (url.pathname === '/apps') return { page: 'apps' };
  const app = url.pathname.match(/^\/apps\/([a-zA-Z0-9_-]{1,128})\/?$/);
  if (app) return { page: 'apps', appId: app[1] };
  const shared = url.pathname.match(/^\/shared\/([a-zA-Z0-9_-]{1,256})(\/.*)?$/);
  if (shared) {
    const path = appPath((shared[2] || '/') + url.search + url.hash);
    if (path) return {page:'shared',webkey:shared[1],path};
  }
  const log = url.pathname.match(/^\/grainlog\/([a-zA-Z0-9_-]+)$/);
  if (log) return {page:'grainlog', grainId:log[1]};
  const match = url.pathname.match(/^\/grain\/([^/]+)(\/.*)?$/);
  if (match) {
    let id;
    try { id = decodeURIComponent(match[1]); } catch { return { page: 'missing' }; }
    const path = appPath((match[2] || '/') + url.search + url.hash);
    if (/^[a-zA-Z0-9_-]{1,128}$/.test(id) && path) return { page: 'grain', grainId: id, path };
  }
  return { page: 'missing' };
}
export function grainLogRoute(id: string) { return '/grainlog/' + encodeURIComponent(id); }
// Keep installed grain roots inside the manifest scope /grain/<id>/.
export function grainRoute(id: string, path = '/') { return '/grain/' + encodeURIComponent(id) + (path === '/' && !installedWindow() ? '' : path); }
export function sharedRoute(webkey:string,path='/') { return '/shared/' + encodeURIComponent(webkey) + (path === '/' ? '' : path); }
export function appRoute(id: string) { return '/apps/' + encodeURIComponent(id); }
export function installRoute(id: string, url = '') { return '/install/' + encodeURIComponent(id) + (url ? '?url=' + encodeURIComponent(url) : ''); }
export function routeKey(route: Route): string {
  switch (route.page) {
    case 'admin': return route.section ? '/admin/'+route.section : '/admin';
    case 'users': return route.id ? '/admin/users/' + encodeURIComponent(route.id) : '/admin/users';
    case 'invite-users': return '/admin/users/invite';
    case 'signup': return '/signup/' + route.key;
    case 'install': return route.packageId ? installRoute(route.packageId, route.url) : '/install';
    case 'apps': return route.appId ? appRoute(route.appId) : '/apps';
    case 'shared': return sharedRoute(route.webkey, route.path);
    case 'grainlog': return grainLogRoute(route.grainId);
    case 'grains': return '/grain';
    case 'grain': return grainRoute(route.grainId, route.path);
    default: return '/' + route.page;
  }
}
const returnKey = 'rustShellReturnRoute';
export function rememberRoute() {
  const route = readRoute();
  if (route.page === 'missing' || route.page === 'login' || route.page === 'oauth-complete') return;
  try { sessionStorage.setItem(returnKey, JSON.stringify({ path: routeKey(route), expires: Date.now() + 300000 })); } catch {}
}
export function initialRoute() {
  if (pinned) return readRoute();
  try {
    const saved = JSON.parse(sessionStorage.getItem(returnKey) || 'null');
    const returning = location.pathname === '/grain' || location.pathname === '/grains';
    if (returning || saved?.expires <= Date.now()) sessionStorage.removeItem(returnKey);
    if (returning && saved?.expires > Date.now() && typeof saved.path === 'string' && saved.path.startsWith('/') && !saved.path.startsWith('//')) {
      const url = new URL(saved.path, location.origin);
      if (url.origin === location.origin && readRoute(url).page !== 'missing') history.replaceState(null, '', saved.path);
    }
  } catch {}
  return readRoute();
}

// Only destinations implemented for notifications can bypass the legacy shell.
export function notificationDestination(path: string): {path:string;label:string;grainPath?:string} | null {
  if (!path || appPath(path) !== path) return null;
  const route = readRoute(new URL(path, 'https://shell.invalid'));
  if (route.page === 'grain') return {path, label:'Open grain', grainPath:grainRoute(route.grainId)};
  if (route.page === 'admin') return {path, label:route.section ? adminPages[route.section][0] : 'Open administration'};
  if (route.page === 'users') return {path, label:'Manage users'};
  if (route.page === 'invite-users') return {path,label:'Manage invitations'};
  if (path === '/install') return {path,label:'Review updates'};
  return null;
}
