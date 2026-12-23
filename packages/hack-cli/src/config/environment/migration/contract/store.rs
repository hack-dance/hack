//! A legacy file can hold many projects. Only the selected project's
//! declared variables enter the migration. No provider calls on preview.
use super::*;
use crate::config::environment::keys::{Origin, Request, Source};
use journal::Store;
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Entries {
    values: HashMap<String, Zeroizing<String>>,
    portable: bool,
    key: Option<Zeroizing<String>>,
}
fn configured(ctx: &Context, raw: &str) -> Option<PathBuf> {
    let raw = settings::trim(raw);
    let path = if let Some(rest) = raw.strip_prefix("~/.hack/") {
        ctx.home.join(rest)
    } else if let Some(rest) = raw.strip_prefix("~/") {
        PathBuf::from(settings::var("HOME")?).join(rest)
    } else {
        ctx.project.project_root.join(raw)
    };
    (path.is_absolute() && settings::absolute(&path)? == path).then_some(path)
}

fn project_key(ctx: &Context, plan: &mut Plan) -> Outcome<Zeroizing<String>> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let root = &ctx.project.project_root;
    let path = root.join(".hack.secret.key");
    if worktree::enclosing(root) != Some(None) || ctx.tracked(&path) {
        return Err(Failure::Transfer);
    }
    let previous = plan.read(&path)?;

    let candidate = plan.sealed.get(&path).map(|s| settings::trim(s));
    if let Some(material) = candidate
        && (previous.is_some()
            || material.len() != 43
            || !URL_SAFE_NO_PAD
                .decode(material)
                .is_ok_and(|v| Zeroizing::new(v).len() == 32))
    {
        return Err(refuse());
    }
    let key = match Request::default()
        .resolve(root, ctx.signal)
        .ok_or(Failure::Transfer)?
    {
        Some(key) if matches!(&key.source,Source::File(Origin::Checkout,p) if *p==path) => {
            if previous.as_deref().map(|s| settings::trim(s)).or(candidate) != Some(key.text())
                || journal::FileState::read(&path)?.mode != Some(0o600)
            {
                return Err(Failure::Transfer);
            }
            Zeroizing::new(key.text().to_owned())
        }
        None if previous.is_none() => {
            if let Some(candidate) = candidate {
                Zeroizing::new(candidate.to_owned())
            } else {
                let mut material = Zeroizing::new([0u8; 32]);
                getrandom::fill(material.as_mut_slice()).map_err(|_| refuse())?;
                Zeroizing::new(URL_SAFE_NO_PAD.encode(material.as_slice()))
            }
        }
        _ => return Err(Failure::Transfer),
    };

    if previous.is_none() {
        plan.add(&path, Kind::Key, vec![], format!("{}\n", key.as_str()))?;
    }
    let ignore = root.join(".gitignore");
    let text = plan.read(&ignore)?.unwrap_or_default();
    if !text.ends_with(".hack.secret.key\n") {
        let separator = if text.is_empty() || text.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        plan.add(
            &ignore,
            Kind::Ignore,
            vec![],
            format!(
                "{}{separator}# project env key\n.hack.secret.key\n",
                text.as_str()
            ),
        )?;
    }
    Ok(key)
}

pub(super) fn paths(ctx: &Context, settings: &Value) -> Outcome<Store> {
    let file = &settings["encryptedFile"];
    let path = configured(
        ctx,
        file["path"].as_str().unwrap_or("~/.hack/secrets.enc.json"),
    )
    .ok_or(Failure::Transfer)?;
    let key_path = configured(
        ctx,
        file["keyPath"]
            .as_str()
            .unwrap_or("~/.hack/secrets-file.key"),
    )
    .ok_or(Failure::Transfer)?;
    if path == key_path
        || [&path, &key_path].iter().any(|p| {
            p.starts_with(&ctx.project.project_dir)
                || **p == ctx.project.project_root.join(".hack.secret.key")
                || **p == ctx.project.project_root.join(".gitignore")
        })
    {
        return Err(Failure::Transfer);
    }

    Ok(Store { path, key_path })
}
impl Entries {
    pub(super) fn prepare(
        ctx: &Context,
        plan: &mut Plan,
        config: &Value,
        vars: &[Entry],
        names: &mut Vec<String>,
        needs_key: bool,
    ) -> Outcome<Self> {
        let settings = &config["controlPlane"]["secrets"];
        let backend = settings["backend"].as_str().unwrap_or("keychain");
        let portable = settings["storePlaintextInBackend"]
            .as_bool()
            .unwrap_or(false);
        let Store { path, key_path } = paths(ctx, settings)?;
        let required = vars.iter().any(|v| v.secret) || portable;
        if backend != "encrypted_file"
            && (required || !inputs::absent(&path) || !inputs::absent(&key_path))
        {
            return Err(Failure::Transfer);
        }
        if !matches!(backend, "keychain" | "encrypted_file") {
            return Err(Failure::Transfer);
        }
        plan.read(&path)?;
        plan.read(&key_path)?;
        let mut values = if required {
            crate::secrets::store::project_entries(&path, &key_path, &ctx.project.project_name)
                .ok_or(Failure::Transfer)?
        } else {
            HashMap::new()
        };
        plan.read(&path)?;
        plan.read(&key_path)?;
        plan.store = Some(Store { path, key_path });
        let mut matched = false;
        values.retain(|field, _| {
            let key = field
                .strip_prefix("env.")
                .and_then(|s| s.rsplit_once('.'))
                .map_or(field.as_str(), |(_, key)| key);
            let entry = vars.iter().find(|v| v.key == key);
            matched |= entry.is_some_and(|v| v.secret);
            entry.is_some_and(|v| v.secret || portable)
        });
        for field in values.keys() {
            let Some((name, _)) = field.strip_prefix("env.").and_then(|s| s.rsplit_once('.'))
            else {
                continue;
            };
            if resolve::overlay(name).flatten().as_deref() != Some(name) || name == "local" {
                return Err(Failure::Transfer);
            }
            if !names.iter().any(|s| s == name) {
                names.push(name.to_owned())
            }
        }
        names.sort_by(|a, b| output::locale_cmp(a, b));
        let key = if matched && needs_key {
            Some(project_key(ctx, plan)?)
        } else {
            None
        };
        Ok(Self {
            values,
            portable,
            key,
        })
    }
    pub(super) fn key(&self) -> Option<&str> {
        self.key.as_deref().map(String::as_str)
    }
    pub(super) fn value<'a>(
        &'a self,
        files: &'a dotenv::Files,
        file: &str,
        entry: &Entry,
    ) -> Option<&'a str> {
        let from_store = |name: &str| self.values.get(name).map(|s| s.as_str());
        let plain = |name: &str| {
            files
                .get(name)?
                .get(&entry.key)
                .filter(|s| !s.is_empty())
                .map(|s| s.as_str())
        };
        if let Some(name) = file.strip_prefix(".env.") {
            if (entry.secret || self.portable)
                && let Some(v) =
                    from_store(&format!("env.{name}.{}", entry.key)).filter(|s| !s.is_empty())
            {
                return Some(v);
            }
            if !entry.secret
                && let Some(v) = plain(file)
            {
                return Some(v);
            }
        }
        if entry.secret {
            return from_store(&entry.key);
        }
        if self.portable
            && let Some(v) = from_store(&entry.key).filter(|s| !s.is_empty())
        {
            return Some(v);
        }
        plain(".env")
    }

    pub(super) fn lookup(
        &self,
        files: &dotenv::Files,
        overlay: Option<&str>,
        e: &Entry,
        empty: bool,
    ) -> Option<Zeroizing<String>> {
        self.resolved(files, overlay, e, empty)
            .map(|(_, value)| value)
    }

    pub(super) fn from_values(values: HashMap<String, Zeroizing<String>>, portable: bool) -> Self {
        Self {
            values,
            portable,
            key: None,
        }
    }
    pub(super) fn resolved(
        &self,
        files: &dotenv::Files,
        overlay: Option<&str>,
        e: &Entry,
        empty: bool,
    ) -> Option<(&'static str, Zeroizing<String>)> {
        let present = |v: &&Zeroizing<String>| empty || !v.is_empty();
        let stored = |name: &str| self.values.get(name).filter(present).cloned();
        let plain = |file: &str| files.get(file)?.get(&e.key).filter(present).cloned();
        if let Some(name) = overlay {
            if (e.secret || self.portable)
                && let Some(value) = stored(&format!("env.{name}.{}", e.key))
            {
                return Some((
                    if e.secret {
                        "keychain"
                    } else {
                        "portable_backend"
                    },
                    value,
                ));
            }
            if !e.secret
                && let Some(value) = plain(&format!(".env.{name}"))
            {
                return Some(("dotenv", value));
            }
        }
        if e.secret {
            return self.values.get(&e.key).cloned().map(|v| ("keychain", v));
        }
        if self.portable
            && let Some(value) = stored(&e.key)
        {
            return Some(("portable_backend", value));
        }
        plain(".env").map(|v| ("dotenv", v)).or_else(|| {
            std::env::var(&e.key)
                .ok()
                .filter(|s| empty || !s.is_empty())
                .map(|v| ("process", Zeroizing::new(v)))
        })
    }
}
