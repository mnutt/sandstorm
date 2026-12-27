import { fetchWithTimeout, withSsrfSafeFetch } from "/imports/server/networking";

// Install links can supply arbitrary URLs. Only fetch the exact package endpoint
// on an administrator-configured app source directly, including on private networks.
export async function fetchPackage(db, packageId, url, init, consume) {
  if (/^[0-9a-f]{32}$/.test(packageId)) {
    const sources = await Promise.all(["appIndexUrl", "appMarketUrl"].map(key => db.getSettingAsync(key)));
    for (const source of sources) {
      if (!source || url !== source.replace(/\/+$/, "") + "/packages/" + packageId) continue;

      const response = await fetchWithTimeout(url, { ...init, redirect: "manual" }, init.timeoutMs);
      try {
        const location = response.headers.get("location");
        if (location && [301, 302, 303, 307, 308].includes(response.status)) {
          return withSsrfSafeFetch(db, new URL(location, url).href, init, consume);
        }

        return await consume(response);
      } finally {
        if (response.body && !response.bodyUsed) await response.body.cancel().catch(() => {});
      }
    }
  }

  return withSsrfSafeFetch(db, url, init, consume);
}
