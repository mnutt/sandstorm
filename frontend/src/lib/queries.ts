import { observeSubscription } from './observation';
import { ListCache } from './list-delta';
import {
  GrainObserver, NotificationObserver, GrainSort, GrainOwnership,
} from '../generated/shell';
import type { ShellConnection } from './connection';
import { unwrap, applicationErrorMessage } from './results';
import type { Grain, Notification } from './model';

export interface GrainQuery {
  search: string;
  appId: string;
  sort: 'recent' | 'title';
  ownership: 'all' | 'owned' | 'shared';
  page: number;
  trash?: boolean;
}

export function watchGrains(
  connection: ShellConnection,
  query: GrainQuery,
  changed: (grains: Grain[], more: boolean) => void,
  failed: (error: unknown) => void,
) {
  return observeSubscription(connection, (onFailure, isClosed) => {
    const cache = new ListCache<Grain>(row => row.key);
    const observer = new GrainObserver.Server({update: async params => {
      if (isClosed()) return;
      try {
        const page = unwrap(params.result);
        const grains = cache.apply(page.delta, [...page.upserts].map(grainRow));
        changed(grains, page.hasMore);
      } catch (error) { onFailure(error); }
    }}).client();
    return {releaseObserver: () => observer.client.close(), request: () => connection.shell.watchGrains(params => {
      const value = params._initQuery();
      value.search = query.search;
      value.appId = query.appId;
      value.page = query.page;
      value.trash = !!query.trash;
      value.sort = query.sort === 'title' ? GrainSort.TITLE : GrainSort.RECENT;
      value.ownership = {owned: GrainOwnership.OWNED, shared: GrainOwnership.SHARED, all: GrainOwnership.ALL}[query.ownership];
      params.observer = observer;
    }).promise()};
  }, error => failed(new Error(applicationErrorMessage(error, 'Could not update the grain list.'))));
}

export interface NotificationQuery {
  page: number;
  unreadOnly: boolean;
  grainId?: string;
  summaryOnly?: boolean;
  desktop?: boolean;
}

export function watchNotifications(
  connection: ShellConnection,
  { page, unreadOnly, grainId, summaryOnly, desktop }: NotificationQuery,
  changed: (entries: Notification[], total: number, alerts: string[]) => void,
  failed: (error: unknown) => void,
) {
  return observeSubscription(connection, (onFailure, isClosed) => {
    const cache = new ListCache<Notification>(row => row.id);
    const observer = new NotificationObserver.Server({update: async params => {
      if (isClosed()) return;
      try {
        const page = unwrap(params.result);
        const entries = cache.apply(page.delta, [...page.upserts].map(notificationRow));
        changed(entries, page.total, [...page.desktop]);
      } catch (error) { onFailure(error); }
    }}).client();
    return {releaseObserver: () => observer.client.close(), request: () => connection.shell.watchNotifications(params => {
      params.page = page;
      params.unreadOnly = unreadOnly;
      params.language = navigator.language;
      params.summaryOnly = !!summaryOnly;
      params.desktop = !!desktop;
      if (grainId) params.grainId = grainId;
      params.observer = observer;
    }).promise()};
  }, error => failed(new Error(applicationErrorMessage(error, 'Could not update notifications.'))));
}

export const grainRow = (grain: import('../generated/shell').Grain): Grain => ({
  key: grain.key, title: grain.title, ownerTitle: grain.ownerTitle,
  sizeBytes: grain.hasSize ? grain.sizeBytes : undefined,
  href: grain.href, owned: grain.owned, unread: grain.unread, lastUsed: grain.lastUsed,
  appTitle: grain.appTitle, appId: grain.appId, iconSrc: grain.iconSrc,
});

export const notificationRow = (entry: import('../generated/shell').Notification): Notification => ({
  preview: entry.preview, id: entry.key, title: entry.title, body: entry.body, href: entry.href,
  nativePath: entry.nativePath, nativeAction: entry.nativeAction,
  unread: entry.unread, ongoing: entry.ongoing, timestamp: entry.timestamp,
  senderName: entry.senderName, senderPictureUrl: entry.senderPictureUrl,
});
