// Resolve app paths the same way as the browser before checking the grain boundary.
export function grainNotificationPath(id, path = "") {
  if (typeof id !== "string" || !/^[a-zA-Z0-9_-]+$/.test(id)) return "";
  const base = "/grain/" + id;
  if (!path || typeof path !== "string" || /[\\\u0000-\u001f\u007f]/.test(path)) return base;
  const url = new URL(base + "/" + path.replace(/^\/+/, ""), "https://shell.invalid");
  return url.pathname === base || url.pathname.startsWith(base + "/")
    ? url.pathname + url.search + url.hash : base;
}
