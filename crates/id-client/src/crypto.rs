use std::collections::BTreeMap;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use hkdf::Hkdf;
use p256::ecdh::EphemeralSecret;
use p256::{PublicKey, Sec1Point};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

use crate::error::{IdError, Result};

const HKDF_SALT_APP: &[u8] = b"songjian.id.v1";
const HKDF_SALT_RECOVERY: &[u8] = b"songjian.id.recovery.v1";
const HKDF_INFO_RECOVERY_AUTH: &[u8] = b"songjian.id.recovery.auth.v1";
const HKDF_INFO_RECOVERY_WRAP: &[u8] = b"songjian.id.recovery.wrap.v1";
const HKDF_INFO_PASSKEY_WRAP: &[u8] = b"songjian.id.mvk-wrap.v1";
const HKDF_SALT_ECDH: &[u8] = b"songjian.id.ecdh.v1";

pub const RECOVERY_WRAP_AAD: &str = "mvk-wrap:v1:recovery";

/// Base64url without padding encode.
pub fn b64url_encode(data: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(data)
}

/// Base64url without padding decode (also tolerates standard base64/padding if needed).
pub fn b64url_decode(input: &str) -> Result<Vec<u8>> {
    let trimmed = input.trim();
    URL_SAFE_NO_PAD
        .decode(trimmed)
        .or_else(|_| STANDARD.decode(trimmed))
        .map_err(|e| IdError::Crypto(format!("invalid base64url: {e}")))
}

/// Fills buffer with OS cryptographically secure random bytes.
pub fn random_bytes(buf: &mut [u8]) -> Result<()> {
    getrandom::fill(buf).map_err(|e| IdError::Crypto(format!("getrandom failed: {e}")))
}

/// Generates a random 32-byte key/token.
pub fn random_key32() -> Result<[u8; 32]> {
    let mut key = [0u8; 32];
    random_bytes(&mut key)?;
    Ok(key)
}

/// Generates PKCE `(verifier, challenge)` using S256.
pub fn generate_pkce() -> Result<(String, String)> {
    let mut raw = [0u8; 32];
    random_bytes(&mut raw)?;
    let verifier = b64url_encode(&raw);
    raw.zeroize();
    let challenge = pkce_challenge(&verifier);
    Ok((verifier, challenge))
}

/// Computes S256 code challenge from a PKCE verifier.
pub fn pkce_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    b64url_encode(&digest)
}

/// Generates a random URL-safe state or nonce token.
pub fn random_token(num_bytes: usize) -> Result<String> {
    let mut buf = vec![0u8; num_bytes];
    random_bytes(&mut buf)?;
    let tok = b64url_encode(&buf);
    buf.zeroize();
    Ok(tok)
}

/// Normalizes a device user code (uppercase, dashes removed, trimmed).
pub fn normalize_user_code(input: &str) -> String {
    input
        .trim()
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// Parses a recovery key string (`SJ-...` / `RK-...` / raw RFC 4648 Base32) into 20 raw bytes.
pub fn parse_recovery_key(input: &str) -> Result<[u8; 20]> {
    let mut upper = input.trim().to_ascii_uppercase();
    for prefix in ["SJ-", "RK-", "ID-"] {
        if let Some(rest) = upper.strip_prefix(prefix) {
            upper = rest.to_string();
            break;
        }
    }
    let clean: String = upper
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-' && *c != '=')
        .collect();

    let clean = if clean.len() == 34
        && (clean.starts_with("SJ") || clean.starts_with("RK") || clean.starts_with("ID"))
    {
        &clean[2..]
    } else {
        clean.as_str()
    };

    let bytes = base32_decode_nopad(clean)?;
    if bytes.len() != 20 {
        return Err(IdError::Crypto(format!(
            "invalid recovery key length: expected 20 bytes, got {}",
            bytes.len()
        )));
    }
    let mut out = [0u8; 20];
    out.copy_from_slice(&bytes);
    Ok(out)
}

/// Formats 20 recovery secret bytes into `SJ-XXXX-...` display string.
pub fn format_recovery_key(secret: &[u8; 20]) -> String {
    let encoded = base32_encode_nopad(secret);
    let mut out = String::from("SJ");
    for chunk in encoded.as_bytes().chunks(4) {
        out.push('-');
        out.push_str(std::str::from_utf8(chunk).unwrap_or_default());
    }
    out
}

fn base32_encode_nopad(data: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::with_capacity((data.len() * 8).div_ceil(5));
    let mut buffer: u32 = 0;
    let mut bits_left: u8 = 0;
    for &b in data {
        buffer = (buffer << 8) | u32::from(b);
        bits_left += 8;
        while bits_left >= 5 {
            bits_left -= 5;
            let idx = ((buffer >> bits_left) & 0x1f) as usize;
            out.push(ALPHABET[idx] as char);
        }
    }
    if bits_left > 0 {
        let idx = ((buffer << (5 - bits_left)) & 0x1f) as usize;
        out.push(ALPHABET[idx] as char);
    }
    out
}

fn base32_decode_nopad(input: &str) -> Result<Vec<u8>> {
    if input.is_empty() {
        return Err(IdError::Crypto("empty base32 input".into()));
    }
    let mut out = Vec::with_capacity((input.len() * 5) / 8);
    let mut buffer: u32 = 0;
    let mut bits_left: u8 = 0;
    for b in input.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'2'..=b'7' => b - b'2' + 26,
            _ => {
                return Err(IdError::Crypto(format!(
                    "invalid base32 character '{}'",
                    b as char
                )))
            }
        };
        buffer = (buffer << 5) | u32::from(val);
        bits_left += 5;
        if bits_left >= 8 {
            bits_left -= 8;
            out.push(((buffer >> bits_left) & 0xff) as u8);
        }
    }
    if bits_left > 0 && (buffer & ((1 << bits_left) - 1)) != 0 {
        return Err(IdError::Crypto(
            "non-zero trailing bits in base32 input".into(),
        ));
    }
    Ok(out)
}

fn hkdf_derive(ikm: &[u8], salt: &[u8], info: &[u8]) -> Result<[u8; 32]> {
    let hk = Hkdf::<Sha256>::new(Some(salt), ikm);
    let mut out = [0u8; 32];
    hk.expand(info, &mut out)
        .map_err(|e| IdError::Crypto(format!("hkdf expand failed: {e}")))?;
    Ok(out)
}

/// Derives 32-byte per-app encryption key from the 32-byte Master Vault Key (MVK).
pub fn derive_app_key(mvk: &[u8; 32], app_id: &str) -> Result<[u8; 32]> {
    let info = format!("songjian.app:{}", app_id.trim());
    hkdf_derive(mvk, HKDF_SALT_APP, info.as_bytes())
}

/// Derives recovery authentication verifier (`b64url` decoded 32 bytes).
pub fn derive_recovery_auth_verifier(recovery_secret: &[u8; 20]) -> Result<[u8; 32]> {
    hkdf_derive(recovery_secret, HKDF_SALT_RECOVERY, HKDF_INFO_RECOVERY_AUTH)
}

/// Derives recovery MVK wrap key.
pub fn derive_recovery_wrap_key(recovery_secret: &[u8; 20]) -> Result<[u8; 32]> {
    hkdf_derive(recovery_secret, HKDF_SALT_RECOVERY, HKDF_INFO_RECOVERY_WRAP)
}

/// Derives Passkey PRF MVK wrap key.
pub fn derive_passkey_prf_wrap_key(prf_output: &[u8], prf_salt: &[u8]) -> Result<[u8; 32]> {
    hkdf_derive(prf_output, prf_salt, HKDF_INFO_PASSKEY_WRAP)
}

/// Derives ECDH handoff AES-256-GCM wrap key.
pub fn derive_ecdh_wrap_key(shared_secret: &[u8], context: &str) -> Result<[u8; 32]> {
    let info = format!("songjian.id.handoff.v1:{}", context.trim());
    hkdf_derive(shared_secret, HKDF_SALT_ECDH, info.as_bytes())
}

/// Computes unpadded base64url(SHA-256(data)) for config contentHash.
pub fn sha256_b64u(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    b64url_encode(&digest)
}

pub fn config_aad(app_id: &str, namespace: &str, revision: i64) -> String {
    let ns = if namespace.trim().is_empty() {
        "default"
    } else {
        namespace.trim()
    };
    format!("config:v1:{}:{}:{}", app_id.trim(), ns, revision)
}

pub fn passkey_prf_wrap_aad(credential_id: &str) -> String {
    format!("mvk-wrap:v1:passkey_prf:{}", credential_id.trim())
}

pub fn ecdh_handoff_aad(context: &str) -> String {
    format!("handoff:v1:{}", context.trim())
}

/// Encrypts plaintext using AES-256-GCM with an explicit 12-byte IV and AAD.
pub fn aes_gcm_encrypt_with_iv(
    key: &[u8; 32],
    iv: &[u8; 12],
    plaintext: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>> {
    let cipher = Aes256Gcm::new(key.into());
    let nonce = Nonce::from(*iv);
    cipher
        .encrypt(
            &nonce,
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|e| IdError::Crypto(format!("aes-gcm encrypt failed: {e}")))
}

/// Encrypts plaintext with a fresh random 12-byte IV, returning `(ciphertext_b64url, iv_b64url)`.
pub fn aes_gcm_encrypt_b64(
    key: &[u8; 32],
    plaintext: &[u8],
    aad: &str,
) -> Result<(String, String)> {
    let mut iv = [0u8; 12];
    random_bytes(&mut iv)?;
    let ct = aes_gcm_encrypt_with_iv(key, &iv, plaintext, aad.as_bytes())?;
    Ok((b64url_encode(&ct), b64url_encode(&iv)))
}

/// Decrypts AES-256-GCM ciphertext (`base64url`) with `iv` (`base64url`) and AAD.
pub fn aes_gcm_decrypt_b64(
    key: &[u8; 32],
    ciphertext_b64: &str,
    iv_b64: &str,
    aad: &str,
) -> Result<Vec<u8>> {
    let ct = b64url_decode(ciphertext_b64)?;
    let iv_vec = b64url_decode(iv_b64)?;
    if iv_vec.len() != 12 {
        return Err(IdError::Crypto(format!(
            "invalid AES-GCM IV length: expected 12 bytes, got {}",
            iv_vec.len()
        )));
    }
    let mut iv = [0u8; 12];
    iv.copy_from_slice(&iv_vec);

    let cipher = Aes256Gcm::new(key.into());
    let nonce = Nonce::from(iv);
    cipher
        .decrypt(
            &nonce,
            Payload {
                msg: &ct,
                aad: aad.as_bytes(),
            },
        )
        .map_err(|_| IdError::Crypto("AES-GCM authentication failed".into()))
}

/// Unwraps a 32-byte MVK using a 32-byte wrap key, ciphertext, iv, and AAD.
pub fn unwrap_mvk(
    wrap_key: &[u8; 32],
    ciphertext_b64: &str,
    iv_b64: &str,
    aad: &str,
) -> Result<[u8; 32]> {
    let mut plain = aes_gcm_decrypt_b64(wrap_key, ciphertext_b64, iv_b64, aad)?;
    if plain.len() != 32 {
        plain.zeroize();
        return Err(IdError::Crypto(format!(
            "unwrapped MVK has unexpected length {}",
            plain.len()
        )));
    }
    let mut mvk = [0u8; 32];
    mvk.copy_from_slice(&plain);
    plain.zeroize();
    Ok(mvk)
}

/// Unwraps MVK formatted either as `"v1:<iv_b64u>:<ct_b64u>"` (account/vane wire format)
/// or as separate `(ciphertext_b64, fallback_iv_b64)` strings.
pub fn unwrap_mvk_packed(
    wrap_key: &[u8; 32],
    packed_or_ct: &str,
    fallback_iv_b64: &str,
    aad: &str,
) -> Result<[u8; 32]> {
    let trimmed = packed_or_ct.trim();
    if let Some(rest) = trimmed.strip_prefix("v1:") {
        let mut parts = rest.splitn(2, ':');
        let iv_b64 = parts
            .next()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| IdError::Crypto("invalid packed wrappedMvk (missing iv)".into()))?;
        let ct_b64 = parts.next().filter(|s| !s.is_empty()).ok_or_else(|| {
            IdError::Crypto("invalid packed wrappedMvk (missing ciphertext)".into())
        })?;
        unwrap_mvk(wrap_key, ct_b64, iv_b64, aad)
    } else {
        unwrap_mvk(wrap_key, trimmed, fallback_iv_b64, aad)
    }
}

/// Deterministic canonical JSON encoder with recursively sorted object keys
/// (immune to `serde_json/preserve_order` feature unification in workspace builds).
pub fn canonical_json_bytes(value: &Value) -> Result<Vec<u8>> {
    let normalized = sort_value(value);
    Ok(serde_json::to_vec(&normalized)?)
}

fn sort_value(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(sort_value).collect()),
        Value::Object(map) => {
            let mut sorted = BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k.clone(), sort_value(v));
            }
            let mut out = Map::new();
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Encrypts a config JSON payload for `(app_id, namespace, revision)` using `mvk`.
pub fn encrypt_config_payload(
    mvk: &[u8; 32],
    app_id: &str,
    namespace: &str,
    revision: i64,
    payload: &Value,
) -> Result<(String, String)> {
    let mut app_key = derive_app_key(mvk, app_id)?;
    let plaintext = canonical_json_bytes(payload)?;
    let aad = config_aad(app_id, namespace, revision);
    let res = aes_gcm_encrypt_b64(&app_key, &plaintext, &aad);
    app_key.zeroize();
    res
}

/// Decrypts a config JSON payload for `(app_id, namespace, revision)` using `mvk`.
pub fn decrypt_config_payload(
    mvk: &[u8; 32],
    app_id: &str,
    namespace: &str,
    revision: i64,
    ciphertext_b64: &str,
    iv_b64: &str,
) -> Result<Value> {
    let mut app_key = derive_app_key(mvk, app_id)?;
    let aad = config_aad(app_id, namespace, revision);
    let mut plaintext = aes_gcm_decrypt_b64(&app_key, ciphertext_b64, iv_b64, &aad)?;
    app_key.zeroize();
    let parsed = serde_json::from_slice(&plaintext);
    plaintext.zeroize();
    Ok(parsed?)
}

/// Ephemeral P-256 ECDH keypair for device authorization MVK handoff.
pub struct EphemeralEcdhKeypair {
    secret: EphemeralSecret,
    public_raw: Vec<u8>,
}

impl EphemeralEcdhKeypair {
    pub fn generate() -> Self {
        use p256::elliptic_curve::Generate;
        let secret = EphemeralSecret::generate();
        let point = Sec1Point::from(secret.public_key());
        Self {
            secret,
            public_raw: point.as_bytes().to_vec(),
        }
    }

    pub fn public_key_b64(&self) -> String {
        b64url_encode(&self.public_raw)
    }

    pub fn finish_unwrap(
        self,
        peer_public_key_b64: &str,
        context: &str,
        ciphertext_b64: &str,
        iv_b64: &str,
        aad_override: Option<&str>,
    ) -> Result<[u8; 32]> {
        let peer_bytes = b64url_decode(peer_public_key_b64)?;
        let peer_pub = PublicKey::from_sec1_bytes(&peer_bytes)
            .map_err(|e| IdError::Crypto(format!("invalid peer P-256 public key: {e}")))?;
        let shared = self.secret.diffie_hellman(&peer_pub);
        let mut wrap_key = derive_ecdh_wrap_key(shared.raw_secret_bytes().as_slice(), context)?;
        let aad = aad_override
            .filter(|s| !s.trim().is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| ecdh_handoff_aad(context));
        let res = unwrap_mvk(&wrap_key, ciphertext_b64, iv_b64, &aad);
        wrap_key.zeroize();
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_test_vectors_match_protocol_v1() {
        let mvk_vec = b64url_decode("AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA").unwrap();
        let mvk: [u8; 32] = mvk_vec.try_into().unwrap();

        assert_eq!(
            b64url_encode(&derive_app_key(&mvk, "kip").unwrap()),
            "E6lHHV98rIaaO4qBm7JT-JZJ3A0oF6lcoqjQz-Y0cF8"
        );
        assert_eq!(
            b64url_encode(&derive_app_key(&mvk, "quiet").unwrap()),
            "OtfsK3sEj1w1jOi_X6LPo4D5HV4sZVW2GOnQ3_KqDdE"
        );
        assert_eq!(
            b64url_encode(&derive_app_key(&mvk, "storage").unwrap()),
            "gdQ5mDSgdQuaPgGYG5ul0k5mFrJIKGkxPCj6ER9kOSU"
        );

        let rec: [u8; 20] = b64url_decode("oKGio6SlpqeoqaqrrK2ur7CxsrM")
            .unwrap()
            .try_into()
            .unwrap();
        let rec_formatted = format_recovery_key(&rec);
        assert_eq!(parse_recovery_key(&rec_formatted).unwrap(), rec);

        assert_eq!(
            b64url_encode(&derive_recovery_auth_verifier(&rec).unwrap()),
            "jrYGD2FkCVUMySri5nI9ks_vLILCc36cr_LgGV5l-yU"
        );
        let rec_wrap_key = derive_recovery_wrap_key(&rec).unwrap();
        assert_eq!(
            b64url_encode(&rec_wrap_key),
            "EbYwmuLfT5W8lma_xKqL2dcCLveM1wHZwJC5n3HUDk4"
        );

        let rec_iv: [u8; 12] = b64url_decode("EBESExQVFhcYGRob")
            .unwrap()
            .try_into()
            .unwrap();
        let rec_ct =
            aes_gcm_encrypt_with_iv(&rec_wrap_key, &rec_iv, &mvk, RECOVERY_WRAP_AAD.as_bytes())
                .unwrap();
        assert_eq!(
            b64url_encode(&rec_ct),
            "UiY4ICR4t48wyqEReivYsuyj4RXSr-QHn4nIj5jufZWACuz40gKYgyQpBdhTr9GE"
        );
        assert_eq!(
            unwrap_mvk(
                &rec_wrap_key,
                "UiY4ICR4t48wyqEReivYsuyj4RXSr-QHn4nIj5jufZWACuz40gKYgyQpBdhTr9GE",
                "EBESExQVFhcYGRob",
                RECOVERY_WRAP_AAD,
            )
            .unwrap(),
            mvk
        );

        let prf_out = b64url_decode("UFFSU1RVVldYWVpbXF1eX2BhYmNkZWZnaGlqa2xtbm8").unwrap();
        let prf_salt = b64url_decode("cHFyc3R1dnd4eXp7fH1-f4CBgoOEhYaHiImKi4yNjo8").unwrap();
        let prf_key = derive_passkey_prf_wrap_key(&prf_out, &prf_salt).unwrap();
        assert_eq!(
            b64url_encode(&prf_key),
            "S6l_0f4Wb-hRFD3eUqGRh0qh7nAHCEl2TgtwMg8FpZA"
        );
        let prf_iv: [u8; 12] = b64url_decode("ICEiIyQlJicoKSor")
            .unwrap()
            .try_into()
            .unwrap();
        let prf_aad = passkey_prf_wrap_aad("cred_demo_1");
        assert_eq!(prf_aad, "mvk-wrap:v1:passkey_prf:cred_demo_1");
        let prf_ct = aes_gcm_encrypt_with_iv(&prf_key, &prf_iv, &mvk, prf_aad.as_bytes()).unwrap();
        assert_eq!(
            b64url_encode(&prf_ct),
            "K4Bp1yM531E0lOYAPaYUD19rYe3nB-TauOmoWtGb2qifB-EuQ8APBXYMPtZASv93"
        );

        let cfg_payload: Value =
            serde_json::from_str(r#"{"theme":"system","locale":"zh-CN"}"#).unwrap();
        assert_eq!(
            String::from_utf8(canonical_json_bytes(&cfg_payload).unwrap()).unwrap(),
            r#"{"locale":"zh-CN","theme":"system"}"#
        );
        let app_key = derive_app_key(&mvk, "kip").unwrap();
        let cfg_iv: [u8; 12] = b64url_decode("MDEyMzQ1Njc4OTo7")
            .unwrap()
            .try_into()
            .unwrap();
        let cfg_aad = config_aad("kip", "default", 1);
        assert_eq!(cfg_aad, "config:v1:kip:default:1");
        let cfg_ct = aes_gcm_encrypt_with_iv(
            &app_key,
            &cfg_iv,
            r#"{"theme":"system","locale":"zh-CN"}"#.as_bytes(),
            cfg_aad.as_bytes(),
        )
        .unwrap();
        assert_eq!(
            b64url_encode(&cfg_ct),
            "oYfv6TSd8Ik02jq6j7cn7ZeD11LKB8EBAcLzTL8_IWNhZE-Bm0DLjrTnSg1Vu6eDPkEK"
        );

        let ecdh_shared = b64url_decode("wMHCw8TFxsfIycrLzM3Oz9DR0tPU1dbX2Nna29zd3t8").unwrap();
        let ecdh_key = derive_ecdh_wrap_key(&ecdh_shared, "device:ABCD2345").unwrap();
        assert_eq!(
            b64url_encode(&ecdh_key),
            "7IPoYM0ZtOyho2H2KB4ekA7xkxtFqHJAEHlRNIpyJN4"
        );
        let ecdh_aad = ecdh_handoff_aad("device:ABCD2345");
        assert_eq!(ecdh_aad, "handoff:v1:device:ABCD2345");
        let ecdh_iv: [u8; 12] = b64url_decode("EBESExQVFhcYGRob")
            .unwrap()
            .try_into()
            .unwrap();
        let ecdh_ct =
            aes_gcm_encrypt_with_iv(&ecdh_key, &ecdh_iv, &mvk, ecdh_aad.as_bytes()).unwrap();
        assert_eq!(
            b64url_encode(&ecdh_ct),
            "RDhkq203T_zy8E1fekPFeE0rGouggjFd3-vXudHbSTFe9i9E2iPAI0dthIVcNNPl"
        );
    }

    #[test]
    fn ephemeral_ecdh_roundtrip_unwraps_mvk() {
        use p256::elliptic_curve::Generate;
        let device_kp = EphemeralEcdhKeypair::generate();
        let device_pub_b64 = device_kp.public_key_b64();

        let approver_secret = EphemeralSecret::generate();
        let approver_pub_b64 =
            b64url_encode(Sec1Point::from(approver_secret.public_key()).as_bytes());
        let device_pub =
            PublicKey::from_sec1_bytes(&b64url_decode(&device_pub_b64).unwrap()).unwrap();
        let shared = approver_secret.diffie_hellman(&device_pub);
        let context = "device:WXYZ6789";
        let wrap_key = derive_ecdh_wrap_key(shared.raw_secret_bytes().as_slice(), context).unwrap();
        let mvk = random_key32().unwrap();
        let aad = ecdh_handoff_aad(context);
        let (ct, iv) = aes_gcm_encrypt_b64(&wrap_key, &mvk, &aad).unwrap();

        let unwrapped = device_kp
            .finish_unwrap(&approver_pub_b64, context, &ct, &iv, None)
            .unwrap();
        assert_eq!(unwrapped, mvk);
    }
}
