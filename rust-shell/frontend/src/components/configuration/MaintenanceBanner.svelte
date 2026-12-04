<script lang="ts">
  import { presentation, maintenanceBanner } from '../../lib/shell-configuration';
  let {appName=''}:{appName?:string}=$props();
  let now=$state(Date.now());
  $effect(()=>{
    if (!/\$IN_COUNTDOWN|\$ACCOUNT_EXPIRES_IN/.test($presentation.adminAlert)) return;
    now=Date.now();
    const timer=setInterval(()=>now=Date.now(),1000);
    return ()=>clearInterval(timer);
  });
  const banner=$derived(maintenanceBanner($presentation,appName,now));
</script>
{#if banner}
  <div class="banner" role="region" aria-label="Maintenance message">
    {#if banner.link}<a href={banner.link}>{banner.text}</a>{:else}{banner.text}{/if}
  </div>
{/if}
<style>
  .banner {padding:.35rem .65rem; border-radius:var(--ss-radius-control); background:var(--ss-surface); color:var(--ss-text); overflow-wrap:anywhere; min-width:0; max-width:32rem; max-height:6rem; overflow:auto}
  a {color:var(--ss-brand)}
</style>
