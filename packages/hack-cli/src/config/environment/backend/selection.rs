//! Persist global selection before optional, explicitly requested key provisioning.
use super::*;
use crate::{config::edit::Edit, output::Item};
use crate::{
    inputs::Prior,
    secrets::store::{self, Provision},
};

fn global(path: &Path) -> Option<Settings> {
    let mut data = defaults();
    merge(&mut data, path)?;
    serde_json::from_value(data).ok()
}

fn normalized(path: &Path, value: &str, key: bool) -> Option<String> {
    match (key, value) {
        (false, ".hack-secrets.enc.json") => return Some("~/.hack/secrets.enc.json".into()),
        (true, ".hack-secrets-file.key") => return Some("~/.hack/secrets-file.key".into()),
        _ => {}
    }
    if value == "~" || value.starts_with("~/") || value.starts_with('/') {
        return Some(value.into());
    }
    let full = settings::absolute(&path.parent()?.join(value))?;
    let home = PathBuf::from(settings::var("HOME")?);
    if !home.is_absolute() {
        return None;
    }
    if let Ok(child) = full.strip_prefix(home)
        && !child.as_os_str().is_empty()
    {
        return Some(format!("~/{}", child.to_str()?));
    }
    Some(full.to_str()?.to_owned())
}

fn put(edit: &mut Edit, key: &str, value: &str) -> Option<()> {
    let path = format!("controlPlane.secrets.{key}")
        .split('.')
        .map(str::to_owned)
        .collect::<Vec<_>>();
    edit.put(&path, Item::Text(value.into())).ok()
}

fn print(
    config: &Settings,
    json: bool,
    backend: &str,
    provision: Option<&Provision>,
) -> io::Result<ExitCode> {
    if json {
        #[derive(Serialize)]
        struct Updated<'a> {
            backend: &'a str,
            allow_env_auth_refs: bool,
            store_plaintext_in_backend: bool,
            encrypted_file: &'a EncryptedFile,
            encrypted_file_key_env: &'static str,
            encrypted_file_key_provisioned: Option<&'a Provision>,
            cloud: &'a Cloud,
        }
        output::json(Updated {
            backend: &config.backend,
            allow_env_auth_refs: config.allow_env_auth_refs,
            store_plaintext_in_backend: config.store_plaintext_in_backend,
            encrypted_file: &config.encrypted_file,
            encrypted_file_key_env: KEY_ENV,
            encrypted_file_key_provisioned: provision,
            cloud: &config.cloud,
        })?;
    } else {
        output::display::kv(
            "Env/secret backend updated",
            &[
                ("backend", &config.backend),
                ("encrypted_file_path", &config.encrypted_file.path),
                ("encrypted_file_key_path", &config.encrypted_file.key_path),
                ("encrypted_file_key_env", KEY_ENV),
                (
                    "encrypted_file_key_source",
                    provision.map_or("", |p| p.source),
                ),
                (
                    "cloud_provider",
                    config.cloud.provider.as_deref().unwrap_or_default(),
                ),
                (
                    "cloud_project",
                    config.cloud.project.as_deref().unwrap_or_default(),
                ),
                ("cloud_secret_prefix", &config.cloud.secret_prefix),
            ],
        )?;
        if let Some(p) = provision {
            output::text(&format!(
                "Provisioned stable encrypted backend key at {} ({}).",
                p.key_path.display(),
                p.source
            ))?;
        } else if backend == "encrypted_file" {
            output::text(&format!(
                "Set {KEY_ENV} or provision {} to avoid repeated macOS keychain prompts for encrypted file backend key access.",
                config.encrypted_file.key_path
            ))?;
        } else {
            output::text(
                "Secret writes now use the configured backend for keychain-sourced env values.",
            )?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

pub fn backend_use(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&[
        "@backend",
        "provider",
        "store-path",
        "key-path",
        "provision-key",
        "secret-project",
        "secret-prefix",
        "json",
        "no-interactive",
    ]) {
        return None;
    }
    let json = cmd.flag("json");
    let backend = settings::trim(cmd.value("@backend")?);
    let option = |name: &str| {
        cmd.value(name)
            .map(settings::trim)
            .filter(|s| !s.is_empty())
    };
    let provider = option("provider");
    if !matches!(backend, "keychain" | "encrypted_file" | "cloud") {
        return Some(output::usage(
            json,
            &cmd.path,
            &format!(
                "Invalid backend \"{backend}\". Expected one of: keychain, encrypted_file, cloud"
            ),
        ));
    }
    if let Some(p) = provider
        && !matches!(p, "aws" | "gcp" | "azure" | "vault")
    {
        return Some(output::usage(
            json,
            &cmd.path,
            &format!("Invalid --provider \"{p}\". Expected one of: aws, gcp, azure, vault"),
        ));
    }
    if backend == "cloud" && provider.is_none() {
        return Some(output::usage(
            json,
            &cmd.path,
            "Cloud backend requires --provider <aws|gcp|azure|vault>.",
        ));
    }
    let requested = backend == "encrypted_file" && cmd.flag("provision-key");
    // Unlike status, use reports the global selection, even from a
    // checkout that overrides it. Never probe or edit the local project.
    let path = settings::config_path()?;
    global(&path)?;
    let mut edit = Edit::read(&path)?;
    put(&mut edit, "backend", backend)?;
    if backend == "encrypted_file" {
        if let Some(store) = option("store-path") {
            put(
                &mut edit,
                "encryptedFile.path",
                &normalized(&path, store, false)?,
            )?;
        }
        if let Some(key) = option("key-path") {
            put(
                &mut edit,
                "encryptedFile.keyPath",
                &normalized(&path, key, true)?,
            )?;
        }
    }
    if backend == "cloud" {
        put(&mut edit, "cloud.provider", provider?)?;
        if let Some(s) = option("secret-project") {
            put(&mut edit, "cloud.project", s)?;
        }
        if let Some(s) = option("secret-prefix") {
            put(&mut edit, "cloud.secretPrefix", s)?;
        }
    }
    let next = edit.encode()?;
    let signals = QuitSignals::listen().ok()?;
    let published = edit.file.publish(&next, &signals.status, || {
        (settings::config_path()? == path).then_some(())
    });
    if let Some(code) = bundle::interrupted(&signals.status) {
        return Some(Ok(code));
    }
    if published.is_ok()
        && let Some(current) = global(&path)
    {
        if !requested {
            return Some(print(&current, json, backend, None));
        }
        if let Some(selected) = Prior::read(&path)
            && selected.text.as_ref() == Some(&next)
        {
            let result = store::provision(
                &current.encrypted_file.key_path,
                &current.encrypted_file.path,
                &path,
                &signals.status,
                || {
                    (settings::config_path()? == path && Prior::read(&path)? == selected)
                        .then_some(())
                },
            );
            if let Some(code) = bundle::interrupted(&signals.status) {
                return Some(Ok(code));
            }
            return Some(match result {
                Ok(info) => print(&current, json, backend, Some(&info)),
                Err(err) => err.report(json),
            });
        }
    }
    Some(output::failure(
        json,
        "E_PATH_CONFLICT",
        "Could not confirm the backend selection. Inspect the global configuration before retrying.",
    ))
}
