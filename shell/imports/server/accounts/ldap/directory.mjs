import { AndFilter, Client, EqualityFilter, FilterParser } from "ldapts";
import Crypto from "node:crypto";

const digest = value => Crypto.createHash("sha256").update(value).digest("hex");
export function directoryIdentity(config, dn) {
  const namespace = config.ldapNamespace || digest(config.ldapUrl + "\0" + (config.ldapBase || ""));
  return { namespace, dn, id: "v1:" + digest(namespace + "\0" + dn) };
}

export function storedAttributes(entry) {
  return Object.fromEntries(Object.entries(entry).filter(([key]) => {
    const name = key.split(";", 1)[0].toLowerCase();
    return name !== "dn" && name !== "userpassword";
  }));
}

export async function lookupDirectory(options, config) {
  const searchOnly = Object.hasOwn(options, "searchUsername");
  const value = searchOnly ? options.searchUsername : options.username;
  if (!value || (!searchOnly && !options.ldapPass)) {
    return { error: new Error("Missing LDAP credentials.") };
  }
  if (typeof config.ldapUrl !== "string" || !config.ldapUrl.startsWith("ldaps://") ||
      !config.ldapSearchBindDn?.trim() || !config.ldapSearchBindPassword) {
    return { error: new Error("LDAPS and search account credentials are required.") };
  }
  const attribute = options.searchUsernameField || config.ldapSearchUsername;
  if (!attribute || !/^[a-zA-Z0-9.;-]+$/.test(attribute)) {
    return { error: new Error("Invalid LDAP search attribute.") };
  }
  const deadline = 10000;
  const controller = new AbortController();
  const client = new Client({
    url: config.ldapUrl,
    timeout: deadline, connectTimeout: deadline,
    ...(config.ldapCaCert
      ? { tlsOptions: { ca: config.ldapCaCert } } : {}),
  });
  const lookup = async () => {
    try {
      await client.bind(config.ldapSearchBindDn, config.ldapSearchBindPassword);
      controller.signal.throwIfAborted();
      const filter = new AndFilter({ filters: [
        FilterParser.parseString(config.ldapFilter || "(objectclass=*)"),
        new EqualityFilter({ attribute, value }),
      ] });
      const { searchEntries } = await client.search(config.ldapBase, {
        scope: "sub", sizeLimit: 1, filter,
        ...(searchOnly ? { attributes: [config.quotaLdapAttribute] } : {}),
      });
      controller.signal.throwIfAborted();
      const entry = searchEntries[0];
      if (!entry?.dn) return { emptySearch: true };
      if (!searchOnly) await client.bind(entry.dn, options.ldapPass);
      return { dn: entry.dn, identity: directoryIdentity(config, entry.dn),
        searchResults: storedAttributes(entry) };
    } finally {
      await client.unbind().catch(() => {});
    }
  };
  let timer;
  try {
    return await Promise.race([lookup(), new Promise((_, reject) => {
      timer = setTimeout(() => {
        const error = new Error("LDAP lookup timed out.");
        controller.abort(error);
        void client.unbind().catch(() => {});
        reject(error);
      }, deadline);
    })]);
  } catch (error) {
    return { error };
  } finally {
    clearTimeout(timer);
  }
}
