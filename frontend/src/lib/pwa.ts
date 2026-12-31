export function installedWindow() {
  return globalThis.matchMedia?.('(display-mode: standalone)').matches ||
    !!(navigator as Navigator & { standalone?: boolean }).standalone;
}

export function activityLink(path: string) {
  return /^\/(?:grain\/([a-zA-Z0-9_-]+)\/\.sandstorm\/)?notification\/([a-zA-Z0-9_-]+)$/.exec(path);
}

function launchPin() {
  if (typeof window === 'undefined' || !window.location?.href) return '';
  const url = new URL(location.href);
  const grain = /^\/grain\/([a-zA-Z0-9_-]{1,128})\//.exec(url.pathname)?.[1];
  const marked = grain && url.pathname === '/grain/' + grain + '/' && url.searchParams.get('sandstorm-pwa') === 'grain';
  if (marked) {
    url.searchParams.delete('sandstorm-pwa');
    history.replaceState(history.state, '', url);
  }
  if (!installedWindow()) return '';
  let pin = marked ? grain : activityLink(url.pathname)?.[1] || '';
  try {
    const key = 'sandstorm.launchGrain';
    if (grain && (performance.getEntriesByType('navigation')[0] as PerformanceNavigationTiming | undefined)?.type === 'reload' && sessionStorage.getItem(key) === grain) pin = grain;
    sessionStorage.setItem(key, pin);
  } catch { /* Storage is optional. */ }
  return pin;
}
export const pinned = launchPin();
