import { readable } from 'svelte/store';

const defaults = {
  status:'loading' as 'loading' | 'ready' | 'unavailable', needsPolicyAgreement:false,
  serverTitle:'', logoUrl:'', splashUrl:'', termsUrl:'', privacyUrl:'', billingPromptUrl:'',
  signupDialog:"You've been invited to join this Sandstorm server!",
  adminAlert:'', adminAlertUrl:'', adminAlertTime:'', accountExpires:'',
  whitelabelCustomLoginProviderName:'', whitelabelHideSendFeedback:false,
  whitelabelHideTroubleshooting:false, whiteLabelHideAbout:false, whitelabelUseServerTitleForHomeText:false,
};

export type ShellPresentation = typeof defaults;

export const presentation = readable(defaults, (set,update) => {
  let request:AbortController | undefined;
  async function refresh() {
    request?.abort();
    const controller=request=new AbortController();
    try {
      const response=await fetch('/api/shell-configuration', {signal:AbortSignal.any([controller.signal,AbortSignal.timeout(10000)]),cache:'no-store'});
      if (!response.ok) throw new Error('Presentation unavailable');
      const value=await response.json();
      if (!controller.signal.aborted) set({...defaults,...value,status:'ready'});
    } catch {
      // Keep a known policy during a failed refresh. Bridge-only shells can edit
      // profiles even when their first presentation request fails.
      if (!controller.signal.aborted) update(value => value.status==='loading' ? {...value,status:'unavailable'} : value);
    }
  }
  function viewerChanged() {
    set(defaults);
    void refresh();
  }
  viewerChanged();
  window.addEventListener('sandstorm-presentation-viewer-changed',viewerChanged);
  const timer=window.setInterval(refresh,30000);
  window.addEventListener('focus',refresh);
  window.addEventListener('sandstorm-configuration-changed',refresh);
  return () => {
    request?.abort();
    clearInterval(timer);
    window.removeEventListener('sandstorm-presentation-viewer-changed',viewerChanged);
    window.removeEventListener('focus',refresh);
    window.removeEventListener('sandstorm-configuration-changed',refresh);
  };
});

function countdown(date:Date, now:number) {
  const delta=date.getTime()-now;
  for (const [unit,length] of [['day',86400000],['hour',3600000],['minute',60000],['second',1000]] as const) {
    if (delta>=length) {
      const count=Math.floor(delta/length);
      return 'in '+count+' '+unit+(count===1?'':'s');
    }
  }
  return delta>=-3600000 ? 'any moment' : '';
}

export function maintenanceBanner(settings:ShellPresentation, appName:string, now:number) {
  const schedule=new Date(settings.adminAlertTime);
  const expiration=new Date(settings.accountExpires);
  let hidden=false;
  const text=settings.adminAlert.replace(/\$TIME|\$DATE|\$IN_COUNTDOWN|\$ACCOUNT_EXPIRES_IN|\$ACCOUNT_EXPIRES|\$APPNAME/g, token=>{
    if (token==='$APPNAME') return appName;
    const date=token.startsWith('$ACCOUNT') ? expiration : schedule;
    const value=!Number.isFinite(date.getTime()) ? '' :
      token==='$DATE' ? date.toLocaleDateString() :
      token==='$IN_COUNTDOWN' || token==='$ACCOUNT_EXPIRES_IN' ? countdown(date,now) : date.toLocaleTimeString();
    if (!value) hidden=true;
    return value;
  });
  if (!text || hidden) return undefined;
  // Substitute only into an already-validated URL, encoding the app name as data.
  const link=settings.adminAlertUrl.replaceAll('$APPNAME',()=>encodeURIComponent(appName));
  return {text,link};
}
