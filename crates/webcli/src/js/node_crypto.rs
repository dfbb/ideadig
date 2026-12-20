use base64::engine::general_purpose::{STANDARD as B64_STD, URL_SAFE_NO_PAD as B64_URL};
use base64::Engine;
use hmac::{Hmac, KeyInit, Mac};
use md5::{Digest as _, Md5};
use sha1::Sha1;
use sha2::{Sha256, Sha512};

fn normalize_algo(algo: &str) -> String {
    algo.trim().to_ascii_lowercase().replace('-', "")
}

pub fn hash_bytes(algo: &str, data: &[u8]) -> Result<Vec<u8>, String> {
    match normalize_algo(algo).as_str() {
        "md5" => {
            let mut h = Md5::new();
            h.update(data);
            Ok(h.finalize().to_vec())
        }
        "sha1" => {
            let mut h = Sha1::new();
            h.update(data);
            Ok(h.finalize().to_vec())
        }
        "sha256" => {
            let mut h = Sha256::new();
            h.update(data);
            Ok(h.finalize().to_vec())
        }
        "sha512" => {
            let mut h = Sha512::new();
            h.update(data);
            Ok(h.finalize().to_vec())
        }
        other => Err(format!("Unsupported hash algorithm: {other}")),
    }
}

pub fn hmac_bytes(algo: &str, key: &[u8], data: &[u8]) -> Result<Vec<u8>, String> {
    match normalize_algo(algo).as_str() {
        "md5" => {
            let mut mac = <Hmac<Md5> as KeyInit>::new_from_slice(key)
                .map_err(|e| format!("HMAC key error: {e}"))?;
            mac.update(data);
            Ok(mac.finalize().into_bytes().to_vec())
        }
        "sha1" => {
            let mut mac = <Hmac<Sha1> as KeyInit>::new_from_slice(key)
                .map_err(|e| format!("HMAC key error: {e}"))?;
            mac.update(data);
            Ok(mac.finalize().into_bytes().to_vec())
        }
        "sha256" => {
            let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key)
                .map_err(|e| format!("HMAC key error: {e}"))?;
            mac.update(data);
            Ok(mac.finalize().into_bytes().to_vec())
        }
        "sha512" => {
            let mut mac = <Hmac<Sha512> as KeyInit>::new_from_slice(key)
                .map_err(|e| format!("HMAC key error: {e}"))?;
            mac.update(data);
            Ok(mac.finalize().into_bytes().to_vec())
        }
        other => Err(format!("Unsupported HMAC algorithm: {other}")),
    }
}

pub fn random_bytes(len: usize) -> Result<Vec<u8>, String> {
    let mut buf = vec![0u8; len];
    getrandom::fill(&mut buf).map_err(|e| format!("getrandom failed: {e}"))?;
    Ok(buf)
}

pub fn random_uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub fn encode_bytes(bytes: &[u8], encoding: &str) -> Result<String, String> {
    match encoding.trim().to_ascii_lowercase().as_str() {
        "hex" => Ok(hex::encode(bytes)),
        "base64" => Ok(B64_STD.encode(bytes)),
        "base64url" => Ok(B64_URL.encode(bytes)),
        "latin1" | "binary" => Ok(bytes.iter().map(|&b| b as char).collect()),
        "utf8" | "utf-8" => Ok(String::from_utf8_lossy(bytes).into_owned()),
        other => Err(format!("Unsupported digest encoding: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_and_chained_binary_hmac_match_known_vectors() {
        assert_eq!(
            encode_bytes(&hash_bytes("md5", b"hello").unwrap(), "hex").unwrap(),
            "5d41402abc4b2a76b9719d911017c592"
        );
        assert_eq!(
            encode_bytes(&hash_bytes("sha256", b"hello").unwrap(), "hex").unwrap(),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );

        // Chained binary-key HMAC (AWS4 pattern)
        let k1 = hmac_bytes("sha256", b"key", b"a").unwrap();
        let k2 = hmac_bytes("sha256", &k1, b"b").unwrap();
        assert_eq!(k2.len(), 32);
        // Verified against Node crypto.createHmac
        let k1_hex = encode_bytes(&k1, "hex").unwrap();
        let k2_hex = encode_bytes(&k2, "hex").unwrap();
        assert_eq!(
            k1_hex,
            "780c3db4ce3de5b9e55816fba98f590631d96c075271b26976238d5f4444219b"
        );
        assert_eq!(
            k2_hex,
            "377abb69b9e5def3a5b2325143171e1cb9b3cecba08ac76cbe9311c0089554e0"
        );
    }
}
