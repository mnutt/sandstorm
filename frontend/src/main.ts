import { mount } from 'svelte';
import App from './App.svelte';

mount(App, {target: document.getElementById('app')!});

if ('serviceWorker' in navigator) {
  const register = () => navigator.serviceWorker.register('/pwa-service-worker.js')
    .catch(error => console.warn('Could not register the Sandstorm service worker', error));
  if (document.readyState === 'complete') void register();
  else window.addEventListener('load', register, { once: true });
}
