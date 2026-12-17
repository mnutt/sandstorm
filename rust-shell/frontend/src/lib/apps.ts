import type { ShellConnection } from './connection';
import { FailureCode, type AppActionHandle$Client } from '../generated/shell';
import type { AppAction } from './model';
import { ApplicationError, unwrap, applicationErrorMessage } from './results';

// Older manifests describe the action ("New Etherpad Pad") without a noun phrase.
function legacyAppTitle(title: string): string {
  const name = title.trim().replace(/^New /, '').trim();
  if (name.startsWith('Hacker CMS')) return 'Hacker CMS';
  return name.split(' ')[0] || 'Installed app';
}

export function defaultGrainTitle({appTitle, title, nounPhrase}: AppAction): string {
  const app = appTitle.trim();
  let noun = nounPhrase.trim();
  if (!noun) {
    noun = title.trim();
    if (noun.startsWith('New ')) {
      noun = noun.slice(4).trim();
      if (noun === app || noun.startsWith(app + ' ')) noun = noun.slice(app.length).trim();
      noun = noun.toLowerCase();
    }
  }
  return ['Untitled', app, noun || 'grain'].filter(Boolean).join(' ');
}

export type CreationState =
  | { status: 'idle' }
  | { status: 'pending' }
  | { status: 'unknown'; error: string }
  | { status: 'rejected'; error: string; quotaExceeded?: boolean }
  | { status: 'created'; grainId: string };

// Route components do not own mutation outcomes. Keep them scoped to account
// identity (not display name), including when the user visits another route.
export class AppService {
  private account: string | null = null;
  private accountVersion = 0;
  private attempts = new Map<string, symbol>();
  private outcomes = new Map<string, CreationState>();
  constructor(private connection: ShellConnection, private changed: (state: CreationState) => void) {}
  selectAccount(key: string | null) {
    if (key !== this.account) ++this.accountVersion;
    this.account = key;
    this.changed(this.state);
  }
  get state(): CreationState {
    return this.account ? this.outcomes.get(this.account) ?? { status: 'idle' } : { status: 'idle' };
  }
  private set(key: string, state: CreationState) {
    this.outcomes.set(key, state);
    if (this.account === key) this.changed(state);
  }
  interrupt() {
    if (this.account && this.state.status === 'pending') {
      this.set(this.account, { status: 'unknown', error: 'Connection changed before creation was confirmed.' });
    }
  }
  opened(grainId: string) {
    const state = this.state;
    if (state.status === 'created' && state.grainId === grainId) this.acknowledge();
  }
  acknowledge() {
    if (!this.account || this.state.status === 'pending') return;
    this.outcomes.delete(this.account);
    this.attempts.delete(this.account);
    this.changed({ status: 'idle' });
  }
  async list(page = 0, appId = '', catalogSearch?: string) {
    try {
      const response = await this.connection.run(this.connection.shell.listApps(params => { params.page=page; params.appId=appId; params.catalog=catalogSearch !== undefined; params.search=catalogSearch ?? ''; }).promise(), 'Load apps');
      const result = unwrap(response.result);
      const decode = (items: typeof result.actions): AppAction[] => [...items].map(action => ({development:action.development,grainCount:action.grainCount,key:action.key,title:action.title,nounPhrase:action.nounPhrase,appTitle:action.appTitle || legacyAppTitle(action.title),shortDescription:action.shortDescription,version:action.version,appId:action.appId,iconSrc:action.iconSrc,lastUsed:action.lastUsed}));
      return {actions:decode(result.actions), limited:result.limited, total:result.total, mostUsed:catalogSearch === undefined ? [] : decode(result.mostUsed)};
    } catch (error) {
      throw new Error(applicationErrorMessage(error, 'Could not load installed apps. Please try again.'));
    }
  }

  async create(actionId: string, title: string): Promise<string> {
    const account = this.account;
    if (!account) throw new Error('Connect to Sandstorm first.');
    if (this.state.status !== 'idle') throw new Error('Review the previous creation before starting another.');
    const version = this.accountVersion;
    const attempt = Symbol();
    this.attempts.set(account, attempt);
    this.set(account, { status: 'pending' });
    let action: AppActionHandle$Client | undefined;
    try {
      action = this.connection.shell.action(params => { params.key = actionId; }).getAction();
      const response = await this.connection.run(action.create(params => {
        params.title = title;
      }).promise(), 'Create grain');
      const result = unwrap(response.result);
      if (this.attempts.get(account) !== attempt) throw new Error('Creation was already acknowledged.');
      this.set(account, { status: 'created', grainId: result.grainId });
      if (this.account !== account || version !== this.accountVersion) throw new Error('Account changed.');
      return result.grainId;
    } catch (error) {
      if (this.attempts.get(account) === attempt && this.outcomes.get(account)?.status !== 'created') {
        if (error instanceof ApplicationError) {
          const rejected: CreationState = {status:'rejected', error:error.message};
          if (error.code === FailureCode.QUOTA_EXCEEDED) rejected.quotaExceeded = true;
          this.set(account, rejected);
        } else {
          this.set(account, {status:'unknown', error:'Could not confirm grain creation. The request was not retried.'});
        }
      }
      throw error;
    } finally { action?.client.close(); }
  }
}
