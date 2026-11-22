import { Conn } from 'capnp-es';
import { Shell, InstallationObserver, PackageStage } from '../src/generated/shell';
import { unwrap } from '../src/lib/results';
import { WebSocketTransport } from '../src/lib/transport';

let active: { close(): void } | undefined;
let latest: { stage: number; progress: number; title: string } | undefined;
export async function begin(id: string) {
  close();
  latest = undefined;
  const socket = new WebSocket(location.origin.replace('https:', 'wss:') + '/rpc');
  await new Promise<void>((resolve, reject) => { socket.onopen = () => resolve(); socket.onerror = reject; });
  const conn = new Conn(new WebSocketTransport(socket, error => conn.shutdown(error)));
  conn.onError = () => {};
  const installer = conn.bootstrap(Shell).installer().getInstaller();
  const handle = installer.open(p => { p.packageId = id; }).getInstallation();
  try {
    const catalog = unwrap((await installer.catalog().promise()).result);
    const state = unwrap((await handle.read().promise()).result);
    const observer = new InstallationObserver.Server({ changed: async p => {
      const value = unwrap(p.result);
      latest = { stage: value.stage, progress: value.progress, title: value.title };
    }}).client();
    const subscription = handle.watch(p => { p.observer = observer; }).getSubscription();
    active = { close() { subscription.client.close(); observer.client.close(); handle.client.close(); installer.client.close(); conn.shutdown(); } };
    return { canInstall: catalog.permissions.canInstall, downloading: state.stage === PackageStage.DOWNLOAD, title: state.title };
  } catch (error) { handle.client.close(); installer.client.close(); conn.shutdown(); throw error; }
}
export function status() { return latest; }
export function close() { active?.close(); active = undefined; }

export const confirm = (id: string) => mutate(id, 'confirm');
export const upgrade = (id: string) => mutate(id, 'upgrade');
async function mutate(id: string, operation: 'confirm' | 'upgrade') {
  const socket = new WebSocket(location.origin.replace('https:', 'wss:') + '/rpc');
  await new Promise<void>((resolve, reject) => { socket.onopen = () => resolve(); socket.onerror = reject; });
  const conn = new Conn(new WebSocketTransport(socket, error => conn.shutdown(error)));
  conn.onError = () => {};
  const installer = conn.bootstrap(Shell).installer().getInstaller();
  const handle = installer.open(p => { p.packageId = id; }).getInstallation();
  try { return unwrap((await handle[operation]().promise()).result).installed; }
  finally { handle.client.close(); installer.client.close(); conn.shutdown(); }
}
