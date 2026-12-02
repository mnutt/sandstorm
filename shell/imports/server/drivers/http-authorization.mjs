// Each restored HTTP capability owns its own credentials and in-flight refresh.
export function httpAuthorization(auth, refresh, now = () => performance.now()) {
  let cached;
  let pending;
  const fixed = {
    header: auth.bearer ? "Bearer " + auth.bearer : auth.basic
      ? "Basic " + Buffer.from(auth.basic.username + ":" + auth.basic.password, "utf8").toString("base64")
      : undefined,
  };

  return {
    async get() {
      if (!auth.refresh) return fixed;
      if (cached && now() < cached.expiresAt) return cached;

      if (!pending) {
        const started = now();
        pending = Promise.resolve().then(() => refresh(auth.refresh)).then(result => {
          const token = result?.access_token;
          if (typeof token !== "string" || !token.length || /[^\x21-\x7e]/u.test(token)) {
            throw new Error("Invalid OAuth access token");
          }

          const seconds = result.expires_in;
          const expiresAt = Number.isSafeInteger(seconds) && seconds > 0 ? started + seconds * 1000 : started;
          const authorization = { header: "Bearer " + token, expiresAt };
          cached = expiresAt > now() ? authorization : undefined;
          return authorization;
        }).finally(() => { pending = undefined; });
      }

      return pending;
    },

    reject(authorization) {
      // A delayed 401 can refer to a request sent before the latest refresh.
      if (cached === authorization) cached = undefined;
    },
  };
}
