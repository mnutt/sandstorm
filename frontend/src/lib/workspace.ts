import { GrainDisposition } from '../generated/shell';
import { grainDisposition } from './grain-management';
import { readTabs, saveTabs } from './workspace-storage';
import type { PowerboxActions } from './powerbox-native';
import type { SharingActions } from './sharing';
import { GrainService } from './grains';
import type { ShellConnection } from './connection';
import type { ActiveGrain, Grain, ShellState } from './model';

interface Tab { service: GrainService; grain: ActiveGrain | null; opening: boolean; background: boolean }
// Mounted tabs own their session services. Selecting a route never transfers
// authority between tabs; app RPC callbacks always address their original tab.
export class GrainWorkspace {
  private tabs = new Map<string, Tab>();
  private dispositionChecks = new Map<string, symbol>();
  private failedOpen?: { id: string; error: string; trash?: ShellState['grainTrash']; recheck?: boolean };
  private selected: string | null = null;
  private account: string | null = null;
  private saved = new Map<string,string>();
  private restorePending = false;
  private generation = 0;
  selectAccount(account:string | null) {
    if (account === this.account) return;
    this.account = account;
    this.saved = new Map(account ? readTabs(account,'grains').map(tab=>[tab.id,tab.path]) : []);
    this.restorePending = !!account;
    this.reset();
  }
  async restore(menu:Grain[], current?:string) {
    if (!this.restorePending) return;
    this.restorePending = false;
    const generation = this.generation;
    for (const id of [...this.saved.keys()]) {
      if (generation !== this.generation) return;
      const path = this.saved.get(id);
      if (id !== current && path && !this.tabs.has(id)) await this.open(id,path,menu,true);
    }
  }
  private persist() {
    if (this.account) saveTabs(this.account,'grains',[...this.saved].map(([id,path])=>({id,path})));
  }
  constructor(private connection: ShellConnection, private changed: (patch: Partial<ShellState>) => void) {}
  private publish() {
    const tab = this.selected ? this.tabs.get(this.selected) : undefined;
    const failure = this.failedOpen;
    this.changed({ activeGrain: tab?.grain ?? null, grainTrash:failure?.trash,
      openingGrain: !!tab?.opening || (!!failure && !failure.trash),
      retryTabs: [...this.saved].filter(([id]) => !this.tabs.has(id)).map(([grainId,path]) => ({grainId,path})),
      openGrains: [...this.saved.keys()].flatMap(id => { const grain=this.tabs.get(id)?.grain; return grain ? [grain] : []; }) });
  }
  select(id: string | null) {
    if (this.selected !== id) {
      this.failedOpen = undefined;
      this.changed({grainError:''});
    }
    this.selected = id;
    // An unfinished open is canceled on navigation; established tabs stay live.
    for (const [key, tab] of this.tabs) if (key !== id && tab.opening && !tab.grain && !tab.background) {
      this.tabs.delete(key);
      tab.service.close();
    }
    this.publish();
  }
  reset(suspend = false) {
    ++this.generation;
    if (!suspend) this.failedOpen = undefined;
    else if (this.failedOpen) this.failedOpen.recheck = true;
    this.dispositionChecks.clear();
    for (const [id, tab] of [...this.tabs]) {
      // Remove first to suppress callbacks from discarded capabilities.
      this.tabs.delete(id);
      const retained = tab.service.reset({suspend});
      if (retained) {
        tab.grain = retained;
        tab.opening = false;
        this.tabs.set(id, tab);
      }
    }
    this.publish();
  }
  resume(menu: Grain[]) {
    // Reconnect refreshes the explanation without replaying the open.
    if (this.failedOpen?.recheck) {
      this.failedOpen.recheck = false;
      void this.checkDisposition(this.failedOpen.id);
    }
    for (const [id, tab] of this.tabs) {
      if (tab.grain?.suspended && !tab.opening) void tab.service.open(id, tab.grain.path, menu);
    }
  }
  close(id = this.selected) {
    const tab = id ? this.tabs.get(id) : undefined;
    if (this.failedOpen?.id === id) this.failedOpen = undefined;
    if (id) { this.tabs.delete(id); this.saved.delete(id); this.dispositionChecks.delete(id); this.persist(); }
    tab?.service.close();
    this.publish();
  }
  async open(id: string, path: string, menu: Grain[], background = false) {
    if (!background) { this.selected = id; this.failedOpen = undefined; }
    const existing = this.tabs.get(id);
    if (existing) {
      if (!background) existing.service.navigate(path);
      this.publish();
      return;
    }
    this.dispositionChecks.delete(id);
    let openError = '';
    const tab: Tab = { grain: null, opening: true, background, service: undefined! };
    tab.service = new GrainService(this.connection, patch => {
      if (this.tabs.get(id) !== tab) return;
      if ('activeGrain' in patch) tab.grain = patch.activeGrain ?? null;
      if ('openingGrain' in patch) tab.opening = !!patch.openingGrain;
      if (patch.grainError !== undefined) {
        if (!tab.grain && patch.grainError) openError = patch.grainError;
        else if (this.selected === id) this.changed({grainError:patch.grainError});
      }
      if (tab.grain && this.saved.get(id) !== tab.grain.path) { this.saved.set(id,tab.grain.path); this.persist(); }
      if (!tab.grain && !tab.opening) {
        this.tabs.delete(id);
        if (this.selected === id) this.failedOpen = {id, error:openError};
        if (this.selected === id || this.saved.has(id)) void this.checkDisposition(id);
      }
      this.publish();
    });
    this.tabs.set(id, tab);
    await tab.service.open(id, path, menu);
    if (!tab.grain && this.tabs.get(id) === tab) this.tabs.delete(id);
  }
  private async checkDisposition(id: string) {
    const check = Symbol();
    this.dispositionChecks.set(id, check);
    let state;
    try { state = await grainDisposition(this.connection, id); }
    catch { /* Keep the original error and saved path if the status is unknown. */ }
    if (this.dispositionChecks.get(id) !== check) return;
    this.dispositionChecks.delete(id);
    const failure = this.failedOpen;
    if (failure?.id === id) {
      if (state === GrainDisposition.TRASHED) failure.trash = 'personal';
      else if (state === GrainDisposition.OWNER_TRASHED) failure.trash = 'owner';
      else if (state !== undefined || !failure.trash) {
        this.failedOpen = undefined;
        // A restore in another tab can make the original error obsolete.
        this.changed({grainError:failure.trash && state === GrainDisposition.ACTIVE ? '' : failure.error});
      }
    }
    if (state !== undefined && state !== GrainDisposition.ACTIVE && this.saved.delete(id)) this.persist();
    this.publish();
  }
  applyMenu(menu: Grain[]) { for (const tab of this.tabs.values()) tab.service.applyMenu(menu); }
  pathChanged(id: string, path: string) {
    const tab = this.tabs.get(id);
    tab?.service.pathChanged(path);
  }
  frameReloaded(id: string) { this.tabs.get(id)?.service.frameReloaded(); }
  viewOffers(id: string) { return this.tabs.get(id)?.service.viewOffers; }
  rename(id: string, title: string) { return this.service(id).rename(title); }
  powerbox(id: string): PowerboxActions {
    const service = this.service(id);
    return { call: (request, operation) => service.powerbox(request, operation) };
  }
  sharing(id: string): SharingActions {
    const service = this.service(id);
    return { load: () => service.sharingState(), create: (label, role) => service.createShare(label, role),
      edit: (key, label, role) => service.editShare(key, label, role), revoke: key => service.revokeShare(key) };
  }
  renderTemplate(id: string, input: unknown, lifetime?: AbortSignal) { return this.service(id).renderTemplate(input, lifetime); }
  private service(id: string) {
    const tab = this.tabs.get(id);
    if (!tab) throw new Error('Grain session closed.');
    return tab.service;
  }
}
