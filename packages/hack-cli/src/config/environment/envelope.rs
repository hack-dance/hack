//! Read and write the two existing project env wire formats. Never infer a different
//! generation on authentication failure. The v2 filename label and original
//! scope and key are authenticated before a service can rename a binding.
use aes_gcm::{AeadInOut, Aes256Gcm, KeyInit, Nonce, Tag};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use hack_config_compiler::MAX_INPUT_BYTES;
use hkdf::Hkdf;
use sha2::{Digest, Sha256, Sha512};
use zeroize::Zeroizing;

const PREFIX: &str = "hack-env-key-v2:";
pub(super) struct Context<'a> {
    pub id: Option<&'a str>,
    pub layer: &'a str,
    pub scope: &'a str,
    pub name: &'a str,
}

impl Context<'_> {
    fn encode(&self) -> Option<Vec<u8>> {
        let id: [u8; 16] = URL_SAFE_NO_PAD.decode(self.id?).ok()?.try_into().ok()?;
        let mut info = Vec::new();
        for part in [
            b"hack.env.value.v2".as_slice(),
            &id,
            self.layer.as_bytes(),
            self.scope.as_bytes(),
            self.name.as_bytes(),
        ] {
            info.extend_from_slice(&u32::try_from(part.len()).ok()?.to_be_bytes());
            info.extend_from_slice(part);
        }
        Some(info)
    }
}

struct Material {
    key: Zeroizing<[u8; 32]>,
    nonce: [u8; 12],
    aad: Vec<u8>,
}

fn material(key: &str, header: &[u8], context: &Context<'_>) -> Option<Material> {
    if let Some(encoded) = key.strip_prefix(PREFIX) {
        if encoded.len() != 43 || header.len() != 32 {
            return None;
        }
        let master = Zeroizing::new(URL_SAFE_NO_PAD.decode(encoded).ok()?);
        if master.len() != 32 {
            return None;
        }
        let aad = context.encode()?;
        let mut bytes = Zeroizing::new([0u8; 44]);
        Hkdf::<Sha512>::new(Some(header), &master)
            .expand(&aad, &mut *bytes)
            .ok()?;
        Some(Material {
            key: Zeroizing::new(bytes[..32].try_into().ok()?),
            nonce: bytes[32..].try_into().ok()?,
            aad,
        })
    } else {
        Some(Material {
            key: Zeroizing::new(Sha256::digest(key.as_bytes()).into()),
            nonce: header.try_into().ok()?,
            aad: Vec::new(),
        })
    }
}

pub(super) fn generate_key() -> Option<Zeroizing<String>> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *bytes).ok()?;
    let mut text = Zeroizing::new(String::with_capacity(PREFIX.len() + 44));
    text.push_str(PREFIX);
    URL_SAFE_NO_PAD.encode_string(bytes.as_slice(), &mut text);
    Some(text)
}

pub(super) fn new_id() -> Option<String> {
    let mut id = [0u8; 16];
    getrandom::fill(&mut id).ok()?;
    Some(URL_SAFE_NO_PAD.encode(id))
}

pub(super) fn valid_id(id: &str) -> bool {
    id.len() == 22
        && URL_SAFE_NO_PAD
            .decode(id)
            .is_ok_and(|bytes| bytes.len() == 16)
}

pub(super) fn modern(key: &str) -> bool {
    key.starts_with(PREFIX)
}

/// Use the same primitive and field framing as the reader. For v2 the random
/// salt is public, but each write derives a new encryption key and nonce.
pub(super) fn seal(key: &str, value: &str, context: &Context<'_>) -> Option<String> {
    let v2 = modern(key);
    if v2 != context.id.is_some() || value.len() > MAX_INPUT_BYTES {
        return None;
    }
    let mut header = vec![0u8; if v2 { 32 } else { 12 }];
    getrandom::fill(&mut header).ok()?;
    let parts = material(key, &header, context)?;
    let cipher = Aes256Gcm::new_from_slice(parts.key.as_slice()).ok()?;
    let mut bytes = Zeroizing::new(value.as_bytes().to_vec());
    let tag = cipher
        .encrypt_inout_detached(
            &Nonce::from(parts.nonce),
            &parts.aad,
            bytes.as_mut_slice().into(),
        )
        .ok()?;
    let version = if v2 { "v2" } else { "v1" };
    Some(format!(
        "{version}:{}:{}:{}",
        STANDARD.encode(header),
        STANDARD.encode(tag),
        STANDARD.encode(&bytes)
    ))
}

pub(super) fn open(key: &str, encoded: &str, context: &Context<'_>) -> Option<Zeroizing<Vec<u8>>> {
    let mut fields = encoded.split(':');
    let generation = fields.next()?;
    let second = fields.next()?;
    let auth = fields.next()?;
    let body = fields.next()?;
    let modern = key.starts_with(PREFIX);
    if modern != context.id.is_some()
        || fields.next().is_some()
        || (generation, second.len()) != if modern { ("v2", 44) } else { ("v1", 16) }
        || auth.len() != 24
        || body.len() > MAX_INPUT_BYTES.div_ceil(3) * 4
    {
        return None;
    }
    let header = STANDARD.decode(second).ok()?;
    let tag: [u8; 16] = STANDARD.decode(auth).ok()?.try_into().ok()?;
    let mut bytes = Zeroizing::new(STANDARD.decode(body).ok()?);
    if bytes.len() > MAX_INPUT_BYTES {
        return None;
    }
    let parts = material(key, &header, context)?;
    let cipher = Aes256Gcm::new_from_slice(parts.key.as_slice()).ok()?;
    cipher
        .decrypt_inout_detached(
            &Nonce::from(parts.nonce),
            &parts.aad,
            bytes.as_mut_slice().into(),
            &Tag::from(tag),
        )
        .ok()?;
    // v1 used Buffer.toString("utf8"). v2 deliberately rejects malformed
    // UTF-8. Neither format strips an initial byte order mark.
    if std::str::from_utf8(&bytes).is_err() {
        if modern {
            return None;
        }
        return Some(Zeroizing::new(
            String::from_utf8_lossy(&bytes).into_owned().into_bytes(),
        ));
    }
    Some(bytes)
}

pub(super) struct Document {
    yaml: serde_yaml_ng::Value,
    label: String,
}

impl Document {
    pub(super) fn read(layers: &super::layers::Layers, path: &std::path::Path) -> Option<Self> {
        let label = path
            .file_name()?
            .to_str()?
            .strip_prefix("hack.env.")?
            .strip_suffix(".yaml")?;
        let text = Zeroizing::new(layers.verified(path)?);
        let yaml = super::yaml::metadata(&text)?;
        let layer = if label == "local" && layers.local_base(path, &yaml)? {
            "default.local"
        } else {
            label
        };
        Some(Self {
            yaml,
            label: layer.to_owned(),
        })
    }

    pub(super) fn open(
        &self,
        scope: &str,
        name: &str,
        key: &super::keys::Key,
    ) -> Option<Zeroizing<Vec<u8>>> {
        let id = match self.yaml.get("version")?.as_u64()? {
            1 => None,
            2 => Some(self.yaml.get("id")?.as_str()?),
            _ => return None,
        };
        let context = Context {
            id,
            layer: &self.label,
            scope,
            name,
        };
        let secure = self
            .yaml
            .get("values")?
            .get(scope)?
            .get(name)?
            .get("secure")?
            .as_str()?;
        open(key.text(), secure, &context)
    }
}
