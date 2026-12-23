//! The public env list document predates the command envelope. Preserve the
//! wire fields and storage classifications, including the opt-in terminal fields.
use super::{Overlay, Path, PathBuf, Report, Serialize, io, output};

#[derive(Serialize, Clone, Copy)]
struct Classification {
    trust_model: &'static str,
    custody: &'static str,
    portability: &'static str,
    shared_state: &'static str,
}

const MANAGED: Classification = Classification {
    trust_model: "repo_managed_env_config",
    custody: "repo_tracked_env_config",
    portability: "portable_with_out_of_band_key",
    shared_state: "repo_managed_overlay",
};
const EXTERNAL: Classification = Classification {
    trust_model: "external_secret_reference",
    custody: "external_secret_provider",
    portability: "portable_with_provider_access",
    shared_state: "repo_managed_overlay",
};
const PLAIN: Classification = Classification {
    trust_model: "compatibility_output",
    custody: "local_plaintext_file",
    portability: "local_only",
    shared_state: "compatibility_only",
};
const KEY: Classification = Classification {
    trust_model: "local_secret_key",
    custody: "local_secret_key",
    portability: "local_only",
    shared_state: "local_only",
};

#[derive(Serialize)]
struct Status {
    #[serde(flatten)]
    classification: Classification,
    summary: &'static str,
    detail: &'static str,
}

#[derive(Serialize)]
struct Storage<'a> {
    local_plaintext: Plaintext<'a>,
    local_secrets: Secrets,
    portable_state: Portable,
    compatibility_mode: Compatibility<'a>,
}
#[derive(Serialize)]
struct Plaintext<'a> {
    path: &'a Path,
    exists: bool,
    trust_model: &'static str,
    mirrored_to_backend: bool,
    fallback: Fallback,
    classification: Classification,
}
#[derive(Serialize)]
struct Fallback {
    enabled: bool,
    source: &'static str,
    trust_model: &'static str,
    classification: Classification,
}
#[derive(Serialize)]
struct Secrets {
    backend: &'static str,
    location: String,
    mode: &'static str,
    provider: Option<&'static str>,
    trust_model: &'static str,
    classification: Classification,
}
#[derive(Serialize)]
struct Portable {
    status: &'static str,
    trust_model: &'static str,
    message: &'static str,
    classification: Classification,
}
#[derive(Serialize)]
struct Compatibility<'a> {
    plaintext_target: &'a Path,
    secret_backend: &'static str,
    plaintext_mirrored_to_backend: bool,
    summary: &'static str,
}

impl<'a> Storage<'a> {
    fn new(env_file: &'a Path, root: &Path, exists: bool) -> Self {
        Self {
            local_plaintext: Plaintext {
                path: env_file,
                exists,
                trust_model: PLAIN.trust_model,
                mirrored_to_backend: false,
                fallback: Fallback {
                    enabled: false,
                    source: "none",
                    trust_model: "none",
                    classification: PLAIN,
                },
                classification: PLAIN,
            },
            local_secrets: Secrets {
                backend: "project_key",
                location: format!(
                    "{} or HACK_ENV_SECRET_KEY",
                    root.join(".hack.secret.key").display()
                ),
                mode: "file_or_env",
                provider: None,
                trust_model: KEY.trust_model,
                classification: KEY,
            },
            portable_state: Portable {
                status: "repo_overlay_files",
                trust_model: MANAGED.trust_model,
                message: "Canonical values live in .hack/hack.env.default.yaml and optional overlay files. Share the decryption key out of band with .hack.secret.key or HACK_ENV_SECRET_KEY.",
                classification: MANAGED,
            },
            compatibility_mode: Compatibility {
                plaintext_target: env_file,
                secret_backend: "project_key",
                plaintext_mirrored_to_backend: false,
                summary: "Runtime injects env directly from hack.env.*.yaml by default; .hack/.env is only written by `hack env materialize`.",
            },
        }
    }
}

#[derive(Serialize)]
struct Variable<'a> {
    key: &'a str,
    required: bool,
    source: &'static str,
    services: Option<[&'a str; 1]>,
    resolved_from: &'static str,
    storage: Location<'a>,
    has_value: bool,
    layer: &'a Path,
    scope: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    external: Option<super::External<'a>>,
}
#[derive(Serialize)]
struct Location<'a> {
    kind: &'static str,
    backend: &'static str,
    location: &'a str,
    mode: &'static str,
    trust_model: &'static str,
    classification: Classification,
}
#[derive(Serialize)]
struct Selection<'a> {
    requested: Option<&'a str>,
    default: Option<&'a str>,
    effective: Option<&'a str>,
    overlay_path: Option<PathBuf>,
    overlay_exists: bool,
}
#[derive(Serialize)]
struct Document<'a> {
    project: &'a str,
    env_selection: Selection<'a>,
    format: &'static str,
    key_state: &'static str,
    key_source: &'a super::keys::PublicSource,
    overlays: &'a [Overlay],
    status: Status,
    storage: Storage<'a>,
    files: &'a [&'a Path],
    scopes: &'a [&'a str],
    unknown_scopes: &'a [&'a str],
    selected_scope: &'a str,
    vars: Vec<Variable<'a>>,
    missing_required: [&'a str; 0],
    #[serde(skip_serializing_if = "Option::is_none")]
    materialized_keys: Option<Vec<&'a str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    materialized: Option<std::collections::BTreeMap<&'a str, &'a str>>,
}

impl Report<'_> {
    pub(super) fn list_json(&self, values: &super::plain::Values) -> io::Result<()> {
        let path = self.project.project.dir.join(".env");
        let reveal = matches!(self.request.disclosure, super::plain::Disclosure::Terminal);
        let location = self.paths(", ");
        let vars = self
            .vars
            .iter()
            .map(|(key, var)| {
                let classification = if var.reference.is_some() {
                    EXTERNAL
                } else if var.secret {
                    MANAGED
                } else {
                    PLAIN
                };
                Variable {
                    key,
                    required: false,
                    source: if var.secret { "keychain" } else { "plain_env" },
                    services: (var.scope != "global").then_some([var.scope]),
                    resolved_from: "project_env_config",
                    storage: Location {
                        kind: if var.secret { "secret" } else { "plaintext" },
                        backend: "project_env_config",
                        location: &location,
                        mode: "yaml",
                        trust_model: classification.trust_model,
                        classification,
                    },
                    has_value: true,
                    layer: var.path,
                    scope: var.scope,
                    external: var.reference.map(|reference| super::External {
                        provider: super::super::reference::provider(reference).unwrap_or_default(),
                        reference: None,
                    }),
                    value: if var.reference.is_some() || var.secret && !reveal {
                        None
                    } else {
                        values.get(*key).map(|v| v.as_str())
                    },
                }
            })
            .collect();
        let probe = self.probe.as_ref().ok_or(io::ErrorKind::InvalidData)?;
        output::json(Document {
            project: &self.project.name,
            env_selection: Selection {
                requested: self.request.requested.as_ref().and_then(|s| s.as_deref()),
                default: self.project.overlay.as_deref(),
                effective: self.effective,
                overlay_path: self
                    .effective
                    .map(|s| self.project.project.dir.join(format!("hack.env.{s}.yaml"))),
                overlay_exists: self.overlay_exists,
            },
            format: "project_env_config_v1",
            key_state: probe.state,
            key_source: &probe.source,
            overlays: &self.overlays,
            status: Status {
                classification: MANAGED,
                summary: "Project env config overlays",
                detail: "Hack is reading canonical .hack/hack.env.default.yaml and optional .hack/hack.env.<overlay>.yaml files directly. Runtime injection is the default path; .hack/.env is only a manual compatibility output.",
            },
            storage: Storage::new(
                &path,
                &self.project.project.root,
                !self.materialized.is_empty(),
            ),
            files: &self.files,
            scopes: &self.scopes,
            unknown_scopes: &self.unknown,
            selected_scope: self.request.scope,
            vars,
            missing_required: [],
            materialized_keys: (!reveal)
                .then(|| self.materialized.keys().map(String::as_str).collect()),
            materialized: reveal.then(|| {
                self.materialized
                    .iter()
                    .map(|(key, value)| (key.as_str(), value.as_str()))
                    .collect()
            }),
        })
    }
}
