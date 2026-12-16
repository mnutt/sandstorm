// Use the packaged server's authenticated WebSocket independently of the UI's admin gate.
import { Conn, Message } from 'capnp-es';
import { AdminIdentity, AdminIdentity_Kind as Kind, Shell, type AdminIdentity$Client } from '../src/generated/shell';
import { openRpcSocket } from './rpc-socket';
import { WebSocketTransport } from '../src/lib/transport';

async function withIdentity<T>(run: (identity: AdminIdentity$Client) => Promise<T>) {
  const socket = await openRpcSocket();
  let conn: Conn | undefined;
  const deadline = AbortSignal.timeout(15000);
  const timeout = () => { conn?.shutdown(new Error('Identity RPC timed out')); socket.close(); };
  deadline.addEventListener('abort', timeout);
  try {
    conn = new Conn(new WebSocketTransport(socket, error => conn?.shutdown(error)));
    conn.onError = () => {};
    return await run(conn.bootstrap(Shell).account().getAccount().adminIdentity().getService(AdminIdentity));
  } finally {
    deadline.removeEventListener('abort', timeout);
    conn?.shutdown();
    socket.close();
  }
}

export function savedSmtp(secret: string) {
  return withIdentity(async identity => {
    const reply = await identity.read().promise();
    if (!reply.result._isValue) throw new Error('Administrator could not read identity settings');
    const smtp = [...reply.result.value.entries].find(row => row.config.kind === Kind.SMTP);
    if (!smtp) throw new Error('Missing SMTP configuration');
    const message = new Message();
    message.setRoot(reply);
    return {
      sender: smtp.config.returnAddress, username: smtp.config.username, hasSecret: smtp.hasSecret,
      secretDisclosed: new TextDecoder().decode(message.toArrayBuffer()).includes(secret),
    };
  });
}
