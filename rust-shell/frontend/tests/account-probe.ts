import { Conn } from 'capnp-es';
import { Shell, OAuthProvider } from '../src/generated/shell';
import { openRpcSocket } from './rpc-socket';
import { WebSocketTransport } from '../src/lib/transport';

export async function sendEmail(email:string) {
  const socket = await openRpcSocket();
  const conn=new Conn(new WebSocketTransport(socket,error=>conn.shutdown(error)));conn.onError=()=>{};
  const account=conn.bootstrap(Shell).account().getAccount();
  try {
    const result=(await account.sendEmail(p=>{p.email=email;p.allowLogin=true;}).promise()).result;
    return result._isValue ? {sent:true,error:''} : {sent:false,error:result.failure.message};
  } catch (error) {
    return {sent:false,error:String(error)};
  } finally {account.client.close();conn.shutdown();}
}

export async function oauthAttempt(operation: 'start' | 'finish' | 'cancel', request = '', provider: 'github' | 'google' | 'oidc' | 'saml' = 'github') {
  const socket = await openRpcSocket();
  const conn = new Conn(new WebSocketTransport(socket, error => conn.shutdown(error)));
  conn.onError = () => {};
  const account = conn.bootstrap(Shell).account().getAccount();
  try {
    const call = provider === 'saml'
      ? operation === 'start' ? account.startSaml()
        : operation === 'finish' ? account.finishSaml(p => {p.request=request;})
        : account.cancelSaml(p => {p.request=request;})
      : operation === 'start' ? account.startOAuth(p => {p.provider = provider === 'oidc' ? OAuthProvider.OIDC : provider === 'google' ? OAuthProvider.GOOGLE : OAuthProvider.GITHUB;})
      : operation === 'finish' ? account.finishOAuth(p => {p.provider = provider === 'oidc' ? OAuthProvider.OIDC : provider === 'google' ? OAuthProvider.GOOGLE : OAuthProvider.GITHUB; p.request = request;})
      : account.cancelOAuth(p => {p.provider = provider === 'oidc' ? OAuthProvider.OIDC : provider === 'google' ? OAuthProvider.GOOGLE : OAuthProvider.GITHUB; p.request = request;});
    const result = (await call.promise()).result;
    return result._isValue ? {ok:true, request:result.value.authorization.request, url:result.value.authorization.url} : {ok:false};
  } catch (error) { throw new Error(String(error)); }
  finally {account.client.close(); conn.shutdown();}
}

export async function verifyNonloginEmail(email: string, code: string) {
  const socket = await openRpcSocket();
  const conn = new Conn(new WebSocketTransport(socket, error => conn.shutdown(error)));
  const account = conn.bootstrap(Shell).account().getAccount();
  try {
    const result = (await account.verifyEmail(p => {
      p.email = email; p.code = code; p.allowLogin = false;
    }).promise()).result;
    return result._isValue;
  } finally { account.client.close(); conn.shutdown(); }
}
