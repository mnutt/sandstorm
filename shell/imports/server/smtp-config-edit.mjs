import { smtpSettings } from "./smtp-pool.mjs";
import { X509Certificate } from "node:crypto";

// Absent TLS fields are edits from older clients. An explicit auto mode or empty
// bundle removes the corresponding override.
export function smtpConfigEdit({ smtpTlsMode, caPem, ...config }) {
  const set = { ...config };
  const unset = [];
  if (smtpTlsMode === "") unset.push("secure");
  else if (smtpTlsMode === "implicit" || smtpTlsMode === "starttls") set.secure = smtpTlsMode === "implicit";
  else if (smtpTlsMode !== undefined) throw new Error("Invalid SMTP connection security.");

  if (caPem !== undefined) {
    if (Buffer.byteLength(caPem) > 65536) throw new Error("SMTP CA certificates exceed 64 KiB.");
    let remaining = caPem.trim();
    if (!remaining) unset.push("caPem");
    else {
      set.caPem = remaining;
      while (remaining) {
        const block = /^-----BEGIN CERTIFICATE-----\r?\n[A-Za-z0-9+/=\r\n]+\r?\n-----END CERTIFICATE-----/u.exec(remaining);
        if (!block) throw new Error("Expected PEM-encoded SMTP CA certificates.");
        try {
          const certificate = new X509Certificate(block[0]);
          const encoded = block[0].split(/\r?\n/).slice(1, -1).join("");
          if (certificate.raw.toString("base64") !== encoded) throw new Error();
        } catch {
          throw new Error("Invalid SMTP CA certificate.");
        }
        remaining = remaining.slice(block[0].length).trimStart();
      }
    }
  }
  return { set, unset };
}

export function smtpConfigUpdate({ set, unset }) {
  const update = { $set: Object.fromEntries(Object.entries(set).map(([k, v]) => ["value." + k, v])) };
  if (unset.length) update.$unset = Object.fromEntries(unset.map(k => ["value." + k, ""]));
  return update;
}

export function smtpTestConfig({ set, unset }, saved, mailUrl) {
  const draft = { ...set };
  for (const key of ["secure", "caPem"]) {
    if (!(key in draft) && !unset.includes(key) && saved?.[key] !== undefined) draft[key] = saved[key];
  }
  if (!draft.hostname) throw new Error("Enter an SMTP hostname.");
  const config = smtpSettings(draft, mailUrl);
  if (!config) throw new Error("Invalid SMTP relay configuration.");
  return config;
}
