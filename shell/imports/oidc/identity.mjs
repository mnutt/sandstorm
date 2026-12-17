import { createHash } from "node:crypto";

// Both shells use this index on the same users collection.
export function ensureOidcBindingIndex(users) {
  return users.createIndex({ "services.oidc.issuer": 1, "services.oidc.subject": 1 }, {
    name: "rust_oidc_identity",
    unique: true,
    partialFilterExpression: {
      type: "credential",
      "services.oidc.issuer": { $type: "string" },
      "services.oidc.subject": { $type: "string" },
    },
  });
}

export async function oidcServiceId(users, issuer, subject) {
  if (typeof issuer !== "string" || !issuer || typeof subject !== "string" || !subject) {
    throw new Error("Missing OIDC issuer or subject.");
  }

  const fields = { fields: { "services.oidc.id": 1 } };
  const bound = await users.findOneAsync({
    type: "credential", "services.oidc.issuer": issuer, "services.oidc.subject": subject,
  }, fields);
  if (bound) {
    const id = bound.services.oidc.id;
    if ((typeof id === "string" && id) || Number.isSafeInteger(id)) return id;
    throw new Error("Invalid bound OIDC service ID.");
  }

  // Keep the UTF-8 length prefix and digest identical to repository/oidc.rs.
  const digest = createHash("sha256").update(Buffer.byteLength(issuer) + ":" + issuer + subject);
  const id = "oidc-v1:" + digest.digest("hex");
  const occupant = await users.findOneAsync({ "services.oidc.id": id }, {
    fields: { type: 1, "services.oidc.issuer": 1, "services.oidc.subject": 1 },
  });
  if (occupant && (occupant.type !== "credential" || occupant.services.oidc.issuer !== issuer ||
      occupant.services.oidc.subject !== subject)) {
    throw new Error("This OIDC service ID belongs to another credential.");
  }

  return id;
}
