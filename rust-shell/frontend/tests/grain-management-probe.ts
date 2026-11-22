import { Conn } from 'capnp-es';
import { Shell, GrainDisposition } from '../src/generated/shell';
import { unwrap } from '../src/lib/results';
import { WebSocketTransport } from '../src/lib/transport';

export async function states(ids: string[]) {
  const socket = new WebSocket(location.origin.replace('https:', 'wss:') + '/rpc');
  await new Promise<void>((resolve, reject) => { socket.onopen = () => resolve(); socket.onerror = reject; });
  const conn = new Conn(new WebSocketTransport(socket, error => conn.shutdown(error)));
  conn.onError = () => {};
  const shell = conn.bootstrap(Shell);
  try {
    const result: Record<string, string> = {};
    for (const id of ids) {
      const handle = shell.grain(p => { p.grainId = id; }).getHandle();
      try {
        const state = unwrap((await handle.read().promise()).result).disposition;
        result[id] = state === GrainDisposition.ACTIVE ? 'active'
          : state === GrainDisposition.TRASHED ? 'trashed' : 'unavailable';
      } finally { handle.client.close(); }
    }
    return result;
  } finally { conn.shutdown(); }
}

async function change(id: string, operation: 'restart' | 'trash' | 'restore' | 'remove') {
  const socket = new WebSocket(location.origin.replace('https:', 'wss:') + '/rpc');
  await new Promise<void>((resolve, reject) => { socket.onopen = () => resolve(); socket.onerror = reject; });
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
  const socket = new WebSocket(location.origin.replace('https:', 'wss:') + '/rpc');
  await new Promise<void>((resolve, reject) => { socket.onopen = () => resolve(); socket.onerror = reject; });
  const conn = new Conn(new WebSocketTransport(socket, error => conn.shutdown(error)));
  conn.onError = () => {};
  const handle = conn.bootstrap(Shell).grain(p => { p.grainId = id; }).getHandle();
  try { return unwrap((await handle.prepareBackup().promise()).result).url; }
  finally { handle.client.close(); conn.shutdown(); }
}

const backupRestores = new Map<string, {conn:Conn; handle:import('../src/generated/shell').BackupRestore$Client}>();
export async function beginRestore() {
  const socket = new WebSocket(location.origin.replace('https:', 'wss:') + '/rpc');
  await new Promise<void>((resolve, reject) => { socket.onopen = () => resolve(); socket.onerror = reject; });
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
