//! Select the same layers as env inspection, but resolve only the values
//! needed for the requested child. The caller checks the selection again
//! immediately before launch. No values are included in a diagnostic.
use super::{
    Selection, bundle, execution, external,
    layers::{self, Layers},
    resolve, worktree,
};
use crate::{
    cli::Invocation,
    output,
    process::{self, KEY_MATERIAL},
    settings,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, io,
    path::Path,
    process::{Command, ExitCode},
    sync::atomic::AtomicUsize,
};

pub struct HostEnv {
    selected: Selection,
    layers: Layers,
    legacy: Option<super::migration::Legacy>,
    values: BTreeMap<String, String>,
}

fn eligible(selected: &Selection) -> Option<()> {
    let root = &selected.project.root;
    if worktree::enclosing(root)?.is_some_and(|dir| dir != root) && selected.authored {
        return None;
    }
    if let Some(primary) = &selected.primary {
        execution::no_legacy(&primary.join(".hack"))?;
    }
    execution::no_legacy(&selected.project.dir)
        .or_else(|| super::migration::local_inputs(&selected.project.dir))
}

impl HostEnv {
    pub(crate) fn warn_permissions(&self) {
        super::perms::warn(&self.selected.home, &self.selected.project.dir);
    }

    pub fn with_selection(
        cmd: &Invocation,
        exe: &Path,
        signal: &AtomicUsize,
        run: impl FnOnce(Self) -> Option<io::Result<ExitCode>>,
    ) -> Option<io::Result<ExitCode>> {
        if env::var_os("HACK_AUTOSTART_LOGIN").is_some() {
            return None;
        }
        let scope = match (cmd.value("scope"), cmd.value("service")) {
            (Some(a), Some(b)) if a != b => return None,
            (a, b) => a
                .or(b)
                .map(settings::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("global"),
        };
        let host = match cmd.value("target").map(settings::trim) {
            Some("compose") => false,
            Some("" | "host") | None => true,
            _ => return None,
        };
        if !layers::scope_name(scope) {
            return None;
        }
        let selected = match Selection::resolve(cmd, signal)? {
            Ok(p) => p,
            Err(failure) => return Some(failure.report(false)),
        };
        if selected.authored
            && let Some(failure) = bundle::check(exe, false, signal)
        {
            return Some(failure);
        }

        let overlay = match cmd.value("env") {
            Some(raw) => resolve::overlay(raw)?,
            None => selected.overlay.clone(),
        };
        super::migration::automatic::run(
            cmd,
            signal,
            selected,
            || Ok(()),
            |selected, _| Self::prepare(selected, signal, scope, host, overlay, run),
        )
    }
    fn prepare(
        selected: Selection,
        signal: &AtomicUsize,
        scope: &str,
        host: bool,
        overlay: Option<String>,
        run: impl FnOnce(Self) -> Option<io::Result<ExitCode>>,
    ) -> Option<io::Result<ExitCode>> {
        let inspect = if selected.authored {
            Layers::inspect
        } else {
            Layers::inspect_compose
        };
        let (mut layers, _) = inspect(
            &selected.project.root,
            selected.primary.as_deref(),
            overlay.as_deref(),
            signal,
        )?;
        let legacy = if !selected.authored
            && layers.files().is_empty()
            && !super::mutate::modern(&selected)?
            && !super::inputs::absent(&selected.project.dir.join("hack.env.json"))
        {
            Some(super::migration::Legacy::read(
                &selected,
                overlay.as_deref(),
                signal,
                None,
            )?)
        } else {
            eligible(&selected)?;
            None
        };
        if legacy.is_none()
            && scope != "global"
            && !selected.services.contains(scope)
            && !layers.scopes().any(|name| name == scope)
        {
            return None;
        }
        if legacy.is_none() && !selected.authored {
            execution::no_legacy_backend(&selected.project.dir, &layers)?;
        }
        let dedicated = host && !selected.services.contains("host");
        let entries = layers.winning(scope, dedicated)?;
        let refs = entries
            .iter()
            .filter_map(|(name, winner)| Some((*name, winner.reference?)))
            .collect::<Vec<_>>();
        let attempted = !refs.is_empty();
        if attempted {
            if let Some(message) = external::controls(refs.iter().map(|(name, _)| *name)) {
                return Some(output::closed(false, &message));
            }
            layers.recheck(signal)?;
            selected.unchanged()?;
            let resolved = external::resolve(&selected.project.root, refs, signal);
            if process::interrupted_exit(signal).is_some() {
                drop(resolved);
                return Some(Ok(external::cancelled(signal).unwrap_or(ExitCode::FAILURE)));
            }
            layers.external = match resolved {
                Ok(values) => values,
                Err(message) => {
                    return Some(output::failure(false, "E_ENV_SOURCE_UNAVAILABLE", &message));
                }
            };
        }
        // A provider may have asked for approval. Recheck before reading a
        // key or constructing the command, and never transfer after that call.
        let reply = (|| {
            layers.recheck(signal)?;
            selected.unchanged()?;
            // Match resolveEnvInjection. Only a winning external source
            // switches the resolver to the single requested target.
            let request = if selected.authored {
                super::keys::Request::default()
            } else {
                super::keys::Request::SelectedCheckout
            };
            if attempted || layers.winning_reference()? {
                layers.unlock_targets(
                    &selected.project.root,
                    [(scope, dedicated)],
                    signal,
                    &request,
                )?;
            } else {
                let scopes = selected
                    .services
                    .iter()
                    .chain(layers.scopes())
                    .map(String::as_str)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                layers.unlock_with(
                    &selected.project.root,
                    scopes.iter().map(String::as_str),
                    !selected.services.contains("host"),
                    signal,
                    &request,
                )?;
            }
            let mut values = match &legacy {
                Some(env) => env.values(scope),
                None => layers.values(scope, dedicated)?,
            };
            layers.external.clear();
            values.retain(|key, _| !KEY_MATERIAL.contains(&key.as_str()));
            for (key, value) in &mut values {
                if value.contains('\0') {
                    return None;
                }
                if host {
                    rewrite(key, value, &selected.services);
                }
            }
            execution::trust(&selected.home, &mut values)?;
            run(Self {
                selected,
                layers,
                legacy,
                values,
            })
        })();
        reply.or_else(||attempted.then(||output::closed(false,"Could not confirm the selected environment or launch the command. No provider request was replayed.")))
    }

    pub fn root(&self) -> &Path {
        &self.selected.project.root
    }

    pub fn home(&self) -> &Path {
        &self.selected.home
    }

    pub fn project_name(&self) -> &str {
        &self.selected.name
    }

    pub fn bundle_error(&self, exe: &Path, signal: &AtomicUsize) -> Option<io::Result<ExitCode>> {
        if self.selected.authored {
            bundle::check(exe, false, signal)
        } else {
            None
        }
    }

    pub fn child(&self, program: &str) -> Command {
        let mut command = process::tool(program);
        command.current_dir(self.root()).envs(&self.values);
        command
    }

    pub fn recheck(&self, cmd: &Invocation, signal: &AtomicUsize) -> Option<()> {
        if self.selected != Selection::read(cmd, signal)? {
            return None;
        }
        if let Some(env) = &self.legacy {
            if super::mutate::modern(&self.selected)? {
                return None;
            }
            env.check()?;
        } else {
            eligible(&self.selected)?;
        }
        self.layers.recheck(signal)?;
        if self.legacy.is_none() && !self.selected.authored {
            execution::no_legacy_backend(&self.selected.project.dir, &self.layers)?;
        }
        self.selected.unchanged()
    }
}

// Match the host adaptation in src/commands/env.ts. Preserve credentials,
// scheme, port, path and query byte for byte. Never parse or re-encode a URL.
fn rewrite(key: &str, value: &mut String, services: &BTreeSet<String>) {
    let internal = |host: &str| {
        matches!(host, "host.docker.internal" | "host-gateway") || services.contains(host)
    };
    const LOOPBACK: &str = "127.0.0.1";
    if (key.ends_with("HOST") || key.ends_with("HOSTNAME")) && internal(settings::trim(value)) {
        *value = LOOPBACK.into();
        return;
    }
    if !matches!(key.rsplit('_').next(), Some("URL" | "URI" | "DSN")) {
        return;
    }
    let Some((scheme, rest)) = value.split_once("://") else {
        return;
    };
    if !scheme
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphabetic)
        || !scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b))
    {
        return;
    }
    let mut start = scheme.len() + 3;
    if let Some(n) = rest.find(['@', '/', '?', '#'])
        && n > 0
        && rest.as_bytes()[n] == b'@'
    {
        start += n + 1;
    }
    let tail = &value[start..];
    let len = tail.find([':', '/', '?', '#']).unwrap_or(tail.len());
    if len != 0
        && internal(&tail[..len])
        && !tail[len..].contains(['\n', '\r', '\u{2028}', '\u{2029}'])
    {
        value.replace_range(start..start + len, LOOPBACK);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn host_adaptation_is_limited_to_exact_address_tokens_and_the_requested_keys() {
        let services = BTreeSet::from(["db".to_string()]);
        for (key, value, expected) in [
            ("DB_HOST", " db ", "127.0.0.1"),
            ("HOSTNAME", "host-gateway", "127.0.0.1"),
            ("XHOST", "host.docker.internal", "127.0.0.1"),
            ("OTHER", "db", "db"),
            (
                "DATABASE_URL",
                "pg+unix://a:b@db:123/p?q=db",
                "pg+unix://a:b@127.0.0.1:123/p?q=db",
            ),
            ("DSN", "pg://db/p@db", "pg://127.0.0.1/p@db"),
            ("URI", "tcp://DB:9000", "tcp://DB:9000"),
            ("DB_DSN", "pg://db.invalid/db", "pg://db.invalid/db"),
            ("URL", "pg://db/a\nb", "pg://db/a\nb"),
            ("OTHERURL", "pg://db", "pg://db"),
        ] {
            let mut result = value.to_owned();
            rewrite(key, &mut result, &services);
            assert_eq!(result, expected, "{key}");
        }
    }
}
