import {flushSync, mount, tick} from 'svelte';
import {fromStore, writable} from 'svelte/store';
import Admin from '../src/Admin.svelte';

const snapshots = writable({isAdmin:true, ready:true});
const state = fromStore(snapshots);
window.replaceSnapshot = async () => {
  flushSync(() => snapshots.update(previous => ({...previous})));
  // Wait for any editor import started by this update and its Svelte render.
  await import('../src/admin/Configuration.svelte');
  await tick();
};
window.demote = () => snapshots.set({isAdmin:false, ready:true});
const configuration = Object.fromEntries(['appSources','maintenance','networking','personalization',
  'organization','hostingManagement','providers'].map(key => [key,{}]));
configuration.maintenance.adminAlertTime = '';
configuration.networking.ipBlacklist = '127.0.0.0/8';
const service = {
  client:{close() {}},
  saveNetworking:fill => {
    const settings = {};
    fill({_initSettings:() => settings});
    return {promise:() => new Promise(resolve => {
      window.finishSave = () => {
        configuration.networking = settings;
        resolve({result:{_isValue:true,value:{}}});
      };
    })};
  },
  read:() => ({promise:async () => ({result:{_isValue:true,value:configuration}})}),
};
mount(Admin,{target:document.body,props:{
  get isAdmin() { return state.current.isAdmin; },
  get ready() { return state.current.ready; },
  section:'networking', signedOut:false, link() {},
  connection:{signal:new AbortController().signal, run:promise=>promise,
    account:{adminConfiguration:()=>({getService:()=>service})}},
}});
