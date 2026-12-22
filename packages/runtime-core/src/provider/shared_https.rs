//! Version-one wire and receipt identities for the shared HTTPS owner.
//! Issuance and previous-boot recovery must derive exactly the same lease ID.
//! A valid identity by itself never proves the state of a graph or socket.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::PathBuf;

pub const OWNER_ARGUMENT: &str = "--internal-native-https-owner";
pub const FRAME_LIMIT: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Runtime {
    pub binary: PathBuf,
    pub home: PathBuf,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binary {
    pub binary: PathBuf,
    pub sha256: String,
}
/// The original pool protocol omits kind. Direct HTTPS identifies a home
/// directory and host boot; it never authorizes a guest-pool operation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PoolKind {
    #[default]
    #[serde(skip)]
    Shared,
    #[serde(rename = "direct")]
    Direct,
}
impl PoolKind {
    fn shared(&self) -> bool {
        *self == Self::Shared
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Pool {
    #[serde(default, skip_serializing_if = "PoolKind::shared")]
    pub kind: PoolKind,
    pub owner: String,
    pub boot_id: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Binding {
    pub runtime: Runtime,
    pub frontend: Binary,
    pub runtime_sha256: String,
    pub pool: Pool,
    pub caddy_binary: PathBuf,
    pub caddy_sha256: String,
    pub https_port: u16,
    pub certificate_name_limit: u16,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Configuration {
    pub version: u8,
    pub owner_generation: String,
    pub binding: Binding,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Lease {
    pub version: u8,
    pub owner_generation: String,
    pub lease_id: String,
    pub owner: String,
    pub run: String,
    pub attempt: String,
    pub namespace: String,
    pub plan_id: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Endpoint {
    pub version: u8,
    pub owner_generation: String,
    pub socket: PathBuf,
    pub dev: u64,
    pub ino: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct LeaseRequest {
    pub run: String,
    pub attempt: String,
    pub namespace: String,
    pub plan_id: String,
}

fn hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn boot(value: &str) -> bool {
    value.len() == 36
        && value.split('-').map(str::len).eq([8, 4, 4, 4, 12])
        && value.split('-').all(|part| hex(part, part.len()))
}

impl LeaseRequest {
    pub fn valid(&self) -> bool {
        hex(&self.run, 32)
            && hex(&self.attempt, 32)
            && hex(&self.namespace, 64)
            && hex(&self.plan_id, 64)
    }
}

impl Lease {
    pub fn request(&self) -> LeaseRequest {
        LeaseRequest {
            run: self.run.clone(),
            attempt: self.attempt.clone(),
            namespace: self.namespace.clone(),
            plan_id: self.plan_id.clone(),
        }
    }
    pub fn valid(&self) -> bool {
        self.version == 1
            && self.request().valid()
            && hex(&self.owner, 32)
            && hex(&self.owner_generation, 32)
            && hex(&self.lease_id, 32)
    }
}

impl Pool {
    pub fn direct(&self) -> bool {
        self.kind == PoolKind::Direct
    }
}

impl Binding {
    pub fn valid(&self) -> bool {
        self.https_port != 0
            && (1..=4096).contains(&self.certificate_name_limit)
            && hex(&self.pool.owner, 32)
            && boot(&self.pool.boot_id)
            && hex(&self.runtime_sha256, 64)
            && hex(&self.frontend.sha256, 64)
            && hex(&self.caddy_sha256, 64)
            && [
                &self.runtime.binary,
                &self.runtime.home,
                &self.frontend.binary,
                &self.caddy_binary,
            ]
            .into_iter()
            .all(|path| {
                path.is_absolute()
                    && path
                        .to_str()
                        .is_some_and(|s| !s.contains('\0') && s.encode_utf16().count() < 4096)
            })
    }
}

impl Configuration {
    pub fn valid(&self) -> bool {
        self.version == 1 && hex(&self.owner_generation, 32) && self.binding.valid()
    }
    /// Hash a JSON tuple of ASCII strings, in the order fixed by the v1 client.
    pub fn identify(&self, request: &LeaseRequest) -> Option<Lease> {
        if !self.valid() || !request.valid() {
            return None;
        }
        let bytes = serde_json::to_vec(&[
            "native-https-lease-v1",
            &self.owner_generation,
            &self.binding.pool.owner,
            &request.run,
            &request.attempt,
            &request.namespace,
            &request.plan_id,
        ])
        .ok()?;
        let hash = Sha256::digest(bytes);
        Some(Lease {
            version: 1,
            owner_generation: self.owner_generation.clone(),
            lease_id: format!("{:x}", crate::Hex(&hash[..16])),
            owner: self.binding.pool.owner.clone(),
            run: request.run.clone(),
            attempt: request.attempt.clone(),
            namespace: request.namespace.clone(),
            plan_id: request.plan_id.clone(),
        })
    }
    pub fn owns(&self, lease: &Lease) -> bool {
        self.identify(&lease.request()).as_ref() == Some(lease)
    }
}

impl Endpoint {
    pub fn matches(&self, generation: &str) -> bool {
        const SAFE: u64 = (1 << 53) - 1;
        self.version == 1
            && hex(generation, 32)
            && self.owner_generation == generation
            && self.socket.is_absolute()
            && self.socket.as_os_str().len() < 100
            && self.socket.to_str().is_some_and(|s| !s.contains('\0'))
            && self.dev <= SAFE
            && self.ino <= SAFE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn selection() -> (Configuration, LeaseRequest) {
        let config = serde_json::from_value(json!({
            "version":1, "ownerGeneration":"a".repeat(32),
            "binding":{
              "runtime":{"home":"/runtime","binary":"/bundle/runtime"},
              "frontend":{"binary":"/bundle/cli","sha256":"9".repeat(64)},
              "runtimeSha256":"8".repeat(64),
              "pool":{"owner":"c".repeat(32),"bootId":"11111111-2222-3333-4444-555555555555"},
              "caddyBinary":"/bundle/caddy","caddySha256":"7".repeat(64),
              "httpsPort":18443,"certificateNameLimit":256
            }
        }))
        .unwrap();
        (
            config,
            LeaseRequest {
                run: "b".repeat(32),
                attempt: "d".repeat(32),
                namespace: "e".repeat(64),
                plan_id: "f".repeat(64),
            },
        )
    }

    #[test]
    fn typescript_v1_vector_binds_each_attempt_and_generation() {
        let (mut config, mut request) = selection();
        let lease = config.identify(&request).unwrap();
        assert_eq!(lease.lease_id, "88c781106c8192c10f37390bd47a5940");
        assert!(config.owns(&lease));
        request.attempt = "b".repeat(32);
        assert_ne!(lease.lease_id, config.identify(&request).unwrap().lease_id);
        let mut substituted = lease.clone();
        substituted.plan_id = "1".repeat(64);
        assert!(!config.owns(&substituted));
        substituted = lease.clone();
        substituted.owner = "2".repeat(32);
        assert!(!config.owns(&substituted));
        config.owner_generation = "2".repeat(32);
        assert!(!config.owns(&lease));
    }

    #[test]
    fn malformed_inputs_cannot_name_an_owner_or_an_evidence_file() {
        let (mut config, mut request) = selection();
        request.attempt = "../".repeat(11);
        assert!(config.identify(&request).is_none());
        let (_, request) = selection();
        config.binding.pool.boot_id = "A".repeat(36);
        assert!(config.identify(&request).is_none());
        let (mut config, _) = selection();
        config.binding.runtime.home = "untrusted".into();
        assert!(!config.valid());
        let mut value = serde_json::to_value(request).unwrap();
        value["leaseId"] = json!("a".repeat(32));
        assert!(serde_json::from_value::<LeaseRequest>(value).is_err());
        let mut endpoint = Endpoint {
            version: 1,
            owner_generation: config.owner_generation.clone(),
            socket: "/tmp/control.sock".into(),
            dev: 1,
            ino: 2,
        };
        assert!(endpoint.matches(&config.owner_generation));
        endpoint.ino = 1 << 53;
        assert!(!endpoint.matches(&config.owner_generation));
    }

    #[test]
    fn direct_is_explicit_and_the_original_pool_keeps_its_wire_shape() {
        let (mut config, request) = selection();
        let original = serde_json::to_value(&config).unwrap();
        assert!(original["binding"]["pool"].get("kind").is_none());
        let lease = config.identify(&request).unwrap();
        config.binding.pool.kind = PoolKind::Direct;
        let mut direct = serde_json::to_value(&config).unwrap();
        assert_eq!(direct["binding"]["pool"]["kind"], "direct");
        assert_eq!(
            serde_json::from_value::<Configuration>(direct.clone()).unwrap(),
            config
        );
        // v1 lease IDs use the binding's owner token, not a new wire hash.
        assert_eq!(config.identify(&request).unwrap(), lease);
        for invalid in [
            json!(null),
            json!("pool"),
            json!("shared"),
            json!("DIRECT"),
            json!(true),
        ] {
            direct["binding"]["pool"]["kind"] = invalid;
            assert!(serde_json::from_value::<Configuration>(direct.clone()).is_err());
        }
    }
}
