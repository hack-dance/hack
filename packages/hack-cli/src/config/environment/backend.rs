//! Status describes the chosen strategy. It neither checks availability nor
//! opens the named files, provisions keys, or calls a provider.
mod selection;
use super::*;
use hack_config_compiler::MAX_INPUT_BYTES;
pub use selection::backend_use;
use serde::Deserialize;

const KEY_ENV: &str = "HACK_SECRETS_FILE_KEY";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EncryptedFile {
    path: String,
    key_path: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Cloud {
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<String>,
    secret_prefix: String,
}

#[derive(Serialize, Deserialize)]
struct Settings {
    backend: String,
    #[serde(rename(deserialize = "allowEnvAuthRefs"))]
    allow_env_auth_refs: bool,
    #[serde(rename(deserialize = "storePlaintextInBackend"))]
    store_plaintext_in_backend: bool,
    #[serde(rename(deserialize = "encryptedFile"))]
    encrypted_file: EncryptedFile,
    #[serde(skip_deserializing, default = "key_env")]
    encrypted_file_key_env: &'static str,
    cloud: Cloud,
}

fn key_env() -> &'static str {
    KEY_ENV
}

#[derive(Serialize)]
struct Status<'a> {
    #[serde(flatten)]
    settings: &'a Settings,
    status: Description,
}

#[derive(Serialize)]
struct Description {
    storage_mode: String,
    trust_model: &'static str,
    portability: &'static str,
    plaintext_compatibility: &'static str,
    classification: Classification,
}
#[derive(Serialize)]
struct Classification {
    trust_model: &'static str,
    custody: &'static str,
    portability: &'static str,
    shared_state: &'static str,
}

fn defaults() -> Value {
    serde_json::json!({
        "backend":"keychain","allowEnvAuthRefs":true,"storePlaintextInBackend":false,
        "encryptedFile":{"path":"~/.hack/secrets.enc.json","keyPath":"~/.hack/secrets-file.key"},
        "cloud":{"secretPrefix":"hack"}
    })
}

fn merge(settings: &mut Value, path: &Path) -> Option<()> {
    if inputs::absent(path) {
        return Some(());
    }
    let text = inputs::document(path)??;
    let Ok(doc) = serde_json::from_str::<Value>(&text) else {
        return Some(());
    };
    let Some(layer) = doc.pointer("/controlPlane/secrets") else {
        return Some(());
    };
    // The reference rejects an entire malformed layer, including any other
    // affected subsection. Leave composite schema validation to its owner.
    crate::config::local_control(&doc["controlPlane"])?;
    if let Some(next) = merge_secrets(settings, layer) {
        *settings = next;
    }
    Some(())
}

fn merge_secrets(settings: &Value, layer: &Value) -> Option<Value> {
    let mut next = settings.clone();
    for (key, value) in layer.as_object()? {
        if matches!(key.as_str(), "encryptedFile" | "cloud") {
            let fields = value.as_object()?;
            for (field, v) in fields {
                if matches!(field.as_str(), "provider" | "project") && v.is_null() {
                    return None;
                }
                next[key][field] = v.clone();
            }
        } else {
            next[key] = value.clone();
        }
    }
    let cfg = serde_json::from_value::<Settings>(next.clone()).ok()?;
    if matches!(
        cfg.backend.as_str(),
        "keychain" | "encrypted_file" | "cloud"
    ) && matches!(
        cfg.cloud.provider.as_deref(),
        None | Some("aws" | "gcp" | "azure" | "vault")
    ) {
        Some(next)
    } else {
        None
    }
}

fn strict_layer(value: &Value) -> Option<()> {
    let Some(control) = value
        .as_object()?
        .get("controlPlane")
        .filter(|c| !c.is_null())
    else {
        return Some(());
    };
    let positive = |v: &Value, keys: &[&str]| {
        keys.iter().all(|&k| {
            v.get(k).is_none_or(|n| {
                n.as_u64()
                    .is_some_and(|n| (1..=9_007_199_254_740_991).contains(&n))
            })
        })
    };
    for (key, section) in control.as_object()? {
        section.as_object()?;
        let valid = match key.as_str() {
            "secrets" => true,
            "supervisor" => {
                section.get("enabled").is_none_or(Value::is_boolean)
                    && positive(section, &["maxConcurrentJobs", "logsMaxBytes"])
            }
            "extensions" => section.as_object()?.values().all(|item| {
                item.is_object()
                    && item.get("enabled").is_none_or(Value::is_boolean)
                    && item
                        .get("cliNamespace")
                        .is_none_or(|n| n.as_str().is_some_and(|s| !s.is_empty()))
                    && item.get("config").is_none_or(Value::is_object)
            }),
            "preferences" => [
                ("appearance", &["theme"][..]),
                ("terminal", &["defaultApp"]),
                ("editor", &["defaultApp"]),
                ("agents", &["defaultApp", "binaryPath"]),
                ("sessions", &["provider", "binaryPath"]),
                ("containers", &["provider", "binaryPath"]),
            ]
            .iter()
            .all(|(key, fields)| {
                section.get(*key).is_none_or(|entry| {
                    entry.is_object()
                        && fields
                            .iter()
                            .all(|f| entry.get(*f).is_none_or(Value::is_string))
                })
            }),
            "usage" => positive(section, &["watchIntervalMs", "historySize"]),
            "tui" => section.get("logs").is_none_or(|logs| {
                logs.is_object() && positive(logs, &["maxEntries", "maxLines", "historyTailStep"])
            }),
            "daemon" => {
                section.get("autoStart").is_none_or(Value::is_boolean)
                    && section
                        .get("autostartEngineWaitMs")
                        .is_none_or(|n| n.as_u64().is_some_and(|n| (1..=3_600_000).contains(&n)))
                    && section.get("launchd").is_none_or(|d| {
                        d.is_object()
                            && ["installed", "runAtLoad", "guiSessionOnly"]
                                .iter()
                                .all(|k| d.get(*k).is_none_or(Value::is_boolean))
                    })
            }
            _ => false,
        };
        if !valid {
            return None;
        }
    }
    Some(())
}

#[derive(Clone, Copy)]
pub(crate) enum BackendPurpose {
    Select,
    FindOpener,
    /// Include an inactive file store when auditing its on-disk permissions.
    InspectFiles,
}

/// Retirement cannot silently fall back to global defaults after a bad
/// project layer. A valid but inactive selection is distinct from a failure.
pub(crate) fn file_backend(
    global: &Path,
    project: Option<&Path>,
    purpose: BackendPurpose,
) -> Option<Option<(String, String)>> {
    let mut effective = defaults();
    let local = project.map(|d| d.join("hack.config.json"));
    for path in std::iter::once(global).chain(local.as_deref()) {
        if inputs::absent(path) {
            continue;
        }
        let doc =
            serde_json::from_str::<Value>(&inputs::document(&path.canonicalize().ok()?)??).ok()?;
        // Obsolete or unfamiliar sections cannot authorize a move. They
        // must not hide another checkout's valid store and key either.
        if matches!(purpose, BackendPurpose::Select) {
            strict_layer(&doc)?;
        }
        if let Some(layer) = doc.pointer("/controlPlane/secrets") {
            effective = merge_secrets(&effective, layer)?;
        }
    }
    let cfg: Settings = serde_json::from_value(effective).ok()?;
    Some(
        (cfg.backend != "keychain" || matches!(purpose, BackendPurpose::InspectFiles))
            .then_some((cfg.encrypted_file.path, cfg.encrypted_file.key_path)),
    )
}

fn validated_control(bytes: &[u8]) -> Option<Value> {
    let doc = hack_config_compiler::read_document(bytes).ok()?;
    strict_layer(&doc)?;
    if let Some(layer) = doc.pointer("/controlPlane/secrets") {
        merge_secrets(&defaults(), layer)?;
    }
    Some(doc)
}

/// The daemon client reads only the global layer. A malformed sibling
/// setting can invalidate the whole layer, including an apparent opt-out.
pub(crate) fn daemon_auto_start() -> Option<bool> {
    let path = settings::config_path()?;
    if inputs::absent(&path) {
        return Some(true);
    }
    let doc = validated_control(&settings::read_regular(&path, MAX_INPUT_BYTES).ok()?)?;
    Some(
        doc.pointer("/controlPlane/daemon/autoStart")
            .and_then(Value::as_bool)
            .unwrap_or(true),
    )
}

/// The service may not silently discard a broken control-plane setting
/// and then launch projects using a default engine timeout.
pub(crate) fn login_wait(config: Option<&str>) -> Option<u64> {
    let Some(text) = config else {
        return Some(600_000);
    };
    let doc = validated_control(text.as_bytes())?;
    Some(
        doc.pointer("/controlPlane/daemon/autostartEngineWaitMs")
            .and_then(Value::as_u64)
            .unwrap_or(600_000),
    )
}

fn selected() -> Option<Result<Settings, ()>> {
    let mut effective = defaults();
    let path = match settings::activated_cli_home().ok()? {
        Some(home) => home.join("hack.config.json"),
        None => settings::config_path()?,
    };
    merge(&mut effective, &path)?;
    let cwd = env::current_dir().ok()?;
    for root in cwd.ancestors() {
        let dir = root.join(".hack");
        if !inputs::absent(&dir.join(".internal/legacy-compose-adoption-v1")) {
            return None;
        }
        let config = dir.join("hack.config.json");
        let marked = inputs::present(&config)?
            && serde_json::from_str::<Value>(&inputs::document(&config)??)
                .ok()?
                .get("schema_version")
                .is_some();
        let format = inputs::format_at(root, marked)?;
        if format == inputs::Format::Conflict {
            return Some(Err(()));
        }
        if format == inputs::Format::Native || inputs::present(&dir.join("docker-compose.yml"))? {
            let project = Project::exact(root, &dir)?;
            merge(&mut effective, &dir.join("hack.config.json"))?;
            if !project.unchanged() {
                return None;
            }
            break;
        }
        if !inputs::absent(&root.join(".dev/docker-compose.yml")) {
            return None;
        }
    }
    serde_json::from_value(effective).ok().map(Ok)
}

impl Settings {
    fn describe(&self) -> Description {
        let bundled = self.store_plaintext_in_backend;
        let cloud = self.backend == "cloud";
        let local = self.backend == "keychain";
        let (trust_model, custody, portability, shared_state) = match (bundled, local, cloud) {
            (true, true, _) => (
                "local_only",
                "machine_local",
                "local_only",
                "plaintext_compatible",
            ),
            (true, false, _) => (
                "encrypted_backend_bundle",
                "portable_encrypted_bundle",
                "portable_encrypted_bundle",
                "portable_bundle",
            ),
            (false, _, true) => (
                "local_secret_backend_shim",
                "local_secret_backend_shim",
                "local_only",
                "plaintext_compatible",
            ),
            _ => (
                "local_secret_backend",
                "local_secret_backend",
                "local_only",
                "plaintext_compatible",
            ),
        };
        let classification = Classification {
            trust_model,
            custody,
            portability,
            shared_state,
        };
        let storage_mode = if local {
            "Encrypted OS-managed secret storage".into()
        } else if cloud {
            format!(
                "Provider-targeted shim ({}) backed by a local encrypted file today",
                self.cloud.provider.as_deref().unwrap_or("provider")
            )
        } else {
            "Encrypted local file storage".into()
        };
        let trust_model = if !local && bundled {
            "Portable encrypted bundle"
        } else if cloud {
            "Machine-local secret custody with provider-intent metadata"
        } else {
            "Machine-local secret custody"
        };
        let portability = match (local, cloud, bundled) {
            (true, _, _) => "Not portable by default; values stay on this machine",
            (_, true, true) => {
                "Portable by explicit encrypted bundle and key transfer; cloud mode still resolves through a local encrypted-file shim today and is not broker-managed."
            }
            (_, true, false) => {
                "Not remotely portable yet; current cloud mode validates backend intent rather than publishing values off-machine"
            }
            (_, _, true) => {
                "Portable by explicit encrypted bundle and key transfer; still not broker-managed"
            }
            _ => "Not portable by default; copy and key-sharing are explicit user actions",
        };
        let plaintext_compatibility = if bundled {
            "Secret keys and plain env values are both bundled in this backend, while .hack/.env remains a compatibility output."
        } else {
            "Secret keys use this backend, while non-secret .env-compatible values still live in .hack/.env."
        };
        Description {
            storage_mode,
            trust_model,
            portability,
            plaintext_compatibility,
            classification,
        }
    }

    fn print(&self, json: bool) -> io::Result<ExitCode> {
        let status = self.describe();
        if json {
            output::json(Status {
                settings: self,
                status,
            })?;
        } else {
            output::display::kv(
                "Env/secret backend strategy",
                &[
                    ("backend", &self.backend),
                    ("allow_env_auth_refs", &self.allow_env_auth_refs.to_string()),
                    (
                        "store_plaintext_in_backend",
                        &self.store_plaintext_in_backend.to_string(),
                    ),
                    ("encrypted_file_path", &self.encrypted_file.path),
                    ("encrypted_file_key_path", &self.encrypted_file.key_path),
                    ("encrypted_file_key_env", KEY_ENV),
                    (
                        "cloud_provider",
                        self.cloud.provider.as_deref().unwrap_or_default(),
                    ),
                    (
                        "cloud_project",
                        self.cloud.project.as_deref().unwrap_or_default(),
                    ),
                    ("cloud_secret_prefix", &self.cloud.secret_prefix),
                    ("storage_mode", &status.storage_mode),
                    ("trust_model", status.trust_model),
                    ("portability", status.portability),
                    ("plaintext_compatibility", status.plaintext_compatibility),
                ],
            )?;
        }
        Ok(ExitCode::SUCCESS)
    }
}
pub fn backend_status(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&["json", "no-interactive"]) {
        return None;
    }
    Some(match selected()? {
        Ok(config) => config.print(cmd.flag("json")),
        Err(()) => inputs::conflict(cmd.flag("json")),
    })
}

/// Read both layers at the project selected by the caller. An MCP server
/// can be running in a different checkout, or outside all projects.
pub(super) fn legacy_settings(global: Option<&str>, local: Option<&str>) -> Option<Value> {
    let mut effective = defaults();
    for text in global.into_iter().chain(local) {
        let doc: Value = serde_json::from_str(text).ok()?;
        if let Some(layer) = doc.pointer("/controlPlane/secrets") {
            crate::config::local_control(&doc["controlPlane"])?;
            effective = merge_secrets(&effective, layer)?;
        }
    }
    Some(effective)
}

#[cfg(test)]
mod login_tests {
    use super::login_wait;
    #[test]
    fn invalid_layers_never_authorize_a_default_replay() {
        assert_eq!(login_wait(None), Some(600_000));
        assert_eq!(login_wait(Some("{}")), Some(600_000));
        assert_eq!(
            login_wait(Some(
                r#"{"controlPlane":{"daemon":{"autostartEngineWaitMs":27}}}"#
            )),
            Some(27)
        );
        for bad in [
            "[",
            "[]",
            r#"{"controlPlane":{"secrets":{"backend":"wrong"}}}"#,
            r#"{"controlPlane":{"daemon":{"autoStart":1}}}"#,
            r#"{"controlPlane":{"daemon":{"autostartEngineWaitMs":0}}}"#,
            r#"{"controlPlane":{"daemon":{"autostartEngineWaitMs":3600001}}}"#,
        ] {
            assert_eq!(login_wait(Some(bad)), None);
        }
    }
}
