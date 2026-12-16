import type { ShellConnection } from './connection';
import { unwrap } from './results';
export type GrainOperation = 'trash' | 'restore' | 'remove' | 'restart';
export async function changeGrain(connection:ShellConnection,id:string,operation:GrainOperation) {
  const handle=connection.shell.grain(p=>{p.grainId=id;}).getHandle();
  try { unwrap((await connection.run(handle[operation]().promise(),'Update grain')).result); }
  finally { handle.client.close(); }
}
export async function grainDisposition(connection:ShellConnection,id:string) {
  const handle=connection.shell.grain(p=>{p.grainId=id;}).getHandle();
  try { return unwrap((await connection.run(handle.read().promise(),'Check grain')).result).disposition; }
  finally { handle.client.close(); }
}

export async function saveSharedGrain(connection: ShellConnection, webkey: string) {
  const request = connection.shell.saveSharedGrain(p => { p.webkey = webkey; });
  return unwrap((await connection.run(request.promise(), 'Save shared grain')).result).grainId;
}

export async function cloneGrain(connection: ShellConnection, id: string) {
  const handle = connection.shell.grain(p => { p.grainId = id; }).getHandle();
  try { return unwrap((await connection.run(handle.cloneGrain().promise(), 'Clone grain', {timeoutMs:null})).result).grainId; }
  finally { handle.client.close(); }
}

export async function prepareBackup(connection: ShellConnection, id: string) {
  const handle = connection.shell.grain(p => { p.grainId = id; }).getHandle();
  try { return unwrap((await connection.run(handle.prepareBackup().promise(), 'Prepare backup', {timeoutMs:null})).result).url; }
  finally { handle.client.close(); }
}

export async function listScheduledTasks(connection: ShellConnection, id: string, after: string) {
  const handle = connection.shell.grain(params => { params.grainId = id; }).getHandle();
  try {
    const response = await connection.run(handle.listScheduledTasks(params => { params.after = after; }).promise(), 'Load scheduled tasks');
    return taskPage(unwrap(response.result));
  } finally { handle.client.close(); }
}

export function taskPage(page: import('../generated/shell').ScheduledTaskPage) {
  return {
    tasks: [...page.tasks].map(task => ({
      grainId: task.grainId, description: task.description, period: task.period, next: task.next, created: task.created, stopped: task.stopped,
    })),
    nextCursor: page.nextCursor,
  };
}
