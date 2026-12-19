// Direct RPC probes bypass ShellConnection, but use the same session handshake.
export async function openRpcSocket(): Promise<WebSocket> {
  const socket = new WebSocket(location.origin.replace(/^http/, 'ws') + '/rpc');
  try {
    const data = await new Promise<string>((resolve, reject) => {
      socket.onmessage = event => resolve(event.data);
      socket.onclose = socket.onerror = () => reject(new Error('RPC handshake failed'));
    });
    const session = JSON.parse(data);
    if (!session.fixture && !session.account) throw new Error('Not signed in');
    return socket;
  } catch (error) {
    socket.close();
    throw error;
  }
}
