// Isolate the app from its shell and match the origin used for postMessage.
export function frameUrl(value: string, declaredOrigin: string, shellOrigin = location.origin): URL {
  const url = new URL(value);
  const localHttp = shellOrigin.startsWith('http://') && url.protocol === 'http:' &&
    (url.hostname === 'localhost' || url.hostname.endsWith('.localhost') || url.hostname === '127.0.0.1');
  if ((!localHttp && url.protocol !== 'https:') || url.origin !== declaredOrigin || url.origin === shellOrigin ||
      url.username || url.password) {
    throw new Error('Invalid grain frame origin.');
  }
  return url;
}

// A reconnect must reuse the exact iframe URL, including its original path.
// The app may since have navigated and reported a new path to the shell.
export function resumeLease(url: string): string {
  const id = new URL(url).searchParams.get('sessionid');
  if (!id) throw new Error('Missing grain session.');
  return id;
}

export function checkResume(previous: string, next: URL, key: string) {
  if (!key || next.origin !== new URL(previous).origin || resumeLease(next.href) !== resumeLease(previous)) {
    throw new Error('Grain session changed.');
  }
}
