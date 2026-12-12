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
