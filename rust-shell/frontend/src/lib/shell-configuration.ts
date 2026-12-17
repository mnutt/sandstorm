import { writable } from 'svelte/store';

const defaults = {
  status:'loading' as 'loading' | 'ready', needsPolicyAgreement:false,
  serverTitle:'', logoUrl:'', splashUrl:'', termsUrl:'', privacyUrl:'', billingPromptUrl:'',
  signupDialog:"You've been invited to join this Sandstorm server!",
  adminAlert:'', adminAlertUrl:'', adminAlertTime:'', accountExpires:'',
  whitelabelCustomLoginProviderName:'', whitelabelHideSendFeedback:false,
  whitelabelHideTroubleshooting:false, whiteLabelHideAbout:false, whitelabelUseServerTitleForHomeText:false,
};

export type ShellPresentation = typeof defaults;

export const presentation = writable<ShellPresentation>(defaults);

export function setPresentation(settings: Partial<ShellPresentation> | null) {
  presentation.set(settings ? {...defaults, ...settings, status:'ready'} : defaults);
}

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
