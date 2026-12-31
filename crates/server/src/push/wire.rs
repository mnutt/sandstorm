//! Single-record aes128gcm Web Push (RFC 8291) and VAPID (RFC 8292).
//! Only construct the request here. The shell's outbound transport owns DNS and TLS.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use ring::{
    aead, agreement, hkdf,
    rand::{SecureRandom, SystemRandom},
    signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING},
};
use serde_json::json;
use std::time::{SystemTime, UNIX_EPOCH};
type Result<T> = std::result::Result<T, ring::error::Unspecified>;
pub fn generate() -> Result<String> {
    Ok(B64.encode(
        EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())?
            .as_ref(),
    ))
}
pub fn key(encoded: &str) -> Result<EcdsaKeyPair> {
    let der = B64.decode(encoded).map_err(|_| ring::error::Unspecified)?;
    EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &der, &SystemRandom::new())
        .map_err(|_| ring::error::Unspecified)
}
pub fn public(k: &EcdsaKeyPair) -> String {
    B64.encode(k.public_key().as_ref())
}
pub fn authorization(k: &EcdsaKeyPair, aud: &str, origin: &str) -> Result<String> {
    let exp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ring::error::Unspecified)?
        .as_secs()
        + 3600;
    let sub = if origin.starts_with("https://") {
        format!("{origin}/")
    } else {
        "mailto:postmaster@localhost".into()
    };
    let message = format!(
        "{}.{}",
        B64.encode(br#"{"typ":"JWT","alg":"ES256"}"#),
        B64.encode(json!({"aud":aud,"exp":exp,"sub":sub}).to_string())
    );
    let sig = k.sign(&SystemRandom::new(), message.as_bytes())?;
    Ok(format!(
        "vapid t={message}.{}, k={}",
        B64.encode(sig.as_ref()),
        public(k)
    ))
}
struct Size(usize);
impl hkdf::KeyType for Size {
    fn len(&self) -> usize {
        self.0
    }
}
fn expand<const N: usize>(prk: &hkdf::Prk, info: &[&[u8]]) -> Result<[u8; N]> {
    let mut out = [0; N];
    prk.expand(info, Size(N))?.fill(&mut out)?;
    Ok(out)
}
pub fn encrypt(receiver: &[u8], auth: &[u8], payload: &[u8]) -> Result<Vec<u8>> {
    if auth.len() != 16 || payload.len() > 3993 {
        return Err(ring::error::Unspecified);
    }
    let rng = SystemRandom::new();
    let mut salt = [0; 16];
    rng.fill(&mut salt)?;
    let private = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng)?;
    let public = private.compute_public_key()?;
    let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, receiver);
    let ikm = agreement::agree_ephemeral(private, &peer, |secret| {
        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, auth).extract(secret);
        expand::<32>(&prk, &[b"WebPush: info\0", receiver, public.as_ref()])
    })??;
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, &salt).extract(&ikm);
    let cek = expand::<16>(&prk, &[b"Content-Encoding: aes128gcm\0"])?;
    let nonce = expand::<12>(&prk, &[b"Content-Encoding: nonce\0"])?;
    let cipher = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM, &cek)?);
    let mut record = payload.to_vec();
    record.push(2);
    cipher.seal_in_place_append_tag(
        aead::Nonce::assume_unique_for_key(nonce),
        aead::Aad::empty(),
        &mut record,
    )?;
    Ok([
        salt.as_slice(),
        &4096u32.to_be_bytes(),
        &[65],
        public.as_ref(),
        &record,
    ]
    .concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vapid_signs_the_provider_origin() {
        let k = key(&generate().unwrap()).unwrap();
        let header = authorization(&k, "https://push.example", "https://shell.example").unwrap();
        let (jwt, public_key) = header
            .strip_prefix("vapid t=")
            .unwrap()
            .split_once(", k=")
            .unwrap();
        let (message, signature) = jwt.rsplit_once('.').unwrap();
        let verifier = ring::signature::UnparsedPublicKey::new(
            &ring::signature::ECDSA_P256_SHA256_FIXED,
            B64.decode(public_key).unwrap(),
        );
        verifier
            .verify(message.as_bytes(), &B64.decode(signature).unwrap())
            .unwrap();
        let claims: serde_json::Value =
            serde_json::from_slice(&B64.decode(message.split_once('.').unwrap().1).unwrap())
                .unwrap();
        assert_eq!(claims["aud"], "https://push.example");
        assert_eq!(claims["sub"], "https://shell.example/");
    }

    #[test]
    fn browser_can_read_single_record() {
        let receiver =
            agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &SystemRandom::new())
                .unwrap();
        let public = receiver.compute_public_key().unwrap();
        let auth = [17; 16];
        let mut data = encrypt(public.as_ref(), &auth, b"hello").unwrap();
        assert_eq!(&data[16..21], &[0, 0, 16, 0, 65]);
        let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, &data[21..86]);
        let ikm = agreement::agree_ephemeral(receiver, &peer, |secret| {
            let key = hkdf::Salt::new(hkdf::HKDF_SHA256, &auth).extract(secret);
            expand::<32>(&key, &[b"WebPush: info\0", public.as_ref(), &data[21..86]])
        })
        .unwrap()
        .unwrap();
        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, &data[..16]).extract(&ikm);
        let key = expand::<16>(&prk, &[b"Content-Encoding: aes128gcm\0"]).unwrap();
        let nonce = expand::<12>(&prk, &[b"Content-Encoding: nonce\0"]).unwrap();
        let cipher =
            aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM, &key).unwrap());
        let plain = cipher
            .open_in_place(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::empty(),
                &mut data[86..],
            )
            .unwrap();
        assert_eq!(plain, b"hello\x02");
    }
}
