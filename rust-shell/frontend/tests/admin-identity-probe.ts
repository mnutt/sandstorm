// Use the packaged server's authenticated WebSocket independently of the UI's admin gate.
import { Conn, Message } from 'capnp-es';
import { AdminIdentity, AdminIdentity_Kind as Kind, FailureCode, Shell, type AdminIdentity$Client } from '../src/generated/shell';
import { WebSocketTransport } from '../src/lib/transport';

async function withIdentity<T>(run: (identity: AdminIdentity$Client) => Promise<T>) {
  const socket = new WebSocket(new URL('/rpc', location.origin.replace('https:', 'wss:')));
  let conn: Conn | undefined;
  const deadline = AbortSignal.timeout(15000);
  const timeout = () => { conn?.shutdown(new Error('Identity RPC timed out')); socket.close(); };
  deadline.addEventListener('abort', timeout);
  try {
    await new Promise<void>((resolve, reject) => {
      socket.onopen = () => resolve();
      socket.onerror = socket.onclose = () => reject(new Error('Identity RPC connection failed'));
    });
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

export function deniedIdentity(port: number) {
  return withIdentity(async identity => {
    const requests = [
      () => identity.read(),
      () => identity.save(p => { p._initEdit()._initConfig().kind = Kind.EMAIL_TOKEN; }),
      () => identity.disable(p => { p.kind = Kind.GITHUB; }),
      () => identity.testSend(p => {
        p.recipient = 'forbidden@example.test';
        const config = p._initEdit()._initConfig();
        config.kind = Kind.SMTP;
        config.hostname = '127.0.0.1';
        config.port = port;
        config.returnAddress = 'denied@example.test';
      }),
    ];
    const denied = [];
    for (const request of requests) {
      const {result} = await request().promise();
      denied.push(result._isFailure && result.failure.code === FailureCode.PERMISSION_DENIED);
    }
    return denied;
  });
}
