//! Sending Web Push from the native program: the VAPID key pair (RFC 8292),
//! payload encryption (RFC 8291, `aes128gcm`, RFC 8188) and the POST to each
//! browser's push service. What to send, retries and expired subscriptions
//! are the core's (`keelson_core::push`); this file is only the crypto and
//! the network, with `ring` (already used for TLS), so the Cloudflare
//! Worker build carries none of it.
use keelson_core::push::{self, Due, Outcome};
use keelson_core::Connection;
use ring::rand::{SecureRandom, SystemRandom};
use ring::{aead, agreement, hkdf, signature};

/// Makes the server's VAPID key pair once, on the first start; the first one stays.
pub fn ensure_keys(db: &Connection) -> Result<(), String> {
    push::ensure(db)?;
    if push::public_key(db).is_some() {
        return Ok(());
    }
    let rng = SystemRandom::new();
    let pkcs8 = signature::EcdsaKeyPair::generate_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, &rng).map_err(|_| "could not make the push key".to_string())?;
    let kp = signature::EcdsaKeyPair::from_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).map_err(|_| "could not read the push key".to_string())?;
    push::store_keys(db, signature::KeyPair::public_key(&kp).as_ref(), pkcs8.as_ref())
}

struct Len(usize);
impl hkdf::KeyType for Len {
    fn len(&self) -> usize {
        self.0
    }
}

fn hkdf(salt: &[u8], ikm: &[u8], info: &[u8], len: usize) -> Vec<u8> {
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(ikm);
    let mut out = vec![0u8; len];
    // lengths here are 12, 16 and 32 bytes, far under HKDF's limit
    prk.expand(&[info], Len(len)).and_then(|okm| okm.fill(&mut out)).expect("hkdf length");
    out
}

/// The content-encryption key and nonce of RFC 8291 §3.4, from the ECDH secret.
fn keys(ecdh: &[u8], auth: &[u8], ua_public: &[u8], as_public: &[u8], salt: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut key_info = b"WebPush: info\0".to_vec();
    key_info.extend_from_slice(ua_public);
    key_info.extend_from_slice(as_public);
    let ikm = hkdf(auth, ecdh, &key_info, 32);
    (hkdf(salt, &ikm, b"Content-Encoding: aes128gcm\0", 16), hkdf(salt, &ikm, b"Content-Encoding: nonce\0", 12))
}

/// Encrypts `payload` for one subscription (`p256dh`: the browser's public
/// key, 65 bytes; `auth`: its 16-byte secret) as an `aes128gcm` body.
pub fn encrypt(p256dh: &[u8], auth: &[u8], payload: &[u8]) -> Result<Vec<u8>, String> {
    let rng = SystemRandom::new();
    let eph = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng).map_err(|_| "no random source")?;
    let as_public = eph.compute_public_key().map_err(|_| "key")?.as_ref().to_vec();
    let ecdh = agreement::agree_ephemeral(eph, &agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, p256dh), |s| s.to_vec()).map_err(|_| "the subscription's key is not a P-256 point".to_string())?;
    let mut salt = [0u8; 16];
    rng.fill(&mut salt).map_err(|_| "no random source")?;
    let (cek, nonce) = keys(&ecdh, auth, p256dh, &as_public, &salt);
    let key = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM, &cek).map_err(|_| "key")?);
    let mut data = payload.to_vec();
    data.push(2); // padding delimiter of the last (only) record
    key.seal_in_place_append_tag(aead::Nonce::try_assume_unique_for_key(&nonce).map_err(|_| "nonce")?, aead::Aad::empty(), &mut data).map_err(|_| "encrypt")?;
    let mut body = salt.to_vec();
    body.extend_from_slice(&4096u32.to_be_bytes());
    body.push(as_public.len() as u8);
    body.extend_from_slice(&as_public);
    body.extend_from_slice(&data);
    Ok(body)
}

/// `Authorization: vapid t=<JWT>, k=<public key>` for a push to `endpoint`.
pub fn vapid(private_pkcs8: &[u8], public_b64: &str, endpoint: &str, subject: &str, now_secs: u64) -> Result<String, String> {
    let origin = endpoint.splitn(4, '/').take(3).collect::<Vec<_>>().join("/");
    let header = push::b64url(br#"{"typ":"JWT","alg":"ES256"}"#);
    let claims = push::b64url(serde_json::json!({"aud": origin, "exp": now_secs + 12 * 3600, "sub": subject}).to_string().as_bytes());
    let signing = format!("{}.{}", header, claims);
    let rng = SystemRandom::new();
    let kp = signature::EcdsaKeyPair::from_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, private_pkcs8, &rng).map_err(|_| "the push key cannot be read".to_string())?;
    let sig = kp.sign(&rng, signing.as_bytes()).map_err(|_| "could not sign".to_string())?;
    Ok(format!("vapid t={}.{}, k={}", signing, push::b64url(sig.as_ref()), public_b64))
}

/// Who the push services may contact about this server: KEELSON_PUSH_SUBJECT
/// (`mailto:` or `https:`), else the public address, else the project's.
fn subject() -> String {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    env("KEELSON_PUSH_SUBJECT").or_else(|| env("KEELSON_PUBLIC_URL").filter(|u| u.starts_with("https://"))).unwrap_or_else(|| "https://keelson.ossmalaysia.com".to_string())
}

/// Posts one push; answers the status code and body, or why there was none.
pub trait Transport {
    fn post(&self, url: &str, headers: &[(&str, String)], body: &[u8]) -> Result<(u16, String), String>;
}

/// The real network.
pub struct Http;
impl Transport for Http {
    fn post(&self, url: &str, headers: &[(&str, String)], body: &[u8]) -> Result<(u16, String), String> {
        // short timeouts, and never a redirect: a push goes only to the address that was checked
        let agent = ureq::AgentBuilder::new().timeout_connect(std::time::Duration::from_secs(5)).timeout(std::time::Duration::from_secs(10)).redirects(0).build();
        let mut req = agent.post(url);
        for (k, v) in headers {
            req = req.set(k, v);
        }
        match req.send_bytes(body) {
            Ok(r) => Ok((r.status(), String::new())),
            Err(ureq::Error::Status(code, r)) => Ok((code, r.into_string().unwrap_or_default())),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// Sends what is due, a slice at a time. `lock`: the process's write lock,
/// held only while the database is read and written, never during a send.
#[cfg(test)]
pub fn deliver(db: &Connection, transport: &dyn Transport, lock: Option<&std::sync::Mutex<()>>) -> usize {
    deliver_for(db, transport, lock, BUDGET_MS)
}

/// One pass sends for about this long at most; what is left waits for the next.
pub const BUDGET_MS: u64 = 5_000;

/// `deliver`, sending only while `budget_ms` has not passed. Each push is
/// claimed (`push::claim`) just before it is sent, so another runner on the
/// same database never sends it too, and nothing waits on a pass's sends.
pub fn deliver_for(db: &Connection, transport: &dyn Transport, lock: Option<&std::sync::Mutex<()>>, budget_ms: u64) -> usize {
    let started = keelson_core::unix_millis();
    let guard = || lock.map(|l| l.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    let (due, key, public) = {
        let _w = guard();
        let due = push::due(db, push::SEND_SLICE);
        (due, push::private_key(db), push::public_key(db))
    };
    let (Some(key), Some(public)) = (key, public) else { return 0 };
    let sub = subject();
    let now = keelson_core::unix_millis() / 1000;
    let mut n = 0;
    for d in due {
        if keelson_core::unix_millis().saturating_sub(started) > budget_ms {
            break;
        }
        if !{
            let _w = guard();
            push::claim(db, &d)
        } {
            continue;
        }
        let outcome = send_one(transport, &d, &key, &public, &sub, now);
        let _w = guard();
        push::delivered(db, &d, outcome);
        n += 1;
    }
    n
}

fn send_one(transport: &dyn Transport, d: &Due, key: &[u8], public: &str, sub: &str, now: u64) -> Outcome {
    // checked again as it is sent: only an address that is its own normalized, allowed form
    if push::normalize_endpoint(&d.endpoint).as_deref() != Some(d.endpoint.as_str()) {
        return Outcome::Failed("the endpoint is not a browser push service".to_string());
    }
    let body = match encrypt(&d.p256dh, &d.auth, &d.payload) {
        Ok(b) => b,
        Err(e) => return Outcome::Failed(e),
    };
    let auth = match vapid(key, public, &d.endpoint, sub, now) {
        Ok(a) => a,
        Err(e) => return Outcome::Failed(e),
    };
    let headers = [("Authorization", auth), ("Content-Encoding", "aes128gcm".to_string()), ("Content-Type", "application/octet-stream".to_string()), ("TTL", "86400".to_string()), ("Urgency", "normal".to_string())];
    match transport.post(&d.endpoint, &headers, &body) {
        Ok((status, text)) => push::outcome_of(status, &text),
        Err(e) => Outcome::Retry(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The browser's side of RFC 8291: decrypts what `encrypt` made.
    fn decrypt(ua_private: agreement::EphemeralPrivateKey, ua_public: &[u8], auth: &[u8], body: &[u8]) -> Vec<u8> {
        let salt = &body[..16];
        assert_eq!(u32::from_be_bytes(body[16..20].try_into().unwrap()), 4096);
        let idlen = body[20] as usize;
        let as_public = &body[21..21 + idlen];
        let ecdh = agreement::agree_ephemeral(ua_private, &agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, as_public), |s| s.to_vec()).unwrap();
        let (cek, nonce) = keys(&ecdh, auth, ua_public, as_public, salt);
        let key = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM, &cek).unwrap());
        let mut data = body[21 + idlen..].to_vec();
        let plain = key.open_in_place(aead::Nonce::try_assume_unique_for_key(&nonce).unwrap(), aead::Aad::empty(), &mut data).unwrap();
        assert_eq!(plain.last(), Some(&2), "the last record's delimiter");
        plain[..plain.len() - 1].to_vec()
    }

    #[test]
    fn a_payload_is_encrypted_so_only_the_subscription_reads_it() {
        let rng = SystemRandom::new();
        let ua = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng).unwrap();
        let ua_public = ua.compute_public_key().unwrap().as_ref().to_vec();
        let auth = [7u8; 16];
        let body = encrypt(&ua_public, &auth, br#"{"title":"Hi"}"#).unwrap();
        assert_eq!(decrypt(ua, &ua_public, &auth, &body), br#"{"title":"Hi"}"#);
        assert!(encrypt(&[4u8; 65], &auth, b"x").is_err(), "not a point on the curve");
    }

    #[test]
    fn the_vapid_token_is_signed_by_the_servers_key_for_the_push_service() {
        let db = crate::backends::open(":memory:").unwrap();
        ensure_keys(&db).unwrap();
        let public = push::public_key(&db).unwrap();
        ensure_keys(&db).unwrap();
        assert_eq!(push::public_key(&db).unwrap(), public, "made once");
        let h = vapid(&push::private_key(&db).unwrap(), &public, "https://fcm.googleapis.com/fcm/send/abc", "mailto:ops@example.com", 1_000).unwrap();
        let t = h.strip_prefix("vapid t=").unwrap().split(", k=").collect::<Vec<_>>();
        assert_eq!(t[1], public);
        let parts: Vec<&str> = t[0].split('.').collect();
        let claims: serde_json::Value = serde_json::from_slice(&push::b64url_decode(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["aud"], "https://fcm.googleapis.com");
        assert_eq!(claims["exp"], 1_000 + 12 * 3600);
        let key = signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, push::b64url_decode(&public).unwrap());
        assert!(key.verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &push::b64url_decode(parts[2]).unwrap()).is_ok());
    }
}
