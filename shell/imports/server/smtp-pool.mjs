import tls from "node:tls";

// An explicit URL scheme selects the initial TLS mode even on a nonstandard port.
export function smtpConfigFromMailUrl(mailUrl) {
  if (!mailUrl) return undefined;
  try {
    const url = new URL(mailUrl);
    if (!url.hostname || url.port === "0" || !["smtp:", "smtps:"].includes(url.protocol)) return undefined;
    const secure = url.protocol === "smtps:";
    const auth = url.username || url.password ? {
      user: decodeURIComponent(url.username),
      pass: decodeURIComponent(url.password),
    } : undefined;
    return {
      hostname: url.hostname.replace(/^\[|\]$/g, ""),
      port: url.port ? Number(url.port) : secure ? 465 : 25,
      auth, secure,
    };
  } catch {
    return undefined;
  }
}

export function smtpSettings(stored, mailUrl) {
  const fallback = smtpConfigFromMailUrl(mailUrl);
  if (!stored?.hostname) return fallback && { ...stored, ...fallback };
  if (typeof stored.secure === "boolean") return stored;

  const user = stored.auth?.user || "";
  const pass = stored.auth?.pass || "";
  if (stored.hostname === "localhost" && Number(stored.port) === 25 && !user && !pass && !stored.caPem) {
    if (mailUrl !== undefined && mailUrl !== null) return fallback && { ...stored, ...fallback };
  }

  if (!fallback) return stored;
  // Older migrations copied the URL's endpoint and credentials but lost its scheme.
  if (stored.hostname.replace(/^\[|\]$/g, "").toLowerCase() === fallback.hostname.toLowerCase() &&
      Number(stored.port) === fallback.port &&
      user === (fallback.auth?.user || "") && pass === (fallback.auth?.pass || "")) {
    return { ...stored, secure: fallback.secure };
  }

  return stored;
}

export function smtpTransportOptions(config) {
  if (!config?.hostname) throw new Error("This Sandstorm server has not been configured to send email.");
  const host = config.hostname.replace(/^\[|\]$/g, "");
  const options = {
    rejectUnauthorized: true,
    checkServerIdentity: (_, cert) => tls.checkServerIdentity(host, cert),
  };
  if (config.caPem) {
    const roots = tls.getCACertificates?.("default") ?? tls.rootCertificates;
    options.ca = [...roots, config.caPem];
  }

  const secure = config.secure ?? (Number(config.port) === 465);
  const auth = config.auth?.user || config.auth?.pass ? config.auth : false;
  return {
    pool: true, host, port: Number(config.port), secure,
    requireTLS: !secure && !!(auth || config.caPem),
    tls: options,
    auth,
    maxRequeues: 0,
  };
}

export function smtpDelivery(readConfig, createPool, canCache = () => true) {
  let current = {};
  function invalidate() {
    const retired = current;
    current = {};
    retired.pool?.close();
  }

  function checkGeneration(generation) {
    if (generation !== current) throw new Error("SMTP configuration changed before dispatch.");
  }

  async function send(mail, override, beforeDispatch) {
    if (override || !canCache()) {
      const generation = current;
      const config = override || await readConfig();
      if (!override) checkGeneration(generation);
      if (!config) throw new Error("SMTP pool is misconfigured.");
      const pool = createPool(config);
      try {
        if (beforeDispatch) {
          await beforeDispatch();
          if (!override) checkGeneration(generation);
        }
        return await pool.sendMail(mail);
      } finally {
        pool.close();
      }
    }

    for (;;) {
      const generation = current;
      generation.loading ??= Promise.resolve().then(readConfig).then(config => {
        if (generation === current && config) generation.pool = createPool(config);
      }).catch(error => {
        generation.loading = undefined;
        if (generation === current) throw error;
      });
      await generation.loading;
      if (generation !== current) continue;
      if (!generation.pool) throw new Error("SMTP pool is misconfigured.");
      if (beforeDispatch) {
        await beforeDispatch();
        checkGeneration(generation);
      }
      return generation.pool.sendMail(mail);
    }
  }
  return { invalidate, send };
}
