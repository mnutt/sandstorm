import { mount } from 'svelte';
import Grains from '../src/Grains.svelte';
import Notifications from '../src/Notifications.svelte';
import { observeSubscription } from '../src/lib/observation';

const grains = location.pathname.endsWith('/grains');
const watches = window.watches = [];
const connection = {run: promise => promise};
function watch(query, changed, failed) {
  const calls = {query, changed, observersReleased:0, subscriptionsReleased:0, cancels:0};
  watches.push(calls);
  return observeSubscription(connection, fail => {
    calls.fail = fail;
    const subscription = {
      cancel: () => ({promise: async () => { calls.cancels++; }}),
      client: {close: () => { calls.subscriptionsReleased++; }},
      whenClosed: () => ({promise: () => new Promise(resolve => { calls.end = resolve; })}),
    };
    return {
      request: () => new Promise(resolve => { calls.establish = () => resolve({subscription}); }),
      releaseObserver: () => { calls.observersReleased++; },
    };
  }, failed);
}
mount(grains ? Grains : Notifications, {target:document.body, props:{
  model:{accountKey:'alice', status:'ready', fixture:false, entries:[{id:'old', title:'Unscoped notification'}]},
  service:{watchGrains:watch, watchNotifications:watch}, navigate:() => {}, trash:grains,
}});
