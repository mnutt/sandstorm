export interface PowerboxCandidate {
  key: string; title: string; appTitle?: string; preferred?:boolean; disabledReason?: string; detail?: string; iconSrc?: string;
  paymentAcceptor?: boolean; identity?: boolean; uiView?: boolean; hostedObject?: boolean; urlInput?: boolean; emailInput?: boolean; oauthProvider?: 'github' | 'google';
  roles?: {key: string; title: string}[];
}
export type PowerboxState =
  | {status:'choices'; candidates:PowerboxCandidate[]; limited:boolean; hasMore:boolean; legacy:boolean}
  | {status:'provider'; title:string; origin:string; url:string}
  | {status:'oauth';request:string;url:string}
  | {status:'email'; address:string}
  | {status:'waiting'}
  | {status:'complete'; token:string; descriptor?:string};

export type PowerboxSelection =
  | {mode:'direct' | 'hosted' | 'oauthStart' | 'oauthFinish'}
  | {mode:'identity' | 'view'; role:string}
  | {mode:'url'; url:string}
  | {mode:'sendEmail'; email:string}
  | {mode:'verifyEmail'; code:string}
  | {mode:'acceptPayments'; sender:string; returnAddress:string; settingsUrl:string};

export type PowerboxOperation =
  | {type:'begin'; query:string[]; parent?:string}
  | {type:'more'; page:number; search:string}
  | {type:'select'; key:string; selection:PowerboxSelection}
  | {type:'poll'}
  | {type:'acknowledge'; token:string}
  | {type:'cancel'};

export interface PowerboxActions {
  call(request:string, operation:PowerboxOperation):Promise<PowerboxState>;
}
