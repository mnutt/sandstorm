import { checkResume, frameUrl, resumeLease } from './frame-url';
import type { ShareGrant } from './sharing';
import { sharingState, writeRole } from './sharing-client';
import { ApplicationError, unwrap, applicationErrorMessage } from './results';
import { writeTokenOptions } from './template-options';
import { PowerboxRequests } from './powerbox-client';
import type { PowerboxActions, PowerboxState } from './powerbox-native';
import type { SharingState } from './sharing';
import type { GrainSession$Client, Sharing$Client, ViewReference$Client } from '../generated/shell';
import type { ShellConnection } from './connection';
import type { ActiveGrain, Grain } from './model';
import { ViewOffers } from './view-offers';
import { TemplateOffers } from './template';
import { pipelined } from './transport';
import { runOperation } from './operations';

interface GrainState { activeGrain: ActiveGrain | null; openingGrain: boolean; grainError: string }
export class GrainService {
  private requests: PowerboxRequests;
  viewOffers?: ViewOffers;
  private session?: GrainSession$Client;
  private sharing?: Sharing$Client;
  private active: ActiveGrain | null = null;
  private resumeKey = '';
  private resumeGeneration = 0;
  private opening?: {id:string; path:string; row?:Grain};
  private initialDocument = true;
  private renaming = false;
  private generation = 0;
  private cleanup: Promise<void> = Promise.resolve();
  private offers = new TemplateOffers();
  constructor(private connection: ShellConnection, private changed: (state: Partial<GrainState>) => void) {this.requests=new PowerboxRequests(connection);}
  reset({ release = true, error, suspend = false }: {release?: boolean; error?: string; suspend?: boolean} = {}) {
    ++this.generation;
    this.viewOffers?.close();
    this.viewOffers = undefined;
    this.requests.reset();
    this.offers.clear();
    try { this.sharing?.client.close(); } catch { /* already disconnected */ }
    this.sharing = undefined;
    try { if (release && !(suspend && this.resumeKey)) this.session?.client.close(); } catch { /* already disconnected */ }
    this.session = undefined;
    this.active = suspend && this.resumeKey && this.active ? {...this.active, suspended:true} : null;
    if (!this.active) { this.resumeKey = ''; this.resumeGeneration = 0; }
    this.opening = undefined;
    this.cleanup = Promise.resolve();
    this.changed({ activeGrain: this.active, openingGrain: false,
      ...(error ? {grainError:error} : this.renaming ? { grainError: 'Could not confirm rename. Check the current title before trying again.' } : {}),
    });
    this.renaming = false;
    return this.active;
  }
  private release(session: GrainSession$Client, current = true): Promise<void> {
    const promise = Promise.resolve().then(() => session.close().promise());
    const closed = current ? this.connection.run(promise, 'Close grain') : runOperation(promise, 'Close grain');
    return closed.then(() => {}, () => {}).finally(() => {
      try { session.client.close(); } catch { /* transport already closed */ }
    });
  }
  close() {
    const session = this.session;
    const cleanup = this.cleanup;
    this.reset({release:false});
    this.cleanup = cleanup;
    // Navigating away is local and immediate. A subsequent open waits only for
    // bounded cleanup. Late open results are released by the generation check.
    if (session) this.cleanup = this.release(session);
  }
  async open(grainId: string, path: string, menu: Grain[]) {
    const previous = this.active;
    if (this.opening || (previous && !previous.suspended)) return;
    const generation = ++this.generation;
    if (!previous) this.initialDocument = true;
    const pending = this.opening = {id:grainId, path, row:menu.find(grain => grain.key === grainId)};
    this.changed({ openingGrain: true, grainError: '' });
    let reference: ViewReference$Client | undefined;
    try {
      await this.cleanup;
      if (generation !== this.generation) return;
      reference = pipelined(this.connection.shell.grainView(params => { params.grainId = grainId; }).getView());
      const response = await this.connection.run(reference.open(params => {
        const resume = params._initResume();
        if (previous) {
          resume.lease = resumeLease(previous.url);
          resume.key = this.resumeKey;
          resume.generation = ++this.resumeGeneration;
        }
      }).promise(), 'Open grain', { onLateResult: response => {
        if (response.result._isValue) return this.release(response.result.value.session, false);
      } });
      const result = unwrap(response.result);
      if (generation !== this.generation) { void this.release(result.session, false); return; }
      let url: URL;
      try {
        url = frameUrl(result.view.url, result.view.origin);
        if (previous) checkResume(previous.url, url, result.resumeKey);
      } catch (error) {
        void this.release(result.session);
        throw error;
      }
      url.searchParams.set('path', pending.path);
      const known = pending.row;
      this.resumeKey = result.resumeKey;
      const session = this.session = result.session;
      this.viewOffers = new ViewOffers(session);
      this.active = {
        ready: !!previous, frameRevision: previous?.frameRevision,
        owned: result.view.owned,
        backupWarning: result.view.backupWarning,
        iconSrc: result.view.iconSrc || known?.iconSrc || '',
        pinIconSrc: result.view.pinIconSrc,
        grainId, path:pending.path, origin: result.view.origin, url: this.active?.url ?? url.href,
        title: result.view.title || known?.title || 'Grain',
        ownerTitle: result.view.ownerTitle || known?.ownerTitle || '',
        mainHref: result.view.mainHref || known?.href || location.origin + '/main-shell',
      };
      this.changed({ activeGrain: this.active });
      if (!previous) void session.whenReady().promise().then(response => {
        unwrap(response.result);
        if (generation !== this.generation || !this.active || !this.initialDocument) return;
        this.active = {...this.active, ready: true};
        this.changed({activeGrain:this.active});
      }).catch(error => {
        if (!(error instanceof ApplicationError) || generation !== this.generation || !this.active || !this.initialDocument) return;
        this.reset({release:false, error:error.message});
        void this.release(session);
      });

      const ended = () => {
        if (generation !== this.generation) return;
        this.reset({error:'This grain session ended. Reopen the grain to continue.'});
      };
      void session.whenClosed().promise().then(ended, ended);
    } catch (error) {
      if (generation === this.generation) {
        const message = applicationErrorMessage(error, 'Unable to open grain. Please try opening it again.');
        if (previous) this.reset({release:false, error:message});
        else this.changed({ grainError: message });
      }
    } finally {
      reference?.client.close();
      if (generation === this.generation) {
        this.opening = undefined;
        this.changed({ openingGrain: false });
      }
    }
  }
  frameReloaded() { this.initialDocument = false; }
  navigate(path: string) {
    if (this.opening) this.opening.path = path;
    if (!this.active || this.active.path === path) return;
    this.frameReloaded();
    const url = new URL(this.active.url);
    url.searchParams.set('path', path);
    this.active = {...this.active, path, url:url.href, ready:false, frameRevision:(this.active.frameRevision ?? 0) + 1};
    this.changed({activeGrain:this.active});
  }
  pathChanged(path: string) {
    if (this.opening) this.opening.path = path;
    if (this.active) { this.active = { ...this.active, path }; this.changed({activeGrain:this.active}); }
  }
  applyMenu(grains: Grain[]) {
    const pending = this.opening;
    if (pending) pending.row = grains.find(row => row.key === pending.id);
    const active = this.active;
    const updated = active && grains.find(grain => grain.key === active.grainId);
    if (active && updated && (active.title !== updated.title || active.ownerTitle !== updated.ownerTitle || active.iconSrc !== updated.iconSrc)) {
      this.active = { ...active, title: updated.title, ownerTitle: updated.ownerTitle, iconSrc: updated.iconSrc };
      this.changed({ activeGrain: this.active });
    }
  }
  async rename(title: string) {
    const generation = this.generation;
    const session = this.session;
    if (!session || !this.active) throw new Error('No active grain.');
    if (this.renaming) throw new Error('A rename is already pending.');
    this.renaming = true;
    try {
      const response = await this.connection.run(session.rename(params => { params.title = title; }).promise(), 'Rename grain');
      const result = unwrap(response.result);
      if (generation !== this.generation || !this.active) throw new Error('Grain session changed.');
      this.active = { ...this.active, title: result.title, ownerTitle: result.ownerTitle || this.active.ownerTitle };
      this.changed({ activeGrain: this.active, grainError: '' });
    } catch (error) {
      const message = applicationErrorMessage(error, 'Could not confirm rename. Check the current title before trying again.');
      if (generation === this.generation) this.changed({ grainError: message });
      throw new Error(message);
    } finally { if (generation === this.generation) this.renaming = false; }
  }
  async powerbox(request: string, operation: Parameters<PowerboxActions['call']>[1], input: Record<string, unknown> = {}): Promise<PowerboxState> {
    const session = this.session;
    const generation = this.generation;
    if (!session) throw new Error('No active grain.');
    const result = await this.requests.call(session,request,operation,input);
    if (generation !== this.generation) throw new Error('Grain session changed.');
    return result;
  }

  private sharingClient() {
    if (!this.session) throw new Error('No active grain.');
    return this.sharing ??= this.session.sharing().getSharing();
  }
  async sharingState(): Promise<SharingState> {
    const generation = this.generation;
    const result = await this.connection.run(this.sharingClient().read().promise(), 'Load sharing');
    if (generation !== this.generation) throw new Error('Grain session changed.');
    return sharingState(unwrap(result.result));
  }
  async createShare(label: string, role: string): Promise<string> {
    const generation = this.generation;
    const result = await this.connection.run(this.sharingClient().create(params => {
      params.label = label; writeRole(role, params._initRole());
    }).promise(), 'Create sharing link');
    if (generation !== this.generation) throw new Error('Grain session changed. Check sharing links before trying again.');
    return unwrap(result.result).token;
  }
  async editShare(original: ShareGrant, label?: string, role?: string): Promise<void> {
    const generation = this.generation;
    const result = await this.connection.run(this.sharingClient().edit(params => {
      params.id = original.id;
      if (label !== undefined) {
        const edit = params._initLabel();
        edit.expected = original.label;
        edit.value = label;
      }
      if (role !== undefined) {
        const edit = params._initRole();
        edit.expectedVersion = original.roleVersion;
        writeRole(role, edit._initValue());
      }
    }).promise(), 'Edit sharing');
    if (generation !== this.generation) throw new Error('Grain session changed.');
    unwrap(result.result);
  }
  async revokeShare(id: string): Promise<void> {
    const generation = this.generation;
    const result = await this.connection.run(this.sharingClient().revoke(params => {params.id = id;}).promise(), 'Revoke sharing');
    if (generation !== this.generation) throw new Error('Grain session changed.');
    unwrap(result.result);
  }
  async renderTemplate(input: unknown, lifetime?: AbortSignal) {
    const session = this.session;
    const active = this.active;
    if (!session || !active) throw new Error('No active grain.');
    return this.offers.render(input, active.title, async options => {
      try {
        const response = await this.connection.run(session.renderTemplate(params => {
          writeTokenOptions(params._initOptions(), options);
        }).promise(), 'Render template');
        const result = unwrap(response.result);
        return { token: result.token, host: result.host };
      } catch (error) {
        throw new Error(applicationErrorMessage(error, 'Could not confirm API token creation. Please try again.'));
      }
    }, lifetime);
  }
}
