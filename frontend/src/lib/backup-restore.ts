import type { ShellConnection } from './connection';
import { ApplicationError, unwrap } from './results';
import { FailureCode } from '../generated/shell';

export type RestorePhase = 'preparing' | 'uploading' | 'restoring';
export async function restoreBackup(connection: ShellConnection, file: File, lifetime: AbortSignal,
  phase: (value: RestorePhase) => void): Promise<string> {
  const signal = AbortSignal.any([lifetime, connection.signal]);
  signal.throwIfAborted();
  phase('preparing');
  const upload = unwrap((await connection.run(connection.shell.beginBackupRestore().promise(),
    'Prepare backup restore', {signal, timeoutMs:null, onLateResult: value => {
      if (value.result._isValue) value.result.value.restore.client.close();
    }})).result);
  const handle = upload.restore;
  let restoring = false;
  try {
    signal.throwIfAborted();
    phase('uploading');
    const response = await fetch(upload.url, {method:'POST', body:file, credentials:'same-origin',
      redirect:'error', referrerPolicy:'no-referrer', signal});
    if (!response.ok) {
      throw new ApplicationError(FailureCode.INVALID_INPUT,
        'Backup upload failed. Choose the file again to retry.');
    }
    signal.throwIfAborted();
    phase('restoring');
    restoring = true;
    return unwrap((await connection.run(handle.restore().promise(), 'Restore backup',
      {signal, timeoutMs:null})).result).grainId;
  } finally {
    // Cancellation can discard an upload, but cannot undo or replay an issued
    // restore whose outcome may already have committed on the server.
    if (!restoring && !connection.signal.aborted) {
      try { await connection.run(handle.cancel().promise(), 'Discard backup upload'); } catch { /* durable expiry handles disconnection */ }
    }
    handle.client.close();
  }
}
