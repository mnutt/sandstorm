// release.sh allocates 1000 build numbers per branch.
export function formatBuildNumber(build) {
  return Math.floor(build / 1000) + "." + (build % 1000);
}
