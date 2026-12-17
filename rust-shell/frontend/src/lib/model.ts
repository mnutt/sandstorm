import { emptyAccount, type AccountState } from './account';
import { emptyProfile, type ProfileState } from './profile';
import type { CreationState } from './apps';

export interface Notification {
  nativePath: string;
  nativeAction: string;
  id: string;
  title: string;
  body: string;
  href: string;
  unread: boolean;
  ongoing: boolean;
  timestamp: string;
  senderName: string;
  senderPictureUrl: string;
}
export interface Grain {
  unread: boolean;
  appId: string;
  key: string;
  title: string;
  ownerTitle: string;
  iconSrc: string;
  href: string;
  owned: boolean;
  sizeBytes?: bigint;
  lastUsed: string;
  appTitle: string;
}
export interface AppAction {
  nounPhrase: string;
  development: boolean;
  grainCount: number;
  shortDescription: string;
  version: string;
  appId: string;
  iconSrc: string;
  lastUsed: string;
  key: string;
  title: string;
  appTitle: string;
}
export interface ActiveGrain {
  backupWarning: string;
  owned: boolean;
  ready: boolean;
  frameRevision?: number;
  suspended?: boolean;
  path: string;
  grainId: string;
  origin: string;
  url: string;
  title: string;
  ownerTitle: string;
  iconSrc: string;
  pinIconSrc?: string;
  mainHref: string;
}
export type ConnectionStatus = 'waiting' | 'connecting' | 'ready' | 'reconnecting' | 'stopped' | 'signed-out';
export interface ShellState {
  updateAvailable: boolean;
  activeGrain: ActiveGrain | null;
  openGrains: ActiveGrain[];
  retryTabs: {grainId:string; path:string}[];
  openingGrain: boolean;
  rpcReady: boolean;
  grains: Grain[];
  grainsLimited: boolean;
  hasUnread: boolean;
  status: ConnectionStatus;
  entries: Notification[];
  appsVersion: string;
  revision: number;
  connectionError: string;
  notificationError: string;
  grainError: string;
  grainTrash?: 'personal' | 'owner';
  pending: boolean;
  isAdmin: boolean;
  hasMainShell: boolean;
  fixture: boolean;
  account: string | null;
  accountKey: string | null;
  deletionScheduled: boolean;
  accountPictureUrl: string;
  total: number;
  creation: CreationState;
  profile: ProfileState;
  accountSettings: AccountState;
}
export function initialShellState(): ShellState {
  return {
    updateAvailable: false, accountSettings: emptyAccount(), profile: emptyProfile(), hasUnread:false, status: 'connecting', entries: [], grains: [], grainsLimited: false,
    activeGrain: null, openGrains: [], retryTabs: [], openingGrain: false, rpcReady: false, revision: 0, appsVersion: '',
    connectionError: '', notificationError: '', grainError: '', pending: false,
    isAdmin: false, hasMainShell: false, fixture: true, accountPictureUrl: '', account: null, accountKey:null, deletionScheduled:false, total: 0, creation: { status: 'idle' },
  };
}
