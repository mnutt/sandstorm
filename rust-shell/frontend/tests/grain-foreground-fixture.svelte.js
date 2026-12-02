import { mount, tick } from 'svelte';
import GrainFrame from '../src/GrainFrame.svelte';

const props = $state({
  active:false, unread:true, canManage:false,
  toolbarTarget:document.querySelector('header'),
  grain:{grainId:'sample', title:'Sample', url:'/document', path:'/', origin:location.origin},
  acknowledgeActivity:async () => { window.reads++; },
});
window.reads = 0;
window.changeFrame = async changes => { Object.assign(props, changes); await tick(); };
mount(GrainFrame, {target:document.body, props});
