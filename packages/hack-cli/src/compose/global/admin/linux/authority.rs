//! Trust starts with Docker's system socket. Neither the project Compose
//! file nor the caller's context may choose which root is trusted.
use super::*;
use crate::compose::global::archive;
use crate::native::https::Trust;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{fs, os::unix::fs::FileTypeExt};
use x509_cert::{
    Certificate,
    der::{AnyRef, Decode, Encode},
    ext::pkix::KeyUsage,
};

pub(super) const UNAVAILABLE: &str = "Current running Caddy CA identity could not be verified";
const BAD_COPY: &str =
    "Running Caddy root certificate copy is not a single regular file within the 64 KiB limit";
const INVALID: &str = "Running Caddy root certificate is not a single valid CA at the current time";
const INSPECT: &str = r#"{"id":{{json .Id}},"running":{{json .State.Running}},"project":{{json (index .Config.Labels "com.docker.compose.project")}},"service":{{json (index .Config.Labels "com.docker.compose.service")}},"ports":{{json .NetworkSettings.Ports}},"requestedPorts":{{json .HostConfig.PortBindings}}}"#;
const SELECT: &[&str] = &[
    "ps",
    "--quiet",
    "--no-trunc",
    "--filter",
    "label=com.docker.compose.project=hack-dev-proxy",
    "--filter",
    "label=com.docker.compose.service=caddy",
];
const DIRS: [&str; 4] = ["/usr/sbin", "/usr/bin", "/sbin", "/bin"];

fn directory(dir: &Path) -> bool {
    dir.ancestors().all(|p| {
        p.metadata()
            .is_ok_and(|m| m.is_dir() && m.uid() == 0 && m.mode() & 0o022 == 0)
    })
}
fn trusted(path: &Path, accept: impl FnOnce(&fs::Metadata) -> bool) -> Option<PathBuf> {
    let real = path.canonicalize().ok()?;
    let meta = real.symlink_metadata().ok()?;
    (meta.uid() == 0 && accept(&meta) && directory(real.parent()?)).then_some(real)
}
fn executable(m: &fs::Metadata) -> bool {
    m.is_file() && m.mode() & 0o111 != 0 && m.mode() & 0o022 == 0
}
pub(super) fn system(name: &str) -> Option<PathBuf> {
    for dir in DIRS {
        let p = Path::new(dir);
        if !directory(p) || !directory(&p.canonicalize().ok()?) {
            return None;
        }
    }
    DIRS.into_iter()
        .find_map(|dir| trusted(&Path::new(dir).join(name), executable))
}
#[derive(PartialEq)]
struct Client {
    program: PathBuf,
    socket: PathBuf,
}
impl Client {
    fn read() -> Option<Self> {
        let program = ["/usr/bin/docker", "/usr/local/bin/docker", "/bin/docker"]
            .iter()
            .find_map(|p| trusted(Path::new(p), executable))?;
        let socket = ["/var/run/docker.sock", "/run/docker.sock"]
            .iter()
            .find_map(|p| {
                trusted(Path::new(p), |m| {
                    m.file_type().is_socket() && m.mode() & 2 == 0
                })
            })?;
        Some(Self { program, socket })
    }
    fn run(
        &self,
        args: &[&str],
        signal: &AtomicUsize,
        max: usize,
    ) -> Result<Vec<u8>, &'static str> {
        if Self::read().as_ref() != Some(self) {
            return Err(UNAVAILABLE);
        }
        let mut cmd = Command::new(&self.program);
        cmd.env_clear()
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
            .env("LC_ALL", "C")
            .env("LANG", "C")
            .env("DOCKER_HOST", format!("unix://{}", self.socket.display()))
            .env("DOCKER_CONFIG", "/nonexistent/hack-trusted-docker-config")
            .args(args);
        let out = Task::capture_bounded(&mut cmd, &[], signal, Duration::from_secs(5), max, 65536)
            .map_err(|err| {
                if err.kind() == io::ErrorKind::InvalidData && args.first() == Some(&"cp") {
                    BAD_COPY
                } else {
                    UNAVAILABLE
                }
            })?;
        if !out.status.success() {
            return Err(UNAVAILABLE);
        }
        Ok(out.stdout)
    }
    fn id(&self, signal: &AtomicUsize) -> Option<String> {
        let value = String::from_utf8(self.run(SELECT, signal, 256).ok()?).ok()?;
        let id = value.trim();
        let hex = |s: &str| {
            s.bytes()
                .all(|n| n.is_ascii_digit() || (b'a'..=b'f').contains(&n))
        };
        if !(12..=64).contains(&id.len()) || !hex(id) {
            return None;
        }
        let raw = self
            .run(
                &["inspect", "--type", "container", "--format", INSPECT, id],
                signal,
                1024 * 1024,
            )
            .ok()?;
        let doc: Value = serde_json::from_slice(&raw).ok()?;
        let full = doc["id"].as_str()?;
        (full.len() == 64
            && hex(full)
            && full.starts_with(id)
            && doc["running"] == true
            && doc["project"] == "hack-dev-proxy"
            && doc["service"] == "caddy")
            .then(|| full.to_owned())
    }
}

fn bytes(pem: &str) -> Option<Vec<u8>> {
    if pem.len() > 65536 {
        return None;
    }
    let part = pem
        .trim()
        .strip_prefix("-----BEGIN CERTIFICATE-----")?
        .strip_suffix("-----END CERTIFICATE-----")?;
    if !part.starts_with('\n') && !part.starts_with("\r\n") {
        return None;
    }
    let raw = part.replace(['\r', '\n'], "");
    let der = STANDARD.decode(raw.as_bytes()).ok()?;
    (STANDARD.encode(&der) == raw).then_some(der)
}

fn self_signed(der: &[u8]) -> Option<()> {
    let cert = Certificate::from_der(der).ok()?;
    let body = &cert.tbs_certificate;
    if body.subject != body.issuer
        || body.signature != cert.signature_algorithm
        || body
            .get::<KeyUsage>()
            .ok()?
            .is_some_and(|(_, usage)| !usage.key_cert_sign())
    {
        return None;
    }
    let key = &body.subject_public_key_info;
    let key_id = key.algorithm.to_der().ok()?;
    let sig_id = cert.signature_algorithm.to_der().ok()?;
    let key_type = AnyRef::from_der(&key_id).ok()?.value();
    let signature_type = AnyRef::from_der(&sig_id).ok()?.value();
    let signed = body.to_der().ok()?;
    let public_key = key.subject_public_key.as_bytes()?;
    let signature = cert.signature.as_bytes()?;
    rustls::crypto::ring::default_provider()
        .signature_verification_algorithms
        .all
        .iter()
        .any(|alg| {
            alg.public_key_alg_id().as_ref() == key_type
                && alg.signature_alg_id().as_ref() == signature_type
                && alg.verify_signature(public_key, &signed, signature).is_ok()
        })
        .then_some(())
}

pub(super) struct Root {
    pub pem: String,
    pub fingerprint: String,
    der: Vec<u8>,
}
impl Root {
    pub fn runtime(signal: &AtomicUsize) -> Result<Self, &'static str> {
        let client = Client::read().ok_or(UNAVAILABLE)?;
        let id = client.id(signal).ok_or(UNAVAILABLE)?;
        let data = client.run(
            &[
                "cp",
                &format!("{id}:/data/caddy/pki/authorities/local/root.crt"),
                "-",
            ],
            signal,
            65536 + 32768,
        )?;
        if client.id(signal).as_deref() != Some(&id) {
            return Err(UNAVAILABLE);
        }
        let raw = archive::root(&data).ok_or(BAD_COPY)?;
        let der = bytes(std::str::from_utf8(raw).map_err(|_| INVALID)?).ok_or(INVALID)?;
        let validated = Trust::parse(raw).ok_or(INVALID)?;
        let fingerprint = validated
            .sha256
            .as_bytes()
            .chunks_exact(2)
            .map(|v| String::from_utf8_lossy(v).to_ascii_uppercase())
            .collect::<Vec<_>>()
            .join(":");
        let mut pem = String::from("-----BEGIN CERTIFICATE-----\n");
        for chunk in STANDARD.encode(&der).as_bytes().chunks(64) {
            pem.push_str(std::str::from_utf8(chunk).map_err(|_| INVALID)?);
            pem.push('\n');
        }
        pem.push_str("-----END CERTIFICATE-----\n");
        Ok(Self {
            pem,
            fingerprint,
            der,
        })
    }
    pub fn current(&self, export: &str) -> bool {
        bytes(export).as_ref() == Some(&self.der)
    }
    pub fn validate(&self) -> bool {
        self_signed(&self.der).is_some()
    }
    pub fn in_bundle(&self, bundle: &str) -> bool {
        bundle
            .split("-----BEGIN CERTIFICATE-----")
            .skip(1)
            .filter_map(|s| s.split_once("-----END CERTIFICATE-----"))
            .any(|(body, _)| {
                STANDARD
                    .decode(body.split_whitespace().collect::<String>())
                    .as_ref()
                    .ok()
                    == Some(&self.der)
            })
    }
}

impl Root {
    pub fn running(&self, signal: &AtomicUsize) -> bool {
        Self::runtime(signal).is_ok_and(|root| root.der == self.der)
    }
    pub fn subject(&self) -> String {
        Certificate::from_der(&self.der)
            .map(|c| {
                c.tbs_certificate
                    .subject
                    .to_string()
                    .chars()
                    .filter(|c| !c.is_control())
                    .collect()
            })
            .unwrap_or_default()
    }
    pub fn other_roots(&self, bundle: &str) -> Vec<String> {
        bundle
            .split("-----BEGIN CERTIFICATE-----")
            .skip(1)
            .filter_map(|block| {
                let (body, _) = block.split_once("-----END CERTIFICATE-----")?;
                let der = STANDARD
                    .decode(body.split_whitespace().collect::<String>())
                    .ok()?;
                if der == self.der {
                    return None;
                }
                let cert = Certificate::from_der(&der).ok()?;
                cert.tbs_certificate
                    .subject
                    .to_string()
                    .contains("Caddy Local Authority")
                    .then(|| {
                        Sha256::digest(&der)
                            .iter()
                            .map(|n| format!("{n:02X}"))
                            .collect::<Vec<_>>()
                            .join(":")
                    })
            })
            .collect()
    }
}

#[cfg(test)]
pub(super) fn example(name: &str) -> String {
    let fixtures = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/helpers/ca-certificates.ts"
    ));
    let prefix = format!("export const {name} = `");
    fixtures
        .split_once(&prefix)
        .unwrap()
        .1
        .split_once('`')
        .unwrap()
        .0
        .to_owned()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn root_signature_covers_the_signed_bytes_and_issuer() {
        let mut current = bytes(&example("CURRENT_CA_PEM")).unwrap();
        assert_eq!(self_signed(&current), Some(()));
        *current.last_mut().unwrap() ^= 1;
        assert!(self_signed(&current).is_none());
        let intermediate = bytes(&example("INTERMEDIATE_CA_PEM")).unwrap();
        assert!(self_signed(&intermediate).is_none());
    }
    #[test]
    fn one_canonical_public_block_only() {
        let current = example("CURRENT_CA_PEM");
        let der = bytes(&current).unwrap();
        assert_eq!(bytes(&current.replace('\n', "\r\n")), Some(der));
        for invalid in [
            format!("{current}{current}"),
            format!("{current}junk"),
            format!("x{current}"),
            "".into(),
        ] {
            assert_eq!(bytes(&invalid), None);
        }
    }
}
