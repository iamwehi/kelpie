//! Web Push message encryption (RFC 8291, `aes128gcm` content coding from RFC 8188) and VAPID
//! (RFC 8292), on the RustCrypto crates the SSH stack already uses (`docs/VERIFY.md` §5).

use aes_gcm::{Aes128Gcm, KeyInit, aead::Aead};
use base64ct::{Base64UrlUnpadded, Encoding};
use hkdf::Hkdf;
use p256::{
    PublicKey, SecretKey,
    ecdsa::{Signature, SigningKey, signature::Signer},
    elliptic_curve::sec1::ToSec1Point,
};
use sha2::Sha256;

/// Largest plaintext that fits the single 4096-byte record UnifiedPush decrypters accept
/// (4096 − 86 header bytes − 16 tag bytes − 1 padding delimiter).
pub(crate) const MAX_PLAINTEXT: usize = 3993;
/// Record size announced in the header: one record carries the whole message.
const RECORD_SIZE: u32 = 4096;
/// Length of an uncompressed P-256 point.
const POINT_LEN: usize = 65;

/// Errors with a subscription's keys or a message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum WebPushError {
    #[error("p256dh is not an uncompressed P-256 public key (base64url)")]
    PublicKey,
    #[error("auth is not a 16-byte secret (base64url)")]
    Auth,
    #[error("the message is empty or longer than {MAX_PLAINTEXT} bytes")]
    Length,
}

/// The receiving device's keys from its subscription.
#[derive(Debug, Clone)]
pub(crate) struct DeviceKeys {
    public: PublicKey,
    public_bytes: [u8; POINT_LEN],
    auth: [u8; 16],
}

impl DeviceKeys {
    /// Parses `p256dh` (uncompressed point) and `auth` (16 bytes), both base64url; padding is
    /// tolerated.
    pub(crate) fn parse(p256dh: &str, auth: &str) -> Result<Self, WebPushError> {
        let public_bytes: [u8; POINT_LEN] = decode(p256dh)
            .and_then(|b| b.try_into().ok())
            .filter(|b: &[u8; POINT_LEN]| b[0] == 4)
            .ok_or(WebPushError::PublicKey)?;
        let public =
            PublicKey::from_sec1_bytes(&public_bytes).map_err(|_| WebPushError::PublicKey)?;
        let auth = decode(auth)
            .and_then(|b| b.try_into().ok())
            .ok_or(WebPushError::Auth)?;
        Ok(Self {
            public,
            public_bytes,
            auth,
        })
    }
}

/// Base64url, with or without padding.
fn decode(text: &str) -> Option<Vec<u8>> {
    Base64UrlUnpadded::decode_vec(text.trim_end_matches('=')).ok()
}

pub(crate) fn encode(bytes: &[u8]) -> String {
    Base64UrlUnpadded::encode_string(bytes)
}

/// A fresh random P-256 secret key.
fn random_secret() -> SecretKey {
    loop {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).expect("the system random number generator works");
        // Fails only for zero or values above the group order (about 2^-32).
        if let Ok(key) = SecretKey::from_slice(&bytes) {
            return key;
        }
    }
}

fn uncompressed(key: &PublicKey) -> [u8; POINT_LEN] {
    key.to_sec1_point(false)
        .as_bytes()
        .try_into()
        .expect("uncompressed P-256 points are 65 bytes")
}

/// Encrypts `plaintext` for `device`: the request body, to send with
/// `Content-Encoding: aes128gcm`.
pub(crate) fn encrypt(plaintext: &[u8], device: &DeviceKeys) -> Result<Vec<u8>, WebPushError> {
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).expect("the system random number generator works");
    encrypt_with(plaintext, device, &random_secret(), salt)
}

/// [`encrypt`] with a given sender key and salt (for the RFC's test vector).
fn encrypt_with(
    plaintext: &[u8],
    device: &DeviceKeys,
    sender: &SecretKey,
    salt: [u8; 16],
) -> Result<Vec<u8>, WebPushError> {
    if plaintext.is_empty() || plaintext.len() > MAX_PLAINTEXT {
        return Err(WebPushError::Length);
    }
    let sender_public = uncompressed(&sender.public_key());
    let shared = p256::ecdh::diffie_hellman(sender.to_nonzero_scalar(), device.public.as_affine());

    // RFC 8291 §3.4: combine the ECDH secret with the auth secret.
    let mut info = Vec::with_capacity(14 + 2 * POINT_LEN);
    info.extend_from_slice(b"WebPush: info\0");
    info.extend_from_slice(&device.public_bytes);
    info.extend_from_slice(&sender_public);
    let mut ikm = [0u8; 32];
    Hkdf::<Sha256>::new(Some(&device.auth), shared.raw_secret_bytes())
        .expand(&info, &mut ikm)
        .expect("32 bytes is a valid HKDF length");

    // RFC 8188 §2.2–2.3: content encryption key and nonce.
    let prk = Hkdf::<Sha256>::new(Some(&salt), &ikm);
    let mut key = [0u8; 16];
    let mut nonce = [0u8; 12];
    prk.expand(b"Content-Encoding: aes128gcm\0", &mut key)
        .expect("16 bytes is a valid HKDF length");
    prk.expand(b"Content-Encoding: nonce\0", &mut nonce)
        .expect("12 bytes is a valid HKDF length");

    // A single, last record: the plaintext followed by the 0x02 delimiter, no padding.
    let mut record = Vec::with_capacity(plaintext.len() + 1);
    record.extend_from_slice(plaintext);
    record.push(2);
    let cipher = Aes128Gcm::new_from_slice(&key).expect("16-byte key");
    let ciphertext = cipher
        .encrypt(&nonce.into(), record.as_slice())
        .expect("AES-GCM encryption of a short message cannot fail");

    let mut body = Vec::with_capacity(16 + 4 + 1 + POINT_LEN + ciphertext.len());
    body.extend_from_slice(&salt);
    body.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    body.push(POINT_LEN as u8);
    body.extend_from_slice(&sender_public);
    body.extend_from_slice(&ciphertext);
    Ok(body)
}

/// The bridge's VAPID key pair (RFC 8292), which identifies it to push services.
#[derive(Clone)]
pub(crate) struct Vapid {
    key: SecretKey,
    public: String,
}

impl std::fmt::Debug for Vapid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Vapid")
            .field("public", &self.public)
            .finish_non_exhaustive()
    }
}

impl Vapid {
    pub(crate) fn generate() -> Self {
        Self::from_secret(random_secret())
    }

    /// The private key as saved by [`Vapid::to_text`].
    pub(crate) fn from_text(text: &str) -> Option<Self> {
        let bytes = zeroize::Zeroizing::new(decode(text)?);
        SecretKey::from_slice(&bytes).ok().map(Self::from_secret)
    }

    fn from_secret(key: SecretKey) -> Self {
        let public = encode(&uncompressed(&key.public_key()));
        Self { key, public }
    }

    /// The private key, base64url.
    pub(crate) fn to_text(&self) -> zeroize::Zeroizing<String> {
        zeroize::Zeroizing::new(encode(&self.key.to_bytes()))
    }

    /// The public key as the app passes it to `UnifiedPush.register` (uncompressed point,
    /// base64url without padding).
    pub(crate) fn public_key(&self) -> &str {
        &self.public
    }

    /// The `Authorization` header for a push to a service at `audience` (the endpoint's origin,
    /// `https://host[:port]`), valid until `expires` (Unix seconds).
    pub(crate) fn authorization(
        &self,
        audience: &str,
        expires: u64,
        contact: Option<&str>,
    ) -> String {
        let header = encode(br#"{"typ":"JWT","alg":"ES256"}"#);
        let mut claims = serde_json::json!({ "aud": audience, "exp": expires });
        if let Some(contact) = contact {
            claims["sub"] = contact.into();
        }
        let claims = encode(claims.to_string().as_bytes());
        let signing_input = format!("{header}.{claims}");
        let signature: Signature = SigningKey::from(&self.key).sign(signing_input.as_bytes());
        format!(
            "vapid t={signing_input}.{}, k={}",
            encode(&signature.to_bytes()),
            self.public
        )
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use p256::ecdsa::{VerifyingKey, signature::Verifier};

    use super::*;

    /// Decrypts a body made by [`encrypt`] (single record), with the device's private key.
    pub(crate) fn decrypt(body: &[u8], device_secret: &SecretKey, auth: &[u8; 16]) -> Vec<u8> {
        let salt = &body[..16];
        assert_eq!(&body[16..20], &RECORD_SIZE.to_be_bytes());
        assert_eq!(usize::from(body[20]), POINT_LEN);
        let sender = PublicKey::from_sec1_bytes(&body[21..21 + POINT_LEN]).unwrap();
        let shared =
            p256::ecdh::diffie_hellman(device_secret.to_nonzero_scalar(), sender.as_affine());
        let mut info = b"WebPush: info\0".to_vec();
        info.extend_from_slice(&uncompressed(&device_secret.public_key()));
        info.extend_from_slice(&body[21..21 + POINT_LEN]);
        let mut ikm = [0u8; 32];
        Hkdf::<Sha256>::new(Some(auth), shared.raw_secret_bytes())
            .expand(&info, &mut ikm)
            .unwrap();
        let prk = Hkdf::<Sha256>::new(Some(salt), &ikm);
        let (mut key, mut nonce) = ([0u8; 16], [0u8; 12]);
        prk.expand(b"Content-Encoding: aes128gcm\0", &mut key)
            .unwrap();
        prk.expand(b"Content-Encoding: nonce\0", &mut nonce)
            .unwrap();
        let mut record = Aes128Gcm::new_from_slice(&key)
            .unwrap()
            .decrypt(&nonce.into(), &body[21 + POINT_LEN..])
            .unwrap();
        assert_eq!(record.pop(), Some(2), "last-record delimiter");
        record
    }

    /// A device key pair and auth secret, as a subscription would carry them.
    pub(crate) fn device() -> (SecretKey, String, [u8; 16]) {
        let secret = random_secret();
        let mut auth = [0u8; 16];
        getrandom::fill(&mut auth).unwrap();
        let public = encode(&uncompressed(&secret.public_key()));
        (secret, public, auth)
    }

    /// RFC 8291 Appendix A (also checked with Python `cryptography`, an independent
    /// implementation).
    #[test]
    fn matches_the_rfc_8291_test_vector() {
        let sender =
            SecretKey::from_slice(&decode("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw").unwrap())
                .unwrap();
        let device = DeviceKeys::parse(
            "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4",
            "BTBZMqHH6r4Tts7J_aSIgg",
        )
        .unwrap();
        let salt: [u8; 16] = decode("DGv6ra1nlYgDCS1FRnbzlw")
            .unwrap()
            .try_into()
            .unwrap();
        let body = encrypt_with(
            b"When I grow up, I want to be a watermelon",
            &device,
            &sender,
            salt,
        )
        .unwrap();
        assert_eq!(
            encode(&body),
            "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPTpK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN"
        );
    }

    #[test]
    fn round_trips_with_random_keys_up_to_the_size_limit() {
        let (secret, public, auth) = device();
        let keys = DeviceKeys::parse(&public, &encode(&auth)).unwrap();
        for len in [1, 100, MAX_PLAINTEXT] {
            let message = vec![b'x'; len];
            let body = encrypt(&message, &keys).unwrap();
            assert!(body.len() <= RECORD_SIZE as usize, "{len}: {}", body.len());
            assert_eq!(decrypt(&body, &secret, &auth), message);
        }
        assert_eq!(encrypt(b"", &keys), Err(WebPushError::Length));
        assert_eq!(
            encrypt(&vec![0; MAX_PLAINTEXT + 1], &keys),
            Err(WebPushError::Length)
        );
    }

    #[test]
    fn rejects_malformed_subscription_keys() {
        let (_, public, auth) = device();
        let auth = encode(&auth);
        assert!(DeviceKeys::parse(&format!("{public}=="), &format!("{auth}==")).is_ok());
        let compressed = encode(random_secret().public_key().to_sec1_point(true).as_bytes());
        for bad in ["", "not base64!", &compressed, &encode(&[4u8; 65])] {
            assert_eq!(
                DeviceKeys::parse(bad, &auth).unwrap_err(),
                WebPushError::PublicKey,
                "{bad}"
            );
        }
        assert_eq!(
            DeviceKeys::parse(&public, &encode(&[0; 8])).unwrap_err(),
            WebPushError::Auth
        );
    }

    #[test]
    fn vapid_tokens_verify_with_the_announced_key() {
        let vapid = Vapid::generate();
        assert_eq!(
            vapid.public_key().len(),
            87,
            "UnifiedPush's VAPID format check"
        );
        let again = Vapid::from_text(&vapid.to_text()).unwrap();
        assert_eq!(again.public_key(), vapid.public_key());

        let header =
            vapid.authorization("https://push.example", 1_700_000_000, Some("mailto:a@b.c"));
        let rest = header.strip_prefix("vapid t=").unwrap();
        let (token, key) = rest.split_once(", k=").unwrap();
        assert_eq!(key, vapid.public_key());
        let mut parts = token.split('.');
        let (h, c, s) = (
            parts.next().unwrap(),
            parts.next().unwrap(),
            parts.next().unwrap(),
        );
        let claims: serde_json::Value = serde_json::from_slice(&decode(c).unwrap()).unwrap();
        assert_eq!(
            claims,
            serde_json::json!({"aud": "https://push.example", "exp": 1_700_000_000, "sub": "mailto:a@b.c"})
        );
        let header_json: serde_json::Value = serde_json::from_slice(&decode(h).unwrap()).unwrap();
        assert_eq!(header_json["alg"], "ES256");
        let verifying = VerifyingKey::from_sec1_bytes(&decode(key).unwrap()).unwrap();
        let signature = Signature::from_slice(&decode(s).unwrap()).unwrap();
        verifying
            .verify(format!("{h}.{c}").as_bytes(), &signature)
            .unwrap();

        let anonymous = vapid.authorization("https://push.example", 1, None);
        let token = anonymous
            .strip_prefix("vapid t=")
            .unwrap()
            .split('.')
            .nth(1)
            .unwrap();
        let claims: serde_json::Value = serde_json::from_slice(&decode(token).unwrap()).unwrap();
        assert!(claims.get("sub").is_none());
        assert!(Vapid::from_text("short").is_none());
    }
}
