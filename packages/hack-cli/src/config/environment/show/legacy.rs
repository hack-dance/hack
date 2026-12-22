//! Legacy contract reports use the same public storage labels as the
//! TypeScript CLI. Keep classification independent of disclosure.
use super::{Request, Selection, plain::Disclosure};
use crate::{
    config::environment::migration::{ContractReport, ContractRow},
    output,
};
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    path::Path,
    process::ExitCode,
};

fn classification(trust: &str, custody: &str, portability: &str, state: &str) -> Value {
    json!({"trust_model":trust,"custody":custody,"portability":portability,"shared_state":state})
}
fn plain_class() -> Value {
    classification(
        "unenforced_plaintext_file",
        "local_plaintext_file",
        "local_only",
        "plaintext_compatible",
    )
}
fn fallback() -> Value {
    classification(
        "ambient_process_env",
        "ambient_process_env",
        "local_only",
        "local_only",
    )
}
fn secret_class() -> Value {
    classification(
        "local_secret_backend",
        "local_secret_backend",
        "local_only",
        "local_only",
    )
}

struct View<'a> {
    selected: &'a Selection,
    request: &'a Request<'a>,
    data: &'a ContractReport,
    effective: Option<&'a str>,
    scoped: bool,
}

impl View<'_> {
    fn bundled(&self) -> bool {
        self.data.portable && self.data.backend != "keychain"
    }
    fn aggregate(&self) -> Value {
        if self.bundled() {
            classification(
                "encrypted_backend_bundle",
                "portable_encrypted_bundle",
                "portable_encrypted_bundle",
                "portable_bundle",
            )
        } else {
            classification(
                "local_only",
                "machine_local",
                "local_only",
                "plaintext_compatible",
            )
        }
    }
    fn status(&self) -> Value {
        let mut status = self.aggregate();
        let (summary, detail) = if self.bundled() {
            (
                "Portable encrypted env bundle",
                "Hack can move this env set by copying the encrypted bundle and key, but the values are still not broker-managed shared env state.",
            )
        } else {
            (
                "Local-only env with plaintext compatibility",
                "Hack still materializes plain env values to .hack/.env for compatibility, and this repo is not using broker-managed shared env custody.",
            )
        };
        status["summary"] = json!(summary);
        status["detail"] = json!(detail);
        status
    }
    fn portable(&self) -> (&'static str, &'static str, &'static str) {
        if self.bundled() {
            (
                "backend_bundle",
                "encrypted_backend_bundle",
                "Plaintext and secret env values are bundled in the encrypted backend. Share the encrypted file and key to move the full env set across machines.",
            )
        } else if self.data.portable {
            (
                "backend_bundle",
                "local_only",
                "Plaintext and secret env values are bundled in the keychain backend, but that backend remains machine-local.",
            )
        } else {
            (
                "not_configured",
                "local_only",
                "Project env values are not portable across machines by default. Portable encrypted bundles are not configured yet.",
            )
        }
    }
    fn storage(&self) -> Value {
        let dir = &self.selected.project.dir;
        let path = dir.join(".env");
        let (status, trust, message) = self.portable();
        let summary = if self.data.portable {
            "Plaintext values are bundled in the configured backend and materialize to .hack/.env for compatibility."
        } else {
            "Plaintext values materialize to .hack/.env and secret values materialize to the configured secret backend."
        };
        json!({
            "contract":{"path":dir.join("hack.env.json"),"trust_model":"committed_no_values",
                "classification":classification("committed_no_values","metadata_only","contract_only","local_only")},
            "local_plaintext":{"path":path,"exists":self.data.env_exists,"trust_model":"unenforced_plaintext_file",
              "mirrored_to_backend":self.data.portable,"classification":plain_class(),
              "fallback":{"enabled":true,"source":"process_env","trust_model":"ambient_process_env","classification":fallback()}},
            "local_secrets":{"backend":self.data.backend,"location":self.data.location,"mode":"native","provider":null,
              "trust_model":"local_secret_backend","classification":secret_class()},
            "portable_state":{"status":status,"trust_model":trust,"message":message,"classification":self.aggregate()},
            "compatibility_mode":{"plaintext_target":path,"secret_backend":self.data.backend,
              "plaintext_mirrored_to_backend":self.data.portable,"summary":summary}
        })
    }
    fn origin(&self, row: &ContractRow, path: &Path) -> Value {
        let (backend, location, mode, class) = if row.secret {
            (
                self.data.backend.as_str(),
                json!(self.data.location),
                "native",
                secret_class(),
            )
        } else {
            match row.resolved {
                Some("process") => ("process_env", json!("process.env"), "ambient", fallback()),
                Some("portable_backend") => (
                    self.data.backend.as_str(),
                    json!(self.data.location),
                    "native",
                    self.aggregate(),
                ),
                _ => (
                    "dotenv",
                    json!(path),
                    if self.data.env_exists {
                        "file"
                    } else {
                        "derived"
                    },
                    plain_class(),
                ),
            }
        };
        json!({"kind":if row.secret{"secret"}else{"plaintext"},"backend":backend,"location":location,
            "mode":mode,"trust_model":class["trust_model"],"classification":class})
    }
    fn layer(&self, row: &ContractRow) -> Option<String> {
        if row.resolved != Some("dotenv") {
            return row.resolved.map(str::to_owned);
        }
        let path = if row.overlay {
            self.data.overlay_path.clone()?
        } else {
            self.selected.project.dir.join(".env")
        };
        Some(path.display().to_string())
    }
    fn rows(&self) -> impl Iterator<Item = &ContractRow> {
        self.data.rows.iter().filter(|v| {
            !self.scoped
                || v.services.as_ref().is_none_or(|names| {
                    self.request.scope != "global" && names.iter().any(|s| s == self.request.scope)
                })
        })
    }
    fn row_json(&self, row: &ContractRow) -> Value {
        let mut data = json!({"key":row.key,"required":row.required,"source":source(row),
            "storage":self.origin(row,&self.selected.project.dir.join(".env")),"services":row.services,
            "resolved_from":row.resolved,"has_value":row.value.is_some(),"scope":row.services.as_ref().map_or_else(||json!(["global"]),|v|json!(v)),
            "layer":self.layer(row)});
        if matches!(self.request.disclosure, Disclosure::Terminal)
            || matches!(self.request.disclosure, Disclosure::List)
                && !row.secret
                && row.resolved == Some("dotenv")
        {
            data["value"] = json!(row.value.as_deref());
        }
        data
    }
    fn list(&self, json: bool) -> io::Result<ExitCode> {
        let missing: Vec<_> = self
            .rows()
            .filter(|r| r.required && r.value.is_none())
            .map(|r| r.key.as_str())
            .collect();
        if json {
            let vars: Vec<_> = self.rows().map(|r| self.row_json(r)).collect();
            output::json(json!({"project":self.selected.name,"env_selection":{
                 "requested":self.request.requested.as_ref().and_then(|s|s.as_deref()),"default":self.selected.overlay,
                 "effective":self.effective,"overlay_path":self.data.overlay_path,"overlay_exists":self.data.overlay_exists},
                 "status":self.status(),"key_state":"not_checked","key_source":{"kind":"secret_store","backend":self.data.backend},
                 "storage":self.storage(),"warnings":self.data.warnings,"vars":vars,"missing_required":missing}))?;
        } else {
            self.display()?;
            if !missing.is_empty() {
                output::diagnostic(&format!(
                    "WARN: Missing required env: {}",
                    missing.join(", ")
                ));
            }
        }
        Ok(if missing.is_empty() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        })
    }
    fn display(&self) -> io::Result<()> {
        let dir = &self.selected.project.dir;
        let contract = dir.join("hack.env.json");
        let env = match (self.effective, &self.data.overlay_path) {
            (Some(name), Some(path)) => {
                format!("{name} (base .hack/.env overlaid by {})", path.display())
            }
            _ => "base (.hack/.env only)".to_owned(),
        };
        let secret = if self.data.backend == "keychain" {
            "encrypted by the OS keychain"
        } else {
            "encrypted local file"
        };
        let (status, trust, message) = self.portable();
        output::display::kv(
            "Env storage",
            &[
                ("env_selection", &env),
                (
                    "contract",
                    &format!(
                        "{} (committed metadata only; no values are stored here)",
                        contract.display()
                    ),
                ),
                (
                    "local_plaintext",
                    &format!(
                        "{} ({} plaintext compatibility file for plain_env; existing .env-style workflows still work and gitignore is recommended but not enforced)",
                        dir.join(".env").display(),
                        if self.data.env_exists {
                            "present"
                        } else {
                            "missing"
                        }
                    ),
                ),
                (
                    "local_fallback",
                    "process_env (ambient plaintext fallback when .hack/.env does not provide a plain_env value)",
                ),
                (
                    "local_secrets",
                    &format!(
                        "{} @ {} (native) ({secret}; machine-local secret storage)",
                        self.data.backend, self.data.location
                    ),
                ),
                (
                    "compatibility_mode",
                    "Plaintext values materialize to .hack/.env. Secret values materialize to the configured secret backend. This preserves current local runtime behavior while portable env stays opt-in.",
                ),
                ("portable_state", &format!("{status} ({trust}) — {message}")),
            ],
        )?;
        let mut out = io::stdout().lock();
        if self.rows().next().is_none() {
            return writeln!(
                out,
                "No {} contract found (or it has no vars).",
                contract.display()
            );
        }
        if !self.data.warnings.is_empty() {
            writeln!(out, "\nWarnings")?;
            for w in &self.data.warnings {
                output::diagnostic(&format!("WARN: {}", w["message"].as_str().unwrap()));
            }
        }
        writeln!(out, "\nResolved env vars")?;
        for row in self.rows() {
            let value = match self.request.disclosure {
                Disclosure::Terminal => row.value.as_deref().map(String::as_str).unwrap_or(""),
                _ if row.value.is_some() => "set",
                _ => "unset",
            };
            let store = if row.secret {
                format!("secret:{}", self.data.backend)
            } else if row.resolved == Some("process") {
                "plaintext:process_env".to_owned()
            } else if row.resolved == Some("portable_backend") {
                format!("plaintext:{} [bundle]", self.data.backend)
            } else {
                "plaintext:.hack/.env".into()
            };
            writeln!(
                out,
                "{}\t{}\t{}\t{store}\t{}\t{}\t{value}\t{}",
                row.key,
                if row.required { "required" } else { "optional" },
                source(row),
                row.resolved.unwrap_or("missing"),
                row.services
                    .as_ref()
                    .map_or_else(|| "*".into(), |ss| ss.join(",")),
                self.layer(row).as_deref().unwrap_or("unknown")
            )?;
        }
        Ok(())
    }

    fn explain(&self, key: &str, machine: bool) -> io::Result<ExitCode> {
        let dir = &self.selected.project.dir;
        let scope = self.request.scope;
        let state = self.data.rows.iter().find(|r| r.key == key);
        let secret = state.is_some_and(|r| r.secret);
        let selected = state.filter(|r| {
            r.services
                .as_ref()
                .is_none_or(|names| names.iter().any(|s| s == scope))
        });
        let from = selected.map(|r| r.resolved.unwrap_or(source(r)));
        let available = selected.is_some_and(|r| r.value.is_some());
        let delivery: &[&str] = if !available {
            &[]
        } else if self.request.target == "host" {
            &["host", "lifecycle"]
        } else {
            &["compose"]
        };
        let effective = selected.map(|_| scope);
        let precedence = [
            dir.join("hack.env.json").display().to_string(),
            dir.join(".env").display().to_string(),
            "process environment".to_owned(),
            "secret backend".to_owned(),
        ];
        if machine {
            output::json(
                json!({"key":key,"available":available,"secret":secret,"format":"legacy_env_contract","environment":self.effective,
                "requested_scope":scope,"effective_scope":effective,"target":self.request.target,"delivered_to":delivery,"source":from,"precedence":precedence}),
            )?;
        } else {
            let yes = |b| if b { "yes" } else { "no" };
            writeln!(
                io::stdout().lock(),
                "key\t{key}\navailable\t{}\nsecret\t{}\nenvironment\t{}\nrequested_scope\t{scope}\neffective_scope\t{}\ntarget\t{}\ndelivered_to\t{}\nsource\t{}\nprecedence\t{}",
                yes(available),
                yes(secret),
                self.effective.unwrap_or("base"),
                effective.unwrap_or("none"),
                self.request.target,
                if available {
                    delivery.join(",")
                } else {
                    "none".to_owned()
                },
                from.unwrap_or("none"),
                precedence.join(" -> ")
            )?;
        }
        Ok(ExitCode::SUCCESS)
    }
}
fn source(row: &ContractRow) -> &'static str {
    if row.secret { "keychain" } else { "plain_env" }
}

pub(super) fn render(
    selected: &Selection,
    request: &Request<'_>,
    data: &ContractReport,
    effective: Option<&str>,
    scoped: bool,
    machine: bool,
) -> io::Result<ExitCode> {
    let view = View {
        selected,
        request,
        data,
        effective,
        scoped,
    };
    if let Some(key) = request.key {
        view.explain(key, machine)
    } else {
        view.list(machine)
    }
}
