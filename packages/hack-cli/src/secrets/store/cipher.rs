//! Authenticate an existing encrypted_file store before a key file can
//! shadow the user's original source. No plaintext is returned to the CLI.
use aes_gcm::{AeadInOut, Aes256Gcm, KeyInit, Nonce, Tag};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, de::IgnoredAny};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use zeroize::Zeroizing;

const BYTES: usize = 16 * 1024 * 1024;
pub(super) const LIMIT: usize = (BYTES * 4).div_ceil(3) + 64 * 1024;

#[derive(Deserialize)]
struct Envelope {
    version: u8,
    algorithm: String,
    iv: String,
    tag: String,
    ciphertext: String,
}

#[derive(Deserialize)]
struct Plaintext {
    version: u8,
    #[serde(rename = "entries")]
    _entries: HashMap<String, IgnoredAny>,
}

pub(super) fn authenticate(text: &str, key: &str) -> Option<()> {
    let body = open(text, key)?;
    let document: Plaintext = serde_json::from_slice(&body).ok()?;
    (document.version == 1).then_some(())
}
struct Sealed {
    iv: [u8; 12],
    tag: [u8; 16],
    body: Zeroizing<Vec<u8>>,
}

pub(super) fn valid_envelope(text: &str) -> bool {
    decode(text).is_some_and(|sealed| !sealed.body.is_empty())
}

/// A valid authentication tag is enough to refuse retirement, even if a
/// future writer adds fields this version cannot interpret.
pub(super) fn opens(text: &str, key: &str) -> bool {
    open(text, key).is_some()
}

fn decode(text: &str) -> Option<Sealed> {
    let envelope = serde_json::from_str::<Envelope>(text).ok()?;
    if envelope.version != 1 || envelope.algorithm != "aes-256-gcm" {
        return None;
    }
    let iv: [u8; 12] = STANDARD.decode(envelope.iv).ok()?.try_into().ok()?;
    let tag: [u8; 16] = STANDARD.decode(envelope.tag).ok()?.try_into().ok()?;
    let body = Zeroizing::new(STANDARD.decode(envelope.ciphertext).ok()?);
    if body.len() > BYTES {
        return None;
    }
    Some(Sealed { iv, tag, body })
}

fn open(text: &str, key: &str) -> Option<Zeroizing<Vec<u8>>> {
    let Sealed { iv, tag, mut body } = decode(text)?;
    let derived: Zeroizing<[u8; 32]> = Zeroizing::new(Sha256::digest(key.as_bytes()).into());
    let cipher = Aes256Gcm::new_from_slice(&*derived).ok()?;
    cipher
        .decrypt_inout_detached(
            &Nonce::from(iv),
            b"",
            body.as_mut_slice().into(),
            &Tag::from(tag),
        )
        .ok()?;
    Some(body)
}

pub(super) fn project_entries(
    text: &str,
    key: &str,
    scope: &str,
) -> Option<HashMap<String, Zeroizing<String>>> {
    use serde_json::value::RawValue;
    #[derive(Deserialize)]
    struct Scoped<'a> {
        version: u8,
        #[serde(borrow)]
        entries: HashMap<String, &'a RawValue>,
    }
    if !scope
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return None;
    }
    let bytes = open(text, key)?;
    let scoped: Scoped<'_> = serde_json::from_slice(&bytes).ok()?;
    if scoped.version != 1 {
        return None;
    }
    let prefix = format!("{scope}::");
    let mut entries = HashMap::new();
    for (field, raw) in scoped.entries {
        if let Some(name) = field.strip_prefix(&prefix) {
            // Normalized overlay and variable names are unchanged by
            // encodeURIComponent. Never decode another project's values.
            if name.contains('%') {
                return None;
            }
            let value = Zeroizing::new(serde_json::from_str::<String>(raw.get()).ok()?);
            entries.insert(name.to_owned(), value);
        }
    }
    Some(entries)
}
