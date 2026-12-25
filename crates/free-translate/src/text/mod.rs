pub mod chunks;
pub mod crypto;
pub mod detect;
pub mod slots;
pub mod validation;

pub use chunks::{ChunkError, ChunkOptions, ChunkUnit, measure_len, split_free_text_chunks};
pub use crypto::{
    CryptoError, aes_128_cbc_pkcs7_decrypt_base64url, aes_128_cbc_pkcs7_encrypt_base64url,
    aes_128_ecb_pkcs7_decrypt_base64, aes_128_ecb_pkcs7_encrypt_base64, md5_bytes, md5_hex,
};
pub use detect::{
    detect_chinese_script, detect_language_high_confidence, has_han_script,
    has_non_latin_han_script,
};
pub use slots::{
    PlaceholderCodec, PlaceholderError, SentinelBatch, SlotProtocolError, contains_frterm_token,
    contains_sentinel_marker, decode_compact_batch, decode_sentinel_batch, encode_compact_batch,
    encode_sentinel_batch, fnv1a_32_base36, normalize_frterm_tokens,
    repair_tartu_trailing_underscore, verify_placeholder_multiset,
};
pub use validation::{
    escape_html_entities, extract_html_entity_multiset, is_echo_translation,
    is_wrong_script_translation, mask_technical_slugs, unescape_html_entities_once,
    verify_html_entity_multiset,
};
