//! Both foreground operations deliver Compose values via the process
//! environment. Only a one-off publishes new references on disk. Neither
//! the service nor its interpolation key may change a reference's scope.
mod limit;
use super::{Error, target::Selection};
use crate::process::KEY_MATERIAL;
use hack_runtime_core::Hex;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub(super) type Values = BTreeMap<String, String>;
pub(super) type ServiceValues = BTreeMap<String, Values>;
pub(super) struct Bindings {
    env: Values,
    omitted: BTreeMap<String, usize>,
    pub current: Option<Values>,
    pub modern: bool,
    pub has_values: bool,
}

pub(super) fn reference(service: &str, key: &str, shared: bool) -> String {
    let scope = if shared { "\0global" } else { service };
    let mut hash = Sha256::new();
    hash.update(scope.as_bytes());
    hash.update([0]);
    hash.update(key.as_bytes());
    let suffix = format!("{:x}", Hex(hash.finalize()));
    format!("HACK_ENV_{}_{}", suffix[..12].to_ascii_uppercase(), key)
}

#[cfg(target_os = "linux")]
pub(super) fn argument_bytes() -> Option<usize> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: the output is a writable rlimit. This only reads the limit.
    if unsafe { libc::getrlimit(libc::RLIMIT_STACK, &mut limit) } != 0 {
        return None;
    }
    Some((limit.rlim_cur / 4).clamp(128 * 1024, 6 * 1024 * 1024) as usize)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn argument_bytes() -> Option<usize> {
    Some(1024 * 1024)
}

/// Readers without a launch diagnostic can still defer before any effects.
pub(super) fn fits(env: &Values) -> Option<()> {
    check(env)?.ok()
}

pub(super) fn check(env: &Values) -> Option<Result<(), Error>> {
    limit::check(env, &BTreeMap::new())
}

impl Bindings {
    pub fn resolve(
        selection: &Selection,
        target: Option<&str>,
        layout: impl FnMut(&str, &str, bool) -> Option<()>,
    ) -> Option<Self> {
        Self::for_project(&selection.environment, &selection.globals, target, layout)
    }

    pub fn for_project(
        environment: &crate::config::ExecutionEnv,
        globals: &Values,
        target: Option<&str>,
        layout: impl FnMut(&str, &str, bool) -> Option<()>,
    ) -> Option<Self> {
        let mut env = globals.clone();
        let mut current = Values::new();
        let mut omitted = BTreeMap::new();
        let mut has_values = false;
        let mut room = argument_bytes()?;
        let modern =
            environment.compose_delivery(globals, layout, |service, key, value, shared| {
                has_values = true;
                let name = if environment.legacy_contract() {
                    key.to_owned()
                } else {
                    reference(service, key, shared)
                };
                match env.get(&name) {
                    Some(_) if omitted.contains_key(&name) => (),
                    Some(existing) if existing != value => return None,
                    Some(_) => (),
                    None => {
                        if let Some(left) = room.checked_sub(name.len() + value.len() + 10) {
                            room = left;
                            env.insert(name, value.to_owned());
                        } else {
                            // Continue counting unique names after exhausting the
                            // copy budget. Never expose a partial environment.
                            omitted.insert(name.clone(), value.len());
                            env.insert(name, String::new());
                        }
                    }
                }
                if Some(service) == target && omitted.is_empty() {
                    current.insert(key.to_owned(), value.to_owned());
                }
                Some(())
            })?;
        Some(Self {
            env,
            current: omitted.is_empty().then_some(current),
            omitted,
            modern,
            has_values,
        })
    }

    pub fn blank_stale(&mut self, text: &str) {
        blank_stale_names(&mut self.env, text);
    }

    pub fn checked(mut self) -> Option<Result<Values, Error>> {
        // exec blanks names in old overrides after resolving the current
        // layers. Even a stale reference must leave key material absent.
        for key in KEY_MATERIAL {
            self.env.remove(*key);
        }
        if self.modern
            && let Err(error) = limit::check(&self.env, &self.omitted)?
        {
            return Some(Err(error));
        }
        self.omitted.is_empty().then_some(Ok(self.env))
    }
}

fn blank_stale_names(env: &mut Values, text: &str) {
    for part in text.split("${HACK_ENV_").skip(1) {
        let Some((name, _)) = part.split_once('}') else {
            continue;
        };
        if !name.is_empty() && name.bytes().all(|b| b == b'_' || b.is_ascii_alphanumeric()) {
            env.entry(format!("HACK_ENV_{name}")).or_default();
        }
    }
}

pub(super) fn matches_services(
    text: &str,
    known: &std::collections::HashSet<&str>,
) -> Option<bool> {
    if !crate::inputs::ordinary_yaml(text) {
        return None;
    }
    let doc = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(text).ok()?;
    let declared = doc.get("services")?.as_mapping()?;
    for name in declared.keys() {
        let name = name.as_str()?;
        if !known.contains(name) {
            return Some(false);
        }
    }
    Some(true)
}

/// Commands that do not launch a service can reuse a compatible
/// environment file. They must not regenerate it, resolve a provider,
/// or let obsolete names fall through to ambient shell values.
pub(super) struct StoredEnvironment {
    pub values: Values,
    pub path: Option<std::path::PathBuf>,
    prior: Option<String>,
}
impl StoredEnvironment {
    pub fn read(selection: &Selection) -> Option<Self> {
        let mut bindings = Bindings::resolve(selection, None, |_, _, _| Some(()))?;
        let file = selection
            .project
            .dir
            .join(".internal/compose.env.override.yml");
        let prior = if crate::inputs::absent(&file) {
            None
        } else {
            Some(crate::inputs::document(&file)??)
        };
        let mut path = None;
        if let Some(text) = &prior {
            if bindings.modern {
                bindings.blank_stale(text);
            }
            let names = selection
                .compose
                .services
                .iter()
                .map(String::as_str)
                .collect();
            if bindings.has_values && matches_services(text, &names)? {
                path = Some(file);
            }
        }
        Some(Self {
            values: bindings.checked()?.ok()?,
            path,
            prior,
        })
    }
    pub fn current(&self, selection: &Selection) -> Option<()> {
        let file = selection
            .project
            .dir
            .join(".internal/compose.env.override.yml");
        if let Some(prior) = &self.prior {
            (crate::inputs::document(&file)?? == *prior).then_some(())
        } else {
            crate::inputs::absent(&file).then_some(())
        }
    }
}
