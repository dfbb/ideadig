use aes::Aes128;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE_NO_PAD};
use cipher::{BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use md5::{Digest, Md5};

const BLOCK_SIZE: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CryptoError {
    #[error("invalid base64 input")]
    InvalidBase64,
    #[error("invalid ciphertext length")]
    InvalidBlockLength,
    #[error("invalid pkcs7 padding")]
    InvalidPadding,
}

pub fn md5_bytes(input: &[u8]) -> [u8; 16] {
    let digest = Md5::digest(input);
    digest.into()
}

pub fn md5_hex(input: &[u8]) -> String {
    hex::encode(md5_bytes(input))
}

fn pkcs7_pad(plaintext: &[u8]) -> Vec<u8> {
    let pad_len = BLOCK_SIZE - (plaintext.len() % BLOCK_SIZE);
    let mut out = Vec::with_capacity(plaintext.len() + pad_len);
    out.extend_from_slice(plaintext);
    out.resize(plaintext.len() + pad_len, pad_len as u8);
    out
}

fn pkcs7_unpad(buf: &mut Vec<u8>) -> Result<(), CryptoError> {
    let Some(&last) = buf.last() else {
        return Err(CryptoError::InvalidPadding);
    };
    let pad_len = last as usize;
    if pad_len == 0 || pad_len > BLOCK_SIZE || pad_len > buf.len() {
        return Err(CryptoError::InvalidPadding);
    }
    let start = buf.len() - pad_len;
    if !buf[start..].iter().all(|&b| b == last) {
        return Err(CryptoError::InvalidPadding);
    }
    buf.truncate(start);
    Ok(())
}

fn decode_base64_flexible(input: &str, url_safe: bool) -> Result<Vec<u8>, CryptoError> {
    let cleaned: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    if cleaned.is_empty() {
        return Err(CryptoError::InvalidBase64);
    }
    let normalized = if url_safe {
        cleaned.replace('-', "+").replace('_', "/")
    } else {
        cleaned
    };
    if let Ok(bytes) = STANDARD.decode(&normalized) {
        return Ok(bytes);
    }
    let unpadded = normalized.trim_end_matches('=');
    STANDARD_NO_PAD
        .decode(unpadded)
        .map_err(|_| CryptoError::InvalidBase64)
}

pub fn aes_128_cbc_pkcs7_encrypt_base64url(
    plaintext: &[u8],
    key: &[u8; 16],
    iv: &[u8; 16],
) -> Result<String, CryptoError> {
    let cipher = Aes128::new(key.into());
    let mut data = pkcs7_pad(plaintext);
    let mut prev = *iv;
    for chunk in data.as_chunks_mut::<BLOCK_SIZE>().0 {
        for i in 0..BLOCK_SIZE {
            chunk[i] ^= prev[i];
        }
        cipher.encrypt_block(chunk.into());
        prev = *chunk;
    }
    Ok(URL_SAFE_NO_PAD.encode(data))
}

pub fn aes_128_cbc_pkcs7_decrypt_base64url(
    ciphertext_b64url: &str,
    key: &[u8; 16],
    iv: &[u8; 16],
) -> Result<Vec<u8>, CryptoError> {
    let mut data = decode_base64_flexible(ciphertext_b64url, true)?;
    if data.is_empty() || data.len() % BLOCK_SIZE != 0 {
        return Err(CryptoError::InvalidBlockLength);
    }
    let cipher = Aes128::new(key.into());
    let mut prev = *iv;
    for chunk in data.as_chunks_mut::<BLOCK_SIZE>().0 {
        let ct_block = *chunk;
        cipher.decrypt_block(chunk.into());
        for i in 0..BLOCK_SIZE {
            chunk[i] ^= prev[i];
        }
        prev = ct_block;
    }
    pkcs7_unpad(&mut data)?;
    Ok(data)
}

pub fn aes_128_ecb_pkcs7_encrypt_base64(
    plaintext: &[u8],
    key: &[u8; 16],
) -> Result<String, CryptoError> {
    let cipher = Aes128::new(key.into());
    let mut data = pkcs7_pad(plaintext);
    for chunk in data.as_chunks_mut::<BLOCK_SIZE>().0 {
        cipher.encrypt_block(chunk.into());
    }
    Ok(STANDARD.encode(data))
}

pub fn aes_128_ecb_pkcs7_decrypt_base64(
    ciphertext_b64: &str,
    key: &[u8; 16],
) -> Result<Vec<u8>, CryptoError> {
    let mut data = decode_base64_flexible(ciphertext_b64, false)?;
    if data.is_empty() || data.len() % BLOCK_SIZE != 0 {
        return Err(CryptoError::InvalidBlockLength);
    }
    let cipher = Aes128::new(key.into());
    for chunk in data.as_chunks_mut::<BLOCK_SIZE>().0 {
        cipher.decrypt_block(chunk.into());
    }
    pkcs7_unpad(&mut data)?;
    Ok(data)
}
