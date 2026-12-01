import { mount } from 'svelte';
import App from './App.svelte';

const target = document.getElementById('app')!;
if (location.pathname === '/setup' || location.pathname.startsWith('/setup/token/')) {
  void import('./Setup.svelte').then(({default: Setup}) => mount(Setup, {target}));
} else {
  mount(App, {target});
}
