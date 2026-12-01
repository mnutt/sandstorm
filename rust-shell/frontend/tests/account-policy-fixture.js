import {mount} from 'svelte';
import Account from '../src/Account.svelte';
import {initialShellState} from '../src/lib/model';

const model = initialShellState();
model.status = 'ready';
model.fixture = false;
model.accountKey = 'profile-fixture';
model.profile.value = await (await fetch('/fixture/profile')).json();
const service = {
  loadProfile() {},
  accountSettings: {call() {}},
  async saveProfile(profile) {
    await fetch('/fixture/profile', {method:'POST', body:JSON.stringify(profile)});
  },
};
mount(Account, {target:document.body, props:{model,service,link() {}}});
