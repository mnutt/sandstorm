import type { PWAInstallElement } from '@khmyznikov/pwa-install';

// Chromium can offer installation long before the user opens the account menu.
let prompt: BeforeInstallPromptEvent | null = null;
function rememberPrompt(event: BeforeInstallPromptEvent) {
  event.preventDefault();
  prompt = event;
}
window.addEventListener('beforeinstallprompt', rememberPrompt);
window.addEventListener('appinstalled', () => { prompt = null; });

let dialog: PWAInstallElement | undefined;

export async function loadInstaller(inline = false) {
  await import('@khmyznikov/pwa-install');
  if (!dialog) {
    const manifest = document.querySelector<HTMLLinkElement>('link[rel="manifest"]')!;
    dialog = document.createElement('pwa-install') as PWAInstallElement;
    dialog.manifestUrl = manifest.href;
    dialog.manualApple = true;
    dialog.manualChrome = true;
    dialog.manualHowTo = true;
    dialog.disableFallback = inline;
    dialog.externalPromptEvent = prompt;
    // Once connected the component handles subsequent prompt events itself.
    document.body.append(dialog);
    window.removeEventListener('beforeinstallprompt', rememberPrompt);
    prompt = null;
  }
  await dialog.updateComplete;
  return dialog;
}

export async function showInstallDialog() {
  const installer = await loadInstaller();
  // Apple availability is reported shortly after load.
  if (!installer.isInstallAvailable && !installer.isAppleMobilePlatform && !installer.isAppleDesktopPlatform) return false;
  installer.showDialog();
  return true;
}
