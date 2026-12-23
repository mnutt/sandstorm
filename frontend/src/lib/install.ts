import { PackageStage, InstallationObserver, type Installation$Client, type InstallationState, type InstallPermissions as WirePermissions } from '../generated/shell';
import { observeSubscription } from './observation';
import { unwrap, ApplicationError } from './results';
import type { ShellConnection } from './connection';
// Only explicitly returned application errors are safe to display. RPC and
// transport failures do not establish whether a write completed.
export class InstallationError extends Error {}
export function installationError(error: unknown, writing = false): string {
  if (error instanceof InstallationError || error instanceof ApplicationError) return error.message;
  return writing
    ? 'Could not confirm the operation. Check the current status before trying again.'
    : 'Could not load app information. Please try again.';
}
export interface InstallPermissions {canInstall:boolean;canUpload:boolean;installReason:string;uploadReason:string}
function permissions(value:WirePermissions):InstallPermissions {
  return {canInstall:value.canInstall,canUpload:value.canUpload,installReason:value.installReason,uploadReason:value.uploadReason};
}
export interface InstallState {
  permissions: InstallPermissions;
  packageId: string; status: string; progress: number; error: string;
  appId: string; title: string; description: string; version: string; fingerprint: string;
  iconSrc: string; installed: boolean; newerInstalled: boolean; olderGrains: number; newerGrains: number;
}
export interface InstallCatalog { permissions:InstallPermissions; marketUrl: string; updates: {packageId:string;title:string;version:string;url:string}[] }
export class InstallService {
  constructor(private connection: ShellConnection) {}
  open(packageId:string,url='') {
    const client=this.connection.installer.open(p=>{p.packageId=packageId;p.url=url;}).getInstallation();
    return new InstallationView(this.connection,client);
  }
  async catalog(): Promise<InstallCatalog> {
    const value=unwrap((await this.connection.run(this.connection.installer.catalog().promise(),'Load app catalog')).result);
    return {permissions:permissions(value.permissions),marketUrl:value.marketUrl,updates:[...value.updates].map(row=>({packageId:row.packageId,title:row.title,version:row.version,url:row.url}))};
  }
  async upload(file: File, signal: AbortSignal, progress: (percent: number) => void): Promise<string> {
    const lifetime = this.connection.signal;
    const result = unwrap((await this.connection.run(this.connection.installer.upload().promise(),'Upload app')).result);
    const aborted = AbortSignal.any([signal,lifetime]);
    aborted.throwIfAborted();
    // Stream bytes to the authenticated same-origin endpoint. The server passes
    // them to the C++ SPK verifier without buffering the whole file.
    const id = await new Promise<string>((resolve,reject) => {
      const xhr = new XMLHttpRequest();
      const abort = () => xhr.abort();
      aborted.addEventListener('abort',abort,{once:true});
      const clean = () => aborted.removeEventListener('abort',abort);
      xhr.open('POST',result.url);
      xhr.timeout = 30 * 60 * 1000;
      xhr.upload.onprogress = event => { if (event.lengthComputable) progress(event.loaded / event.total * 100); };
      xhr.onload = () => {
        clean();
        if (xhr.status === 200 && /^[a-f0-9]{32}$/.test(xhr.responseText)) resolve(xhr.responseText);
        else reject(new InstallationError('Upload failed. The package may be invalid; choose the file again to retry.'));
      };
      xhr.onerror = xhr.ontimeout = xhr.onabort = () => { clean(); reject(new InstallationError('Upload interrupted. It was not retried.')); };
      xhr.send(file);
    });
    aborted.throwIfAborted();
    const installation = this.open(id);
    try { await installation.act('download'); } finally { installation.close(); }
    return id;
  }
}

export function installState(value: InstallationState): InstallState {
  const stages:Record<number,string> = {
    [PackageStage.MISSING]:'missing',[PackageStage.DOWNLOAD]:'download',[PackageStage.VERIFY]:'verify',
    [PackageStage.UNPACK]:'unpack',[PackageStage.ANALYZE]:'analyze',[PackageStage.READY]:'ready',
    [PackageStage.FAILED]:'failed',[PackageStage.DELETE]:'delete',
  };
  return {permissions:permissions(value.permissions),packageId:value.packageId,status:stages[value.stage] || 'unknown',progress:value.progress,error:value.error,
    appId:value.appId,title:value.title,description:value.description,version:value.version,fingerprint:value.fingerprint,
    iconSrc:value.iconSrc,installed:value.installed,newerInstalled:value.newerInstalled,olderGrains:value.olderGrains,newerGrains:value.newerGrains};
}

/** A mounted installation view owns observation, never the package download. */
export class InstallationView {
  private closed=false;
  private stopObservation?:()=>void;
  constructor(private connection:ShellConnection,private client:Installation$Client) {}
  async act(operation:string):Promise<InstallState> {
    if (this.closed) throw new Error('Installation view closed');
    const request=operation==='confirm' || operation==='downgrade'
      ? this.client.confirm(p=>{p.allowDowngrade=operation==='downgrade';})
      : operation==='upgrade' ? this.client.upgrade()
      : operation==='downgradeGrains' ? this.client.downgradeGrains()
      : this.client.download(p=>{p.retry=operation==='retry';});
    return installState(unwrap((await this.connection.run(request.promise(),'App installation')).result));
  }
  watch(changed:(state:InstallState)=>void,failed:(error:unknown)=>void) {
    this.stopObservation?.();
    if (this.closed) return;
    this.stopObservation = observeSubscription(this.connection, (onFailure, isClosed) => {
      const observer = new InstallationObserver.Server({changed: async params => {
        if (isClosed()) return;
        try { changed(installState(unwrap(params.result))); }
        catch (error) { onFailure(error); }
      }}).client();
      return {
        request: () => this.client.watch(p => { p.observer = observer; }).promise(),
        releaseObserver: () => observer.client.close(),
      };
    }, failed);
  }
  close() {
    if (this.closed) return;
    this.closed = true;
    this.stopObservation?.();
    this.client.client.close();
  }
}
