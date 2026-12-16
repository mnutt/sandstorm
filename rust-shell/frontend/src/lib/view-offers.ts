import type { GrainSession$Client, SharedSession$Client, ViewOffer } from '../generated/shell';
import { grainRoute, sharedRoute, readRoute } from './router';
import { unwrap } from './results';

type Lease = Pick<GrainSession$Client | SharedSession$Client, 'waitForViewOffer'>;

function offerPath(offer: ViewOffer) {
  const path = offer._isGrainId ? grainRoute(offer.grainId)
    : offer._isSharedToken ? sharedRoute(offer.sharedToken) : '';
  // Apply the same validation as a direct URL before handing it to navigation.
  const route = readRoute(new URL(path, location.origin));
  if ((route.page === 'grain' && offer._isGrainId && route.grainId === offer.grainId) ||
      (route.page === 'shared' && offer._isSharedToken && route.webkey === offer.sharedToken)) return path;
  throw new Error('Invalid offered view.');
}

// Consume offers for the lifetime of this lease, including while its tab is
// hidden. Only the currently selected frame has a navigation callback. Selection
// changes never replace the consuming call or leave old offers queued for later.
export class ViewOffers {
  private lease?: Lease;
  private listener?: {showLink?: (link: string) => void; navigate: (path: string) => void; failed: (failed: boolean) => void};
  private failed = false;

  constructor(lease: Lease) {
    this.lease = lease;
    void this.listen();
  }

  follow(navigate: (path: string) => void, failed: (failed: boolean) => void, showLink?: (link: string) => void) {
    const listener = {navigate, failed, showLink};
    if (this.lease) {
      this.listener = listener;
      failed(this.failed);
    }
    return () => { if (this.listener === listener) this.listener = undefined; };
  }

  reconnect() {
    if (!this.lease || !this.listener || !this.failed) return;
    this.failed = false;
    this.listener.failed(false);
    void this.listen();
  }

  close() {
    this.listener = undefined;
    this.lease = undefined;
  }

  private async listen() {
    try {
      while (this.lease) {
        const response = await this.lease.waitForViewOffer().promise();
        const offer = unwrap(response.result);
        if (offer._isCapabilityLink) {
          this.listener?.showLink?.(offer.capabilityLink);
        } else {
          this.listener?.navigate(offerPath(offer));
        }
      }
    } catch {
      // The wait might already have consumed its offer. Only the user can
      // start a new wait after an unknown outcome.
      if (!this.lease) return;
      this.failed = true;
      this.listener?.failed(true);
    }
  }
}

export function openStandaloneOffer(path: string, mainHref: string): string | undefined {
  const primary = new URL(mainHref);
  if (primary.protocol !== 'https:' || primary.href !== primary.origin + '/' || primary.origin === location.origin) {
    throw new Error('Invalid primary shell origin.');
  }
  const target = new URL(path, primary);
  if (target.origin !== primary.origin) throw new Error('Invalid offered view.');
  const tab = window.open('about:blank', '_blank');
  if (!tab) return target.href;
  try {
    tab.opener = null;
    tab.location.replace(target.href);
  } catch {
    tab.close();
    return target.href;
  }
}
