//! Compare value-free fingerprints with the launch. A verified difference
//! is final. Only an inconclusive daemon identity read gets a second probe.
use super::super::client::{Client, PROTOCOL};
use crate::{host::Program, process::Task, settings};
use hack_runtime_core::Hex;
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::OpenOptions,
    io,
    os::unix::fs::{FileExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

pub(in crate::compose) struct Evidence {
    id: String,
    settings: Option<String>,
    daemon: Option<String>,
    unverified: bool,
}

pub(in crate::compose) fn fingerprint(id: &str, domain: &[u8], bytes: &[u8]) -> String {
    let mut digest = Hmac::<Sha256>::new_from_slice(id.as_bytes()).expect("HMAC key");
    digest.update(domain);
    digest.update(bytes);
    format!("{:x}", Hex(digest.finalize().into_bytes()))
}

// Docker's config and context files can be managed symlinks. Match the
// launch reader: follow the link, inspect the opened descriptor and read
// once, with a spare byte to detect growth. Absent or unusable metadata
// contributes the same default as an empty document to the fingerprint.
fn metadata(path: &Path) -> Option<Value> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
        .ok()?;
    let info = file.metadata().ok()?;
    if !info.is_file() || info.len() > 1024 * 1024 {
        return None;
    }
    let len = info.len() as usize;
    let mut bytes = vec![0; len + 1];
    if file.read_at(&mut bytes, 0).ok()? != len {
        return None;
    }
    let doc: Value = serde_json::from_str(&String::from_utf8_lossy(&bytes[..len])).ok()?;
    doc.is_object().then_some(doc)
}

impl Client<'_> {
    // Check before any Docker probe so an unrepresentable path cannot
    // be mistaken for a confirmed change of connection.
    pub(in crate::compose) fn selection_dir(&self) -> Option<PathBuf> {
        let path = |key: &str| {
            self.globals
                .get(key)
                .map(std::ffi::OsString::from)
                .or_else(|| env::var_os(key))
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        };
        let dir = path("DOCKER_CONFIG")
            .unwrap_or_else(|| path("HOME").unwrap_or_default().join(".docker"));
        settings::absolute(&self.cwd.join(dir))
    }
}

// Only currentContext and the selected endpoint enter the digest. Never
// emit, forward or persist the Docker config or any unselected fields.
fn selection(client: &Client, id: &str) -> Option<String> {
    selection_endpoint(client, id).map(|(hash, _)| hash)
}

pub(in crate::compose) fn selection_endpoint(
    client: &Client,
    id: &str,
) -> Option<(String, Option<PathBuf>)> {
    let config = client.selection_dir()?;
    let get = |key: &str| {
        client
            .globals
            .get(key)
            .cloned()
            .or_else(|| env::var(key).ok())
            .filter(|s| !s.is_empty())
    };
    let host = get("DOCKER_HOST");
    let context = if let Some(context) = get("DOCKER_CONTEXT") {
        context
    } else if host.is_some() {
        "default".to_owned()
    } else {
        metadata(&config.join("config.json")).unwrap_or_default()["currentContext"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("default")
            .to_owned()
    };
    let endpoint = if context == "default" {
        json!(host.as_deref().unwrap_or("unix:///var/run/docker.sock"))
    } else {
        let key = format!("{:x}", Hex(Sha256::digest(context.as_bytes())));
        let doc =
            metadata(&config.join("contexts/meta").join(key).join("meta.json")).unwrap_or_default();
        let docker = &doc["Endpoints"]["docker"];
        if docker.is_object() {
            json!([docker["Host"].as_str(), docker["SkipTLSVerify"] == true])
        } else {
            Value::Null
        }
    };
    let socket = if [
        "DOCKER_TLS",
        "DOCKER_TLS_VERIFY",
        "DOCKER_CUSTOM_HEADERS",
        "DOCKER_CERT_PATH",
        "DOCKER_API_VERSION",
    ]
    .iter()
    .any(|name| get(name).is_some())
    {
        None
    } else {
        endpoint
            .as_str()
            .or_else(|| endpoint.get(0)?.as_str())
            .filter(|value| crate::compose::client::local_endpoint(value))
            .and_then(|value| settings::trim(value).strip_prefix("unix://"))
            .map(PathBuf::from)
    };
    let names: Vec<_> = PROTOCOL.selection.iter().map(|key| get(key)).collect();
    let bytes = serde_json::to_vec(&(names, config, context, endpoint)).ok()?;
    Some((
        fingerprint(id, b"hack.docker-engine-selection.v1\0", &bytes),
        socket,
    ))
}

pub(in crate::compose) fn identity(client: &Client) -> Result<String, &'static str> {
    let mut command =
        Program::isolated(&client.helper(&["info", "--format", "{{.ID}}"])).ok_or("failed")?;
    let reply = Task::capture_bounded(
        &mut command,
        &[],
        client.signal,
        Duration::from_millis(PROTOCOL.daemon_timeout_ms),
        1024,
        1024,
    )
    .map_err(|e| {
        if e.kind() == io::ErrorKind::TimedOut {
            "timeout"
        } else {
            "failed"
        }
    })?;
    if !reply.status.success() {
        return Err("failed");
    }
    let id = settings::trim(std::str::from_utf8(&reply.stdout).map_err(|_| "invalid ID")?);
    if matches!(id, "" | "null" | "<no value>" | "<nil>") {
        return Err("no daemon ID");
    }
    if !(4..=160).contains(&id.len())
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b":-".contains(&b))
    {
        return Err("invalid ID");
    }
    Ok(id.to_owned())
}

impl Evidence {
    pub(in crate::compose) fn verified_daemon(&self, client: &Client) -> Option<String> {
        self.check_settings(client).ok()?;
        let daemon = identity(client).ok()?;
        let observed = fingerprint(&self.id, b"hack.docker-daemon-id.v1\0", daemon.as_bytes());
        (self.daemon.as_ref() == Some(&observed) && !self.unverified).then_some(daemon)
    }

    pub(in crate::compose) fn launch(&self) -> Option<Value> {
        Some(
            json!({"launchId":self.id,"dockerEngineSelection":self.settings.as_ref()?,"dockerDaemonIdentity":self.daemon.as_ref()?}),
        )
    }

    pub(in crate::compose) fn launch_id(&self) -> &str {
        &self.id
    }

    pub(super) fn read(row: &Value) -> Option<Self> {
        let get = |key: &str| {
            row[key]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let settings = get("dockerEngineSelection");
        let daemon = get("dockerDaemonIdentity");
        let id = get("launchId").unwrap_or_default();
        if id.is_empty() && (daemon.is_some() || settings.is_some()) {
            return None;
        }
        Some(Self {
            id,
            settings,
            daemon,
            unverified: row["dockerDaemonIdentityState"] == "unverified",
        })
    }

    pub(in crate::compose) fn capture(client: &Client) -> Result<Self, String> {
        let missing = || {
            "Could not verify the Docker daemon before starting this copy. Check Docker and retry."
                .to_owned()
        };
        let id = crate::process::uuid().map_err(|_| missing())?;
        let settings = selection(client, &id).ok_or_else(missing)?;
        let daemon = identity(client)
            .or_else(|_| identity(client))
            .map_err(|_| missing())?;
        let selected = Self {
            daemon: Some(fingerprint(
                &id,
                b"hack.docker-daemon-id.v1\0",
                daemon.as_bytes(),
            )),
            id,
            settings: Some(settings),
            unverified: false,
        };
        selected.check_settings(client)?;
        Ok(selected)
    }
    pub(in crate::compose) fn check_settings(&self, client: &Client) -> Result<(), String> {
        if let Some(expected) = &self.settings
            && selection(client, &self.id).as_ref() != Some(expected)
        {
            return Err("The runtime now has different Docker connection settings. Restore the connection and retry.".to_owned());
        }
        Ok(())
    }

    pub(in crate::compose) fn verify(&self, client: &Client) -> Result<(), String> {
        if let Some(expected) = &self.settings
            && selection(client, &self.id).as_ref() != Some(expected)
        {
            return Err("This copy was started with different Docker connection settings. Restore those settings before changing the running copy.".to_owned());
        }
        if self.unverified {
            return Err(
                "The Docker daemon could not be verified when this copy started.".to_owned(),
            );
        }
        let Some(expected) = &self.daemon else {
            return Ok(());
        };
        let daemon = identity(client).or_else(|_| identity(client)).map_err(|reason| {
            format!("Could not verify the Docker daemon after two attempts (timeout {} ms per attempt, last result: {reason}). Run `docker info --format '{{{{.ID}}}}'` with the same Docker settings, then retry the original command.", PROTOCOL.daemon_timeout_ms)
        })?;
        let observed = fingerprint(&self.id, b"hack.docker-daemon-id.v1\0", daemon.as_bytes());
        if &observed != expected {
            let recorded = if expected.len() == 64
                && expected
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            {
                expected.as_str()
            } else {
                "invalid fingerprint"
            };
            return Err(format!(
                "This copy is using a different Docker daemon (recorded fingerprint: {recorded}, observed fingerprint: {observed}). Restore the original Docker daemon before retrying."
            ));
        }
        Ok(())
    }
}
