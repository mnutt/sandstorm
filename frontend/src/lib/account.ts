import type { SignInProviderName } from './oauth';
import { AccountStateChange, OAuthProvider, type AccountState as WireAccount, type DirectAccess, type ManagedUser, type UserDirectory_Sort } from '../generated/shell';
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
  canDeleteOwnAccount?: boolean;
  emailEnabled: boolean;
  ldapEnabled?: boolean;
  githubEnabled?: boolean;
  googleEnabled?: boolean;
  oidcEnabled?: boolean;
  samlEnabled?: boolean;
  emails: {email: string; verified: boolean; primary: boolean}[];
  credentials: {id: string; service: string; name: string; pictureUrl: string; login: boolean}[];
}
function accountSettings(data: WireAccount): AccountSettings {
  return {
    canDeleteOwnAccount:data.canDeleteOwnAccount,
    canInvite:data.canInvite, emailEnabled:data.emailEnabled, ldapEnabled:data.ldapEnabled,
    githubEnabled:data.githubEnabled, googleEnabled:data.googleEnabled,
    oidcEnabled:data.oidcEnabled, samlEnabled:data.samlEnabled,
    emails:[...data.emails].map(item=>({email:item.email,verified:item.verified,primary:item.primary})),
    credentials:[...data.credentials].map(item=>({id:item.id,service:item.service,name:item.name,pictureUrl:item.pictureUrl,login:item.login})),
  };
}

function oauthProvider(provider: Exclude<SignInProviderName,'saml'>) {
  return {github:OAuthProvider.GITHUB, google:OAuthProvider.GOOGLE, oidc:OAuthProvider.OIDC}[provider];
}

export type AccountOperation = 'linkLdap' | 'state' | 'primary' | 'sendEmail' | 'verifyEmail' | 'unlink' | 'allowLogin';
export interface AccountState { value: AccountSettings | null; pending: boolean; error: string; notice: string }
export const emptyAccount = (): AccountState => ({value:null, pending:false, error:'', notice:''});

export class AccountService {
  private state = emptyAccount();
  private generation = 0;
  private editRevision = 0;
  private linkRevision = 0;
  constructor(private connection: ShellConnection, private changed: (state: AccountState) => void) {}
  private update(patch: Partial<AccountState>) { this.state = {...this.state, ...patch}; this.changed(this.state); }
  reset() { ++this.generation; this.state = emptyAccount(); this.changed(this.state); }
  async deleteOwnAccount(feedback: string): Promise<void> {
    const request = this.connection.account.deleteOwnAccount(p => { p.feedback = feedback; });
    unwrap((await this.connection.run(request.promise(), 'Schedule account deletion')).result);
  }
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
  async beginLink(provider: SignInProviderName) {
    const account = this.connection.account;
    const rpc = provider === 'saml' ? account.startSaml() : account.startOAuth(p => { p.provider = oauthProvider(provider); });
    // The popup owns the start deadline and cancels late successful starts.
    const response = await rpc.promise();
    const {authorization} = unwrap(response.result);
    return {request:authorization.request, url:authorization.url};
  }
  async cancelLink(provider: SignInProviderName, request: string, signal: AbortSignal) {
    const account = this.connection.account;
    const rpc = provider === 'saml' ? account.cancelSaml(p => { p.request = request; })
      : account.cancelOAuth(p => { p.provider = oauthProvider(provider); p.request = request; });
    unwrap((await this.connection.run(rpc.promise(), 'Cancel authorization', {signal})).result);
  }
  async pollLink(provider: SignInProviderName, request: string, signal: AbortSignal) {
    const generation = this.generation;
    const editRevision = this.editRevision;
    const account = this.connection.account;
    const rpc = provider === 'saml' ? account.pollSaml(p => { p.request = request; })
      : account.pollOAuth(p => { p.provider = oauthProvider(provider); p.request = request; });
    const response = await this.connection.run(rpc.promise(), 'Check authorization', {signal:AbortSignal.any([signal,this.connection.signal])});
    const progress = unwrap(response.result);
    if (progress._isPending) return null;
    if (!progress._isCompleted) throw new Error('Unexpected authorization response.');
    if (generation === this.generation) {
      ++this.linkRevision;
      if (this.state.pending || editRevision === this.editRevision) {
        this.update({value:accountSettings(progress.completed)});
      } else {
        await this.call();
      }
    }
    return true;
  }
  async call(operation: AccountOperation = 'state', input: Record<string, string | boolean> = {}, signal?:AbortSignal) {
    if (this.state.pending) return false;
    const generation = this.generation;
    const linkRevision = this.linkRevision;
    ++this.editRevision;
    this.update({pending:true, error:'', notice:''});
    try {
      const account=this.connection.account;
      const email=String(input.email || '');
      const request = operation === 'state' ? account.read()
        : operation === 'primary' ? account.setPrimaryEmail(p=>{p.email=email;})
        : operation === 'sendEmail' ? account.sendEmail(p=>{p.email=email;p.allowLogin=!!input.allowLogin;})
        : operation === 'verifyEmail' ? account.verifyEmail(p=>{p.email=email;p.code=String(input.code || '');p.allowLogin=!!input.allowLogin;})
        : operation === 'unlink' ? account.unlink(p=>{p.credentialId=String(input.id || '');})
        : operation === 'linkLdap' ? account.linkLdap(p=>{p.username=String(input.username);p.password=String(input.password);})
        : account.setLoginAllowed(p=>{p.credentialId=String(input.id || '');p.allowed=!!input.allowLogin;});
      const result = await this.connection.run(request.promise(), 'Account settings', {signal: signal ? AbortSignal.any([this.connection.signal,signal]) : this.connection.signal});
      if (generation !== this.generation) return false;
      const data = unwrap(result.result);
      let value = accountSettings(data);
      if (linkRevision !== this.linkRevision) {
        const current = await this.connection.run(account.read().promise(), 'Refresh linked credentials');
        if (generation !== this.generation) return false;
        value = accountSettings(unwrap(current.result));
      }
      this.update({value, notice: operation === 'sendEmail' ? 'Verification code sent. Check your email.' : operation === 'state' ? '' : 'Account settings updated.'});
      return value;
    } catch (error) {
      if (generation === this.generation) this.update({error:applicationErrorMessage(error, operation === 'state' ? 'Could not load account settings. Please try again.' : 'Could not confirm the change. Check your account settings before trying again.')});
      return false;
    } finally {
      if (generation === this.generation) { ++this.editRevision; this.update({pending:false}); }
    }
  }
}
