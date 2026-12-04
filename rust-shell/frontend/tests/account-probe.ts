import { Conn } from 'capnp-es';
import { Shell, OAuthProvider } from '../src/generated/shell';
import { WebSocketTransport } from '../src/lib/transport';

export async function checkSettings(email: string) {
  const socket = new WebSocket(location.origin.replace('https:', 'wss:') + '/rpc');
  await new Promise<void>((resolve, reject) => {
    socket.onopen = () => resolve();
    socket.onerror = () => reject(new Error('connect'));
  });
  const conn = new Conn(new WebSocketTransport(socket, error => conn.shutdown(error)));
  conn.onError = () => {};
  const account = conn.bootstrap(Shell).account().getAccount();
  try {
    const read = (await account.read().promise()).result;
    const rejected = (await account.setPrimaryEmail(p => {p.email = 'foreign@example.test';}).promise()).result;
    const updated = (await account.setPrimaryEmail(p => {p.email = email;}).promise()).result;
    const credential = read._isValue ? Array.from(read.value.credentials).find(row => row.name === email) : undefined;
    if (!credential) throw new Error('Missing email credential');
    const id = credential.id;
    const promoted = (await account.setLoginAllowed(p => {p.credentialId=id;p.allowed=true;}).promise()).result;
    const demoted = (await account.setLoginAllowed(p => {p.credentialId=id;p.allowed=false;}).promise()).result;
    const original = read._isValue ? Array.from(read.value.credentials).find(row => row.login) : undefined;
    if (!original) throw new Error('Missing original login');
    const lastLogin = (await account.unlink(p => {p.credentialId=original.id;}).promise()).result;
    const foreign = (await account.unlink(p => {p.credentialId='foreign-credential';}).promise()).result;
    const unlinked = (await account.unlink(p => {p.credentialId=id;}).promise()).result;
    return {
      promoted: promoted._isValue && Array.from(promoted.value.credentials).some(row => row.id===id && row.login),
      demoted: demoted._isValue && Array.from(demoted.value.credentials).some(row => row.id===id && !row.login),
      lastLogin: lastLogin._isFailure,
      foreign: foreign._isFailure,
      unlinked: unlinked._isValue && !Array.from(unlinked.value.credentials).some(row => row.id===id),
      read: read._isValue && Array.from(read.value.emails).some(row => row.email === email && row.verified),
      rejected: rejected._isFailure,
      updated: updated._isValue && Array.from(updated.value.emails).some(row => row.email === email && row.primary),
    };
  } finally {
    account.client.close();
    conn.shutdown();
  }
}

export async function linkEmail(email:string, code:string) {
  const socket=new WebSocket(location.origin.replace('https:','wss:')+'/rpc');
  await new Promise<void>((resolve,reject)=>{socket.onopen=()=>resolve();socket.onerror=()=>reject(new Error('connect'));});
  const conn=new Conn(new WebSocketTransport(socket,error=>conn.shutdown(error)));
  conn.onError=()=>{};
  const account=conn.bootstrap(Shell).account().getAccount();
  try {
    const invalid=(await account.verifyEmail(p=>{p.email=email;p.code='wrong';p.allowLogin=true;}).promise()).result;
    const result=(await account.verifyEmail(p=>{p.email=email;p.code=code;p.allowLogin=true;}).promise()).result;
    if (!result._isValue) throw new Error('Email link failed: '+result.failure.message);
    const linked=Array.from(result.value.credentials).find(row=>row.name===email && row.login);
    if (!linked) throw new Error('Verified email was not linked');
    const replay=(await account.verifyEmail(p=>{p.email=email;p.code=code;p.allowLogin=true;}).promise()).result;
    const unlinked=(await account.unlink(p=>{p.credentialId=linked.id;}).promise()).result;
    return {invalid:invalid._isFailure,linked:true,replay:replay._isFailure,unlinked:unlinked._isValue};
  } finally {account.client.close();conn.shutdown();}
}

export async function sendEmail(email:string) {
  const socket=new WebSocket(location.origin.replace('https:','wss:')+'/rpc');
  await new Promise<void>((resolve,reject)=>{socket.onopen=()=>resolve();socket.onerror=()=>reject(new Error('connect'));});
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
  const socket = new WebSocket(location.origin.replace('https:', 'wss:') + '/rpc');
  await new Promise<void>((resolve, reject) => {
    socket.onopen = () => resolve(); socket.onerror = () => reject(new Error('connect'));
  });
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
  const socket = new WebSocket(location.origin.replace('https:', 'wss:') + '/rpc');
  await new Promise<void>((resolve, reject) => {
    socket.onopen = () => resolve();
    socket.onerror = () => reject(new Error('account RPC connection failed'));
  });
  const conn = new Conn(new WebSocketTransport(socket, error => conn.shutdown(error)));
  const account = conn.bootstrap(Shell).account().getAccount();
  try {
    const result = (await account.verifyEmail(p => {
      p.email = email; p.code = code; p.allowLogin = false;
    }).promise()).result;
    return result._isValue;
  } finally { account.client.close(); conn.shutdown(); }
}
