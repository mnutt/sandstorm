import { Conn } from 'capnp-es';
import { Shell } from '../src/generated/shell';
import { openRpcSocket } from './rpc-socket';
import { WebSocketTransport } from '../src/lib/transport';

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
