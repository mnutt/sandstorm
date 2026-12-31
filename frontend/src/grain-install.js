import { loadInstaller } from './lib/install-dialog';

// Keep the temporary manifest key out of bookmarks and Home Screen launches.
history.replaceState(null, '', location.pathname);
// A suspended install tab can outlive the in-memory worker manifest.
const pin = JSON.parse(document.body.dataset.pin);
function refreshPin() {
  if (!document.hidden) navigator.serviceWorker.controller?.postMessage(pin);
}
navigator.serviceWorker.addEventListener('controllerchange', refreshPin);
document.addEventListener('visibilitychange', refreshPin);
window.addEventListener('pageshow', refreshPin);
window.addEventListener('focus', refreshPin);
const back = document.querySelector('#back');
back.onclick = event => {
  event.preventDefault();
  window.close();
  // Browsers can disallow closing a tab. Reloading opens the actual grain.
  setTimeout(() => location.reload(), 100);
};

async function prepareInstall() {
  // Use the component's platform detection and native install backend, but
  // keep the instructions and button in the page instead of showing a dialog.
  const installer = await loadInstaller(true);
  const button = document.querySelector('#install');
  const instructions = document.querySelector('#instructions');
  const apple = installer.isAppleMobilePlatform || installer.isAppleDesktopPlatform;
  if (apple) {
    instructions.textContent = installer.isAppleMobilePlatform
      ? 'Tap Share, choose Add to Home Screen, then tap Add.'
      : 'In Safari, open the File menu and choose Add to Dock.';
    return;
  }
  function ready() {
    if (!installer.isInstallAvailable) return;
    instructions.textContent = 'Install this shortcut to open the grain directly from your device.';
    button.hidden = false;
  }
  installer.addEventListener('pwa-install-available-event', ready);
  installer.addEventListener('pwa-install-success-event', () => {
    button.hidden = true;
    instructions.textContent = 'Shortcut installed.';
  });
  installer.addEventListener('pwa-install-fail-event', event => {
    button.hidden = !event.detail.fallbackAvailable;
    instructions.textContent = 'Try again or choose Install app from your browser menu.';
  });
  button.onclick = async () => {
    button.disabled = true;
    try {
      await installer.install();
    } finally {
      button.disabled = false;
    }
  };
  ready();
}

void prepareInstall().catch(error => console.warn('Could not load installer', error));
