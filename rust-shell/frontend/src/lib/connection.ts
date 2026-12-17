import { setPresentation, type ShellPresentation } from './shell-configuration';
import { Conn } from 'capnp-es';
import { Observer, Shell, type Shell$Client, type Installer$Client, type Account$Client, type Subscription$Client, type Snapshot } from '../generated/shell';
import type { ConnectionStatus } from './model';
import { runOperation, type OperationOptions } from './operations';
import { pipelined, WebSocketTransport } from './transport';

interface SessionInfo {
  configuration?: Partial<ShellPresentation> | null;
  build?: string | null;
  hasMainShell?: boolean;
  fixture: boolean;
  account: { name: string; key: string; pictureUrl?: string } | null;
}
interface ConnectionEvents {
  updateAvailable: (available: boolean) => void;
  reset: () => void;
  connected: () => void;
  session: (session: SessionInfo) => void;
  status: (status: ConnectionStatus, error: string) => void;
  snapshot: (snapshot: Snapshot) => void;
}
class MainShellUnavailable extends Error {}

// Sole owner of authentication, reconnect policy, transport and subscription.
export class ShellConnection {
  private conn?: Conn;
  private socket?: WebSocket;
  private client?: Shell$Client;
  private installerClient?: Installer$Client;
  private accountClient?: Account$Client;
  private subscription?: Subscription$Client;
  private retryTimer?: ReturnType<typeof setTimeout>;
  private startupTimer?: ReturnType<typeof setTimeout>;
  private lifetime = new AbortController();
  private stopped = true;
  private retry = 500;
  private generation = 0;

  constructor(private events: ConnectionEvents) {}
  get signal() { return this.lifetime.signal; }
  get shell() {
    if (!this.client) throw new Error('Connect to Sandstorm first.');
    return this.client;
  }
  get installer() { return this.installerClient ??= this.shell.installer().getInstaller(); }
  get account() { return this.accountClient ??= this.shell.account().getAccount(); }
  run<T>(promise: PromiseLike<T>, label: string, options: OperationOptions<T> = {}) {
    // A UI deadline says nothing about the health of other capabilities or
    // whether a mutation completed. Transport/subscription failure owns reconnect.
    return runOperation(promise, label, {...options, signal: options.signal ?? this.signal});
  }

  start() {
    if (!this.stopped) return;
    this.stopped = false;
    this.connect();
  }
  private clear() {
    this.lifetime.abort();
    this.lifetime = new AbortController();
    clearTimeout(this.startupTimer);
    this.events.reset();
    this.subscription = undefined;
    this.client = undefined;
    this.installerClient = undefined;
    this.accountClient = undefined;
    this.conn?.shutdown();
    this.conn = undefined;
    if (this.socket) {
      this.socket.onmessage = this.socket.onopen = this.socket.onclose = this.socket.onerror = null;
      this.socket.close();
      this.socket = undefined;
    }
  }
  private connect(logoutWarning = '') {
    if (this.stopped) return;
    const generation = ++this.generation;
    this.clear();
    const fail = (error: Error) => {
      if (generation !== this.generation || this.stopped) return;
      ++this.generation;
      this.clear();
      this.events.status(error instanceof MainShellUnavailable ? 'waiting' : 'reconnecting',
        error instanceof MainShellUnavailable ? '' : error.message);
      this.retryTimer = setTimeout(() => this.retryPending(), this.retry);
      this.retry = Math.min(this.retry * 2, 5000);
    };
    const url = new URL('/rpc', location.href);
    url.protocol = location.protocol === 'https:' ? 'wss:' : 'ws:';
    const socket = this.socket = new WebSocket(url);
    socket.onerror = () => fail(new MainShellUnavailable());
    socket.onclose = () => fail(new Error('Connection closed'));
    socket.onopen = () => {
      // The browser owns the opening handshake. Bound the session frame and
      // initial subscription once the connection is open.
      this.startupTimer = setTimeout(() => fail(new Error('Live updates did not start. Retrying…')), 10000);
    };
    socket.onmessage = async event => {
      if (generation !== this.generation) return;
      try {
        // The first frame identifies the session bound to this exact socket.
        // Only an admitted session switches to binary RPC.
        const session: SessionInfo = JSON.parse(event.data);
        const loadedBuild = document.querySelector<HTMLMetaElement>('meta[name="sandstorm-ui-build"]')?.content;
        if (session.build && loadedBuild) this.events.updateAvailable(session.build !== loadedBuild);
        if (!session.fixture && !session.account) {
          clearTimeout(this.startupTimer);
          this.retry = 500;
          setPresentation(session.configuration ?? null);
          this.events.session(session);
          this.events.status('signed-out', logoutWarning);
          socket.onmessage = ({data}) => {
            if (generation !== this.generation) return;
            try { setPresentation(JSON.parse(data).configuration); }
            catch { fail(new Error('Invalid shell configuration')); }
          };
          return;
        }
        this.events.session(session);
        const conn = this.conn = new Conn(new WebSocketTransport(socket, () => fail(new Error('Connection interrupted. Reconnecting…'))));
        conn.onError = () => fail(new Error('Connection interrupted. Reconnecting…'));
        const shell = this.client = pipelined(conn.bootstrap(Shell));
        this.events.connected();
        const observer = new Observer.Server({ replace: async params => {
          if (generation !== this.generation) return;
          clearTimeout(this.startupTimer);
          this.retry = 500;
          const snapshot = params.snapshot;
          if (snapshot.configurationJson) setPresentation(JSON.parse(snapshot.configurationJson));
          this.events.snapshot(snapshot);
        } }).client();
        const result = await this.run(shell.watch(params => { params.observer = observer; }).promise(), 'Subscribe');
        if (generation !== this.generation) return;
        this.subscription = result.subscription;
        // This is a lifetime signal, deliberately not an ordinary timed RPC.
        void result.subscription.whenClosed().promise().then(
          () => fail(new Error('Live updates stopped. Reconnecting…')),
          () => fail(new Error('Live updates failed. Reconnecting…')),
        );
      } catch { fail(new Error('Live updates could not start. Retrying…')); }
    };
  }
  private cancelRetry() {
    clearTimeout(this.retryTimer);
    this.retryTimer = undefined;
  }
  // A suspended tab may have missed its timer. Leave live and connecting sockets alone.
  retryPending() {
    if (this.retryTimer === undefined) return;
    this.cancelRetry();
    this.connect();
  }
  reconnect() {
    this.cancelRetry();
    ++this.generation;
    this.events.status('connecting', '');
    this.connect();
  }
  async logout(onSuccess?: () => void) {
    // Ignore transport closure caused by revocation while awaiting the logout
    // response; reconnecting here could abort the IdP redirect response.
    const generation = ++this.generation;
    this.cancelRetry();
    try {
      const response = await fetch('/auth/logout', {
        method: 'POST', signal: AbortSignal.any([this.signal, AbortSignal.timeout(10000)]),
      });
      if (!response.ok) throw new Error('Unable to sign out. Please try again.');
      const result = await response.json();
      if (generation !== this.generation) return;
      // Save a return destination only after success, including IdP redirects.
      onSuccess?.();
      this.clear();
      const warning = typeof result.warning === 'string' ? result.warning : '';
      setPresentation(null);
      this.events.session({ fixture: false, account: null });
      this.events.status('signed-out', warning);
      if (result.redirectUrl) {
        location.assign(result.redirectUrl);
        return;
      }
      this.connect(warning);
      return true;
    } catch (error) {
      if (generation === this.generation) this.reconnect();
      throw error;
    }
  }
  stop() {
    this.stopped = true;
    ++this.generation;
    this.cancelRetry();
    void this.subscription?.cancel().promise().catch(() => {});
    this.clear();
    this.events.status('stopped', '');
  }
}
