import { mount } from 'svelte';
import PushSettings from '../src/PushSettings.svelte';

mount(PushSettings, {target:document.body, props:{
  bell:true, model:{accountKey:'alice',activeGrain:{title:'Team notes'}},
}});
