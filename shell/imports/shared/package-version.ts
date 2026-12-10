// Installed packages are immutable. A dev mount keeps its ID across restarts.
export function packageVersion(id: string | undefined, devRevision?: number) {
  return devRevision ? id + ":" + devRevision : id;
}
