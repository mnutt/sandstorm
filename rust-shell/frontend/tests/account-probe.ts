import { Conn } from 'capnp-es';
import { Shell } from '../src/generated/shell';
import { WebSocketTransport } from '../src/lib/transport';

export async function checkSettings(email: string) {
  const socket = new WebSocket(location.origin.replace('https:', 'wss:') + '/rpc');
  await new Promise<void>((resolve, reject) => {
    socket.onopen = () => resolve();
    socket.onerror = () => reject(new Error('connect'));
  });
  const conn = new Conn(new WebSocketTransport(socket, error => conn.shutdown(error)));
  conn.onError = () => {};
  const account = conn.bootstrap(Shell).account().getAccount();
  try {
    const read = (await account.read().promise()).result;
    const rejected = (await account.setPrimaryEmail(p => {p.email = 'foreign@example.test';}).promise()).result;
    const updated = (await account.setPrimaryEmail(p => {p.email = email;}).promise()).result;
    return {
      read: read._isValue && Array.from(read.value.emails).some(row => row.email === email && row.verified),
      rejected: rejected._isFailure,
      updated: updated._isValue && Array.from(updated.value.emails).some(row => row.email === email && row.primary),
    };
  } finally {
    account.client.close();
    conn.shutdown();
  }
}
