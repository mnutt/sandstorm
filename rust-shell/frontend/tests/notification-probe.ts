import { Conn } from 'capnp-es';
import { Shell, FailureCode } from '../src/generated/shell';
import { openRpcSocket } from './rpc-socket';
import { WebSocketTransport } from '../src/lib/transport';

export async function checkAuthority() {
  const socket = await openRpcSocket();
  const conn = new Conn(new WebSocketTransport(socket, error => conn.shutdown(error)));
  conn.onError = () => {};
  const shell = conn.bootstrap(Shell);
  const handles = ['referrals', 'stats', 'bob-real-id', ''].map(key => shell.notification(p=>{p.key=key;}).getNotice());
  try {
    const read = (await handles[0].read().promise()).result;
    const wrongKind = (await handles[0].setStatisticsReporting(p=>{p.enabled=true;}).promise()).result;
    const missing = (await handles[1].read().promise()).result;
    const otherAccount = (await handles[2].read().promise()).result;
    const foreignDismiss = (await handles[2].dismiss().promise()).result;
    const foreignRead = (await handles[2].markRead().promise()).result;
    const emptyRead = (await handles[3].markRead().promise()).result;
    const missingDismiss = (await handles[1].dismiss().promise()).result;
    return {
      foreignDismiss:foreignDismiss._isFailure && foreignDismiss.failure.code === FailureCode.PERMISSION_DENIED,
      foreignRead:foreignRead._isValue,
      emptyRead:emptyRead._isFailure && emptyRead.failure.code === FailureCode.INVALID_INPUT,
      missingDismiss:missingDismiss._isFailure && missingDismiss.failure.code === FailureCode.NOT_FOUND,
      referrals:read._isValue && read.value._isReferrals && read.value.referrals.pending.get(0).name === 'Pending person',
      wrongKind:wrongKind._isFailure && wrongKind.failure.code === FailureCode.INVALID_INPUT,
      missing:missing._isFailure && missing.failure.code === FailureCode.NOT_FOUND,
      otherAccount:otherAccount._isFailure && otherAccount.failure.code === FailureCode.NOT_FOUND,
    };
  } finally { for (const handle of handles) handle.client.close(); conn.shutdown(); }
}

// The UI only offers actions on visible rows. Exercise the account-wide RPC
// and a dismissal outside the current account directly through the same shell.
export async function checkNotificationScope(foreignKey: string) {
  const socket = await openRpcSocket();
  const conn = new Conn(new WebSocketTransport(socket, error => conn.shutdown(error)));
  conn.onError = () => {};
  const shell = conn.bootstrap(Shell);
  const foreign = shell.notification(p => { p.key = foreignKey; }).getNotice();
  try {
    const dismissal = (await foreign.dismiss().promise()).result;
    const read = (await shell.markAllRead().promise()).result;
    return {
      denied: dismissal._isFailure && dismissal.failure.code === FailureCode.PERMISSION_DENIED,
      marked: read._isValue,
    };
  } finally {
    foreign.client.close();
    conn.shutdown();
  }
}

export async function dismiss(key:string) {
  const socket = await openRpcSocket();
  const conn = new Conn(new WebSocketTransport(socket, error => conn.shutdown(error)));
  conn.onError = () => {};
  const notice = conn.bootstrap(Shell).notification(p => { p.key = key; }).getNotice();
  try {
    const {result} = await notice.dismiss().promise();
    return result._isValue ? true : result.failure.message;
  } catch (error) {
    // Only send a primitive across Playwright's browser boundary. RPC errors
    // can hold references to the connection and its pending capabilities.
    return error instanceof Error ? error.message : String(error);
  } finally {
    notice.client.close();
    conn.shutdown();
  }
}
