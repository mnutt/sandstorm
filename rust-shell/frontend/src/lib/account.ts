import { AccountStateChange, OAuthProvider, type DirectAccess, type ManagedUser, type UserDirectory_Sort } from '../generated/shell';
import { unwrap, applicationErrorMessage } from './results';
import type { ShellConnection } from './connection';

function userRow(row: ManagedUser) {
  return {id:row.id, name:row.name, handle:row.handle, picture:row.picture, access:row.access,
    effectiveAccess:row.effectiveAccess, createdAt:row.createdAt, lastActive:row.lastActive,
    credentials:[...row.credentials].map(c=>({id:c.id,service:c.service,name:c.name,login:c.login,
      organizationMember:c.organizationMember,createdAt:c.createdAt,lastActive:c.lastActive,
      emails:[...c.emails].map(e=>({email:e.email,verified:e.verified,primary:e.primary}))})),
    purging:row.purging, deletionEligibleAt:row.deletionEligibleAt, suspensionInitiator:row.suspensionInitiator,
    deletionPending:row.deletionPending,suspended:row.suspended, demo:row.demo, own:row.ownAccount};
}
export interface DirectoryOptions {
  sort: UserDirectory_Sort; descending: boolean; admins: boolean; members: boolean; visitors: boolean;
}
export type UserRow = ReturnType<typeof userRow>;

export interface AccountSettings {
  canInvite?: boolean;
  emailEnabled: boolean;
  githubEnabled?: boolean;
  googleEnabled?: boolean;
  oidcEnabled?: boolean;
  samlEnabled?: boolean;
  authorization?: {request:string; url?:string; pending?:boolean};
  emails: {email: string; verified: boolean; primary: boolean}[];
  credentials: {id: string; service: string; name: string; pictureUrl: string; login: boolean}[];
}
export type AccountOperation = 'samlStart' | 'samlFinish' | 'samlCancel' | 'oauthStart' | 'oauthFinish' | 'oauthCancel' | 'state' | 'primary' | 'sendEmail' | 'verifyEmail' | 'unlink' | 'allowLogin';
export interface AccountState { value: AccountSettings | null; pending: boolean; error: string; notice: string }
export const emptyAccount = (): AccountState => ({value:null, pending:false, error:'', notice:''});

export class AccountService {
  private state = emptyAccount();
  private generation = 0;
  constructor(private connection: ShellConnection, private changed: (state: AccountState) => void) {}
  private update(patch: Partial<AccountState>) { this.state = {...this.state, ...patch}; this.changed(this.state); }
  reset() { ++this.generation; this.state = emptyAccount(); this.changed(this.state); }
  async logoutOtherSessions(): Promise<void> {
    const request = this.connection.account.logoutOtherSessions();
    const response = await this.connection.run(request.promise(), 'Log out all other sessions');
    unwrap(response.result);
  }
  async listUsers(search: string, after: string, options: DirectoryOptions, signal: AbortSignal) {
    const request = this.connection.account.listUsers(p => { p.search = search; p.after = after; Object.assign(p._initOptions(),options); });
    const result = unwrap((await this.connection.run(request.promise(), 'List users', {signal:AbortSignal.any([signal,this.connection.signal])})).result);
    return {users:[...result.users].map(userRow), next:result.next, counts:{admins:result.admins,members:result.members,visitors:result.visitors}};
  }
  async readUser(id: string, signal: AbortSignal) {
    const request = this.connection.account.readUser(p => { p.id = id; });
    return userRow(unwrap((await this.connection.run(request.promise(), 'Read user', {signal:AbortSignal.any([signal,this.connection.signal])})).result));
  }
  async changeUserState(user:UserRow, change:AccountStateChange) {
    const request=this.connection.account.changeUserState(p=>{
      p.id=user.id; p.expected=user.deletionPending ? AccountStateChange.SCHEDULE_DELETION : user.suspended ? AccountStateChange.SUSPEND : AccountStateChange.ACTIVATE; p.change=change;
    });
    return userRow(unwrap((await this.connection.run(request.promise(),'Change account state')).result));
  }
  async setUserAccess(user: UserRow, access: DirectAccess) {
    const request = this.connection.account.setUserAccess(p => { p.id = user.id; p.expected = user.access; p.access = access; });
    return userRow(unwrap((await this.connection.run(request.promise(), 'Update user access')).result));
  }
  async createInvitation() {
    const response = await this.connection.run(this.connection.account.createInvitation().promise(), 'Create invitation', {signal:this.connection.signal});
    return new URL(unwrap(response.result).url, location.origin).href;
  }
  async emailInvitation(recipient: string, subject: string, message: string) {
    const request = this.connection.account.emailInvitation(p => { p.recipient = recipient; p.subject = subject; p.message = message; });
    unwrap((await this.connection.run(request.promise(), 'Send invitation', {signal:this.connection.signal, timeoutMs:null})).result);
  }
  async acceptInvitation(key: string) {
    const response = await this.connection.run(this.connection.account.acceptInvitation(p => { p.key = key; }).promise(), 'Accept invitation', {signal:this.connection.signal});
    unwrap(response.result);
  }
  async call(operation: AccountOperation = 'state', input: Record<string, string | boolean> = {}, signal?:AbortSignal) {
    if (this.state.pending) return false;
    const generation = this.generation;
    this.update({pending:true, error:'', notice:''});
    try {
      const account=this.connection.account;
      const email=String(input.email || '');
      if (operation.startsWith('oauth') && input.provider !== 'github' && input.provider !== 'google' && input.provider !== 'oidc') throw new Error('Unsupported OAuth provider.');
      const provider = input.provider === 'oidc' ? OAuthProvider.OIDC : input.provider === 'google' ? OAuthProvider.GOOGLE : OAuthProvider.GITHUB;
      const request = operation === 'state' ? account.read()
        : operation === 'primary' ? account.setPrimaryEmail(p=>{p.email=email;})
        : operation === 'sendEmail' ? account.sendEmail(p=>{p.email=email;p.allowLogin=!!input.allowLogin;})
        : operation === 'verifyEmail' ? account.verifyEmail(p=>{p.email=email;p.code=String(input.code || '');p.allowLogin=!!input.allowLogin;})
        : operation === 'unlink' ? account.unlink(p=>{p.credentialId=String(input.id || '');})
        : operation === 'allowLogin' ? account.setLoginAllowed(p=>{p.credentialId=String(input.id || '');p.allowed=!!input.allowLogin;})
        : operation === 'samlStart' ? account.startSaml()
        : operation === 'samlFinish' ? account.finishSaml(p=>{p.request=String(input.request || '');})
        : operation === 'samlCancel' ? account.cancelSaml(p=>{p.request=String(input.request || '');})
        : operation === 'oauthStart' ? account.startOAuth(p=>{p.provider=provider;})
        : operation === 'oauthFinish' ? account.finishOAuth(p=>{p.provider=provider;p.request=String(input.request || '');})
        : account.cancelOAuth(p=>{p.provider=provider;p.request=String(input.request || '');});
      const result = await this.connection.run(request.promise(), 'Account settings', {signal: signal ? AbortSignal.any([this.connection.signal,signal]) : this.connection.signal});
      if (generation !== this.generation) return false;
      const data = unwrap(result.result);
      const value: AccountSettings = {canInvite:data.canInvite,emailEnabled:data.emailEnabled,githubEnabled:data.githubEnabled,googleEnabled:data.googleEnabled,oidcEnabled:data.oidcEnabled,samlEnabled:data.samlEnabled,
        emails:[...data.emails].map(item=>({email:item.email,verified:item.verified,primary:item.primary})),
        credentials:[...data.credentials].map(item=>({id:item.id,service:item.service,name:item.name,pictureUrl:item.pictureUrl,login:item.login})),
        authorization:data._hasAuthorization() ? {request:data.authorization.request,url:data.authorization.url,pending:data.authorization.pending} : undefined};
      this.update({value, notice: operation === 'sendEmail' ? 'Verification code sent. Check your email.' : operation === 'state' || value.authorization || operation === 'oauthCancel' || operation === 'samlCancel' ? '' : 'Account settings updated.'});
      return value;
    } catch (error) {
      if (generation === this.generation) this.update({error:applicationErrorMessage(error, operation === 'state' ? 'Could not load account settings. Please try again.' : 'Could not confirm the change. Check your account settings before trying again.')});
      return false;
    } finally { if (generation === this.generation) this.update({pending:false}); }
  }
}
