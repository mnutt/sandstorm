import type { Subscription$Client } from '../generated/shell';
import type { ShellConnection } from './connection';

type Request = PromiseLike<{subscription: Subscription$Client}>;

export function observeSubscription(
  connection: ShellConnection,
  requestFactory: (onFailure: (error: unknown) => void, isClosed: () => boolean) => {
    request: () => Request;
    releaseObserver: () => void;
  },
  failed: (error: unknown) => void,
): () => void {
  const lifetime = connection.signal;
  let closed = false;
  let releaseObserver: (() => void) | undefined;
  let subscription: Subscription$Client | undefined;
  async function release(value: Subscription$Client) {
    try {
      await connection.run(value.cancel().promise(), 'Stop observation');
    } catch { /* The peer may already be disconnected. */ }
    finally { value.client.close(); }
  }
  function stop() {
    if (closed) return;
    closed = true;
    lifetime?.removeEventListener('abort', stop);
    releaseObserver?.();
    releaseObserver = undefined;
    if (subscription) void release(subscription);
    subscription = undefined;
  }
  function fail(error: unknown) {
    if (closed) return;
    stop();
    failed(error);
  }
  async function start() {
    try {
      const observation = requestFactory(fail, () => closed);
      releaseObserver = observation.releaseObserver;
      const result = await connection.run(observation.request(), 'Start observation', {
        onLateResult: result => release(result.subscription),
      });
      if (closed) {
        await release(result.subscription);
        return;
      }
      subscription = result.subscription;
      await subscription.whenClosed().promise();
      fail(new Error('Observation ended'));
    } catch (error) { fail(error); }
  }
  if (!lifetime?.aborted) {
    lifetime?.addEventListener('abort', stop, {once:true});
    void start();
  }
  return stop;
}
