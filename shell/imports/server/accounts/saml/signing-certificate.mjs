import { createPrivateKey, X509Certificate } from "node:crypto";

const redirectFields = ["SAMLRequest", "SAMLResponse", "RelayState", "Signature", "SigAlg"];

export function nativeLogoutEndpoint(value) {
  try {
    const url = new URL(value);
    return url.protocol === "https:" && !url.username && !url.password &&
        !url.href.includes("#") && !redirectFields.some(field => url.searchParams.has(field));
  } catch {
    return false;
  }
}

function integer(component) {
  return BigInt("0x" + Buffer.from(component, "base64url").toString("hex"));
}

// ring accepts two-prime RSA keys with equally sized primes in 512-bit
// increments, and restricts the modulus and the public exponent.
export function signingCertificate(pair) {
  if (typeof pair?.privateKey !== "string" || typeof pair.certificate !== "string") return;
  try {
    const key = createPrivateKey(pair.privateKey);
    const certificate = new X509Certificate(pair.certificate);
    if (key.asymmetricKeyType !== "rsa" || !certificate.checkPrivateKey(key)) return;
    const { modulusLength, publicExponent } = key.asymmetricKeyDetails;
    if (modulusLength < 2047 || modulusLength > 4096 ||
        publicExponent < 65537n || publicExponent >= (1n << 33n)) return;
    const { n, p, q } = key.export({ format: "jwk" });
    const firstPrime = integer(p);
    const secondPrime = integer(q);
    const primeBits = Math.ceil(modulusLength / 2);
    if (primeBits % 512 === 0 &&
        firstPrime.toString(2).length === primeBits &&
        secondPrime.toString(2).length === primeBits &&
        firstPrime * secondPrime === integer(n)) return certificate.toString();
  } catch {
    // The legacy service can still publish its metadata.
  }
}
