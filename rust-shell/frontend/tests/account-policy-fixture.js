import {setPresentation} from '../src/lib/shell-configuration';
import {mount} from 'svelte';
import Account from '../src/Account.svelte';
import {initialShellState} from '../src/lib/model';

window.setPresentation = setPresentation;
setPresentation(window.initialPolicy);
const model = initialShellState();
model.status = 'ready';
model.fixture = false;
model.accountKey = 'profile-fixture';
model.profile.value = await (await fetch('/fixture/profile')).json();
const service = {
  loadProfile() {},
  accountSettings: {call() {}},
  async saveProfile(profile) {
    const result = await fetch('/fixture/profile', {method:'POST', body:JSON.stringify(profile)});
    setPresentation(await result.json());
  },
};
mount(Account, {target:document.body, props:{model,service,link() {}}});
