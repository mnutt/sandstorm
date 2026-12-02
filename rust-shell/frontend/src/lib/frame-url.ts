// Shell CSP permits HTTPS frames. The app must also be isolated from the
// document that owns its lease and match the origin used for postMessage.
export function frameUrl(value: string, declaredOrigin: string, shellOrigin = location.origin): URL {
  const url = new URL(value);
  if (url.protocol !== 'https:' || url.origin !== declaredOrigin || url.origin === shellOrigin ||
      url.username || url.password) {
    throw new Error('Invalid grain frame origin.');
  }
  return url;
}
