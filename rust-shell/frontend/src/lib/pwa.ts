export function installedWindow() {
  return globalThis.matchMedia?.('(display-mode: standalone)').matches ||
    !!(navigator as Navigator & { standalone?: boolean }).standalone;
}
