import { type Client, DeferredTransport, Message, Pipeline } from 'capnp-es';
import { Message as RpcMessage } from 'capnp-es/capnp/rpc';

// capnp-es rejects the parent question separately when a connection drops.
// Observe it without delaying pipelined calls, which report their own failures.
export function pipelined<T extends {client: Client}>(capability: T): T {
  const client = capability.client;
  if ('pipeline' in client && client.pipeline instanceof Pipeline) {
    void client.pipeline.answer.struct().catch(() => {});
  }
  return capability;
}

// Meteor's default SockJS/faye websocket-driver MAX_LENGTH.
const MAX_MESSAGE = 0x3ffffff;

export class WebSocketTransport extends DeferredTransport {
  constructor(private socket: WebSocket, private failed: (error: Error) => void) {
    super();
    socket.binaryType = 'arraybuffer';
    socket.onmessage = (event) => {
      try {
        if (!(event.data instanceof ArrayBuffer)) {
          throw new Error('Expected a binary RPC message');
        }
        // Parse here so malformed data fails the connection rather than being ignored.
        new Message(event.data, false).getRoot(RpcMessage);
        this.resolve(event.data);
      } catch (error) { this.failed(error instanceof Error ? error : new Error(String(error))); }
    };
    socket.onclose = () => this.failed(new Error('Connection closed'));
    socket.onerror = () => this.failed(new Error('WebSocket failed'));
  }

  sendMessage(message: RpcMessage): void {
    if (this.closed || this.socket.readyState !== WebSocket.OPEN) throw new Error('Connection closed');
    const copy = new Message();
    copy.setRoot(message);
    const bytes = copy.toArrayBuffer();
    if (bytes.byteLength > MAX_MESSAGE) {
      const error = new Error('RPC send limit exceeded');
      this.failed(error);
      throw error;
    }
    this.socket.send(bytes);
  }

  close(error = new Error('Connection closed')): void {
    if (this.closed) return;
    this.socket.onclose = null;
    this.socket.onerror = null;
    this.socket.onmessage = null;
    this.socket.close();
    super.close(error);
  }
}
