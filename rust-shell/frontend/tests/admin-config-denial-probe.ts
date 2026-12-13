import { Conn } from 'capnp-es';
import { AdminConfiguration, FailureCode, Shell } from '../src/generated/shell';
import { openRpcSocket } from './rpc-socket';
import { WebSocketTransport } from '../src/lib/transport';

export async function verifyDenied() {
  const socket = await openRpcSocket();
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
