import type { GrainSession$Client, PowerboxRequest$Client, PowerboxState as WireState } from '../generated/shell';
import { unwrap, ApplicationError } from './results';
import { FailureCode, HttpOAuthProvider } from '../generated/shell';
import type { ShellConnection } from './connection';
import type { PowerboxOperation, PowerboxState } from './powerbox-native';

function state(value: WireState): PowerboxState {
  if (value._isChoices) return {status:'choices',limited:value.choices.limited,hasMore:value.choices.hasMore,legacy:value.choices.legacy,
    candidates:[...value.choices.candidates].map(c=>({key:c.key,title:c.title,appTitle:c.appTitle,preferred:c.preferred,disabledReason:c.disabledReason,detail:c.detail,iconSrc:c.iconSrc,
      paymentAcceptor:c.paymentAcceptor,identity:c.identity,uiView:c.uiView,hostedObject:c.hostedObject,urlInput:c.urlInput,emailInput:c.emailInput,oauthProvider:c.oauthProvider === HttpOAuthProvider.GITHUB ? 'github' as const : c.oauthProvider === HttpOAuthProvider.GOOGLE ? 'google' as const : undefined,
      roles:[...c.roles].map(r=>({key:r.key,title:r.title}))}))};
  if (value._isProvider) return {status:'provider',title:value.provider.title,origin:value.provider.origin,url:value.provider.url};
  if (value._isOauth) return {status:'oauth',request:value.oauth.request,url:value.oauth.url};
  if (value._isEmail) return {status:'email',address:value.email};
  if (value._isComplete) return {status:'complete',token:value.complete.token,descriptor:value.complete.descriptor};
  if (value._isWaiting) return {status:'waiting'};
  if (value._isClosed) throw new ApplicationError(FailureCode.EXPIRED, 'Connection request closed.');
  throw new Error('Unsupported connection request state.');
}

interface RequestEntry {
  client?: PowerboxRequest$Client;
  parent?: string;
  poll?: Promise<PowerboxState>;
}

/** UI correlation IDs stay local. Remote authority is carried by request capabilities. */
export class PowerboxRequests {
  private requests = new Map<string,RequestEntry>();
  constructor(private connection:ShellConnection) {}
  reset() {
    for (const {client} of this.requests.values()) if (client) this.release(client);
    this.requests.clear();
  }
  private cancel(id:string) {
    const entry=this.requests.get(id);
    if (!entry) return;
    this.requests.delete(id);
    for (const [child,request] of this.requests) if (request.parent===id) this.cancel(child);
    if (entry.client) return this.release(entry.client);
  }
  private release(client:PowerboxRequest$Client) {
    return this.connection.run(client.cancel().promise(),'Cancel connection request').catch(()=>{}).finally(()=>client.client.close());
  }
  async call(session:GrainSession$Client, id:string, operation:PowerboxOperation):Promise<PowerboxState> {
    if (operation.type === 'begin') {
      if (this.requests.has(id)) throw new Error('Connection request is already open.');
      const {query, parent} = operation;
      const fill=(p:{_initQuery:(length:number)=>{set:(index:number,value:string)=>void}})=>{const list=p._initQuery(query.length);query.forEach((v,i)=>list.set(i,v));};
      const parentRequest=parent ? this.requests.get(parent)?.client : undefined;
      if (parent && !parentRequest) throw new Error('Provider request closed.');
      const entry: RequestEntry = {parent};
      this.requests.set(id,entry);
      try {
        const request=parentRequest ? parentRequest.nested(fill) : session.beginPowerbox(fill);
        const result=await this.connection.run(request.promise(),'Open connection request',{onLateResult:r=>{if(r.result._isValue)this.release(r.request);}});
        const value=unwrap(result.result);
        try {
          if (this.requests.get(id)!==entry) throw new Error('Connection request closed.');
          const view=state(value);
          entry.client=result.request;
          return view;
        } catch (error) {
          this.release(result.request);
          throw error;
        }
      } catch (error) {
        if (this.requests.get(id)===entry) this.requests.delete(id);
        throw error;
      }
    }
    const current=this.requests.get(id);
    if (!current) {if(operation.type === 'cancel') return {status:'waiting'};throw new Error('Connection request closed.');}
    if (operation.type === 'cancel') {await this.cancel(id);return {status:'waiting'};}
    const client=current.client;
    if (!client) throw new Error('Connection request is still opening.');
    if (operation.type === 'acknowledge') {
      await this.connection.run(client.acknowledge(p=>{p.token=operation.token;}).promise(),'Confirm connection result');
      if (this.requests.get(id)!==current) throw new Error('Connection request closed.');
      return {status:'waiting'};
    }
    if (operation.type === 'poll') {
      // A local timeout leaves the server wait running. An explicit retry joins it.
      current.poll ??= Promise.resolve(client.poll().promise())
        .then(reply=>state(unwrap(reply.result)))
        .finally(()=>{ current.poll = undefined; });
      const value = await this.connection.run(current.poll,'Wait for connection result');
      if (this.requests.get(id)!==current) throw new Error('Connection request closed.');
      return value;
    }
    const request=operation.type === 'more' ? client.more(p=>{
      p.page=operation.page;
      p.search=operation.search;
    }) : client.select(p=>{
      const selection = p._initSelection();
      selection.key = operation.key;
      const input = operation.selection;
      switch(input.mode) {
        case 'acceptPayments': {
          const invoice = selection._initAcceptPayments();
          invoice.sender = input.sender;
          invoice.returnAddress = input.returnAddress;
          invoice.settingsUrl = input.settingsUrl;
          break;
        }
        case 'identity':selection.identity=input.role;break;
        case 'view':selection.view=input.role;break;
        case 'hosted':selection.hosted=true;break;
        case 'url':selection.url=input.url;break;
        case 'sendEmail':selection.sendEmail=input.email;break;
        case 'verifyEmail':selection.verifyEmail=input.code;break;
        case 'oauthStart':selection.startOAuth=true;break;
        case 'oauthFinish':selection.finishOAuth=true;break;
        case 'direct':selection.direct=true;break;
        default: {
          input satisfies never;
          throw new Error('Unknown Powerbox selection.');
        }
      }
    });
    const result=await this.connection.run(request.promise(),'Connection request');
    if (this.requests.get(id)!==current) throw new Error('Connection request closed.');
    return state(unwrap(result.result));
  }
}
