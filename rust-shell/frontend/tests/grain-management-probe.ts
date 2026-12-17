import { Conn } from 'capnp-es';
import { Shell } from '../src/generated/shell';
import { unwrap } from '../src/lib/results';
import { openRpcSocket } from './rpc-socket';
import { WebSocketTransport } from '../src/lib/transport';

async function change(id: string, operation: 'restart' | 'trash' | 'restore' | 'remove') {
  const socket = await openRpcSocket();
  const conn = new Conn(new WebSocketTransport(socket, error => conn.shutdown(error)));
  conn.onError = () => {};
  const handle = conn.bootstrap(Shell).grain(p => { p.grainId = id; }).getHandle();
  try { unwrap((await handle[operation]().promise()).result); }
  finally { handle.client.close(); conn.shutdown(); }
}

export const restart = (id: string) => change(id, 'restart');
export const trash = (id: string) => change(id, 'trash');
export const restore = (id: string) => change(id, 'restore');
export const remove = (id: string) => change(id, 'remove');

export async function prepareBackup(id: string) {
  const socket = await openRpcSocket();
  const conn = new Conn(new WebSocketTransport(socket, error => conn.shutdown(error)));
  conn.onError = () => {};
  const handle = conn.bootstrap(Shell).grain(p => { p.grainId = id; }).getHandle();
  try { return unwrap((await handle.prepareBackup().promise()).result).url; }
  finally { handle.client.close(); conn.shutdown(); }
}

const backupRestores = new Map<string, {conn:Conn; handle:import('../src/generated/shell').BackupRestore$Client}>();
export async function beginRestore() {
  const socket = await openRpcSocket();
  const conn = new Conn(new WebSocketTransport(socket, error => conn.shutdown(error)));
  conn.onError = () => {};
  try {
    const result = unwrap((await conn.bootstrap(Shell).beginBackupRestore().promise()).result);
    backupRestores.set(result.url, {conn, handle:result.restore});
    return result.url;
  } catch(error) { conn.shutdown(); throw error; }
}
export async function finishRestore(url:string) {
  return unwrap((await backupRestores.get(url)!.handle.restore().promise()).result).grainId;
}
export function closeRestore(url:string) {
  backupRestores.get(url)?.conn.shutdown(); backupRestores.delete(url);
}
