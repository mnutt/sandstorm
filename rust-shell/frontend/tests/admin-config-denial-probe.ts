import { Conn } from 'capnp-es';
import { AdminConfiguration, FailureCode, Shell } from '../src/generated/shell';
import { WebSocketTransport } from '../src/lib/transport';

export async function verifyDenied() {
  const url = new URL('/rpc', location.origin);
  url.protocol = location.protocol === 'https:' ? 'wss:' : 'ws:';
  const socket = new WebSocket(url);
  await new Promise<void>((resolve, reject) => {
    socket.onopen = () => resolve();
    socket.onerror = () => reject(new Error('Could not open the signed-in RPC session.'));
  });
  const conn = new Conn(new WebSocketTransport(socket, error => conn.shutdown(error)));
  conn.onError = () => {};
  const account = conn.bootstrap(Shell).account().getAccount();
  const config = account.adminConfiguration().getService(AdminConfiguration);
  try {
    const read = (await config.read().promise()).result;
    if (!read._isFailure || read.failure.code !== FailureCode.PERMISSION_DENIED) {
      throw new Error('Expected the non-admin configuration read to return permissionDenied.');
    }
    // Deliberately invalid even for an admin. This verifies authorization runs
    // before validation and leaves the blacklist intact on a regression.
    const write = (await config.saveNetworking(p => {
      p._initSettings().ipBlacklist = 'invalid fixture CIDR';
    }).promise()).result;
    if (!write._isFailure || write.failure.code !== FailureCode.PERMISSION_DENIED) {
      throw new Error('Expected the non-admin configuration write to return permissionDenied.');
    }
  } finally {
    config.client.close();
    account.client.close();
    conn.shutdown();
  }
}
