use super::{
    Context, Values, dotenv, entries, public, readable,
    sources::{self, Sources},
    syntax,
};
use serde_yaml_ng::{Mapping, Value};
use std::collections::BTreeSet;

/// Retain the service's ordinary scalars for file-local interpolation only.
/// They are not sources for interpolation of other service declarations.
#[derive(Default)]
struct Resolution {
    public: Mapping,
    delivered: Values,
    resolved: Values,
    unset: BTreeSet<String>,
    unbound: BTreeSet<String>,
    changed: bool,
}

impl Resolution {
    fn resolve(context: &Context<'_>, doc: &Mapping, managed: &Values) -> Option<Self> {
        let mut result = Self::default();
        let mut authored = entries(doc.get("environment"))?;
        for key in managed.keys() {
            authored.insert(Value::String(key.clone()), Value::Null);
        }
        for (name, literal) in authored {
            let key = name.as_str()?;
            if !syntax::key(key) || crate::process::KEY_MATERIAL.contains(&key) {
                return None;
            }
            if let Some(value) = managed.get(key) {
                result.resolved.insert(key.to_owned(), value.clone());
                result.public.insert(name, Value::Null);
                result.changed = true;
                continue;
            }
            let mut private = false;
            let mut unbound = false;
            let value = match &literal {
                Value::Null => {
                    result.changed = true;
                    let value = if context.private || readable(key) {
                        context.lookup(key)?
                    } else {
                        None
                    };
                    if value.is_none() && readable(key) {
                        result.unset.insert(key.to_owned());
                        continue;
                    }
                    private = value.is_some();
                    value
                }
                Value::String(text) => {
                    let value = syntax::expand(text, |source, required| {
                        if source == "COMPOSE_PROJECT_NAME" {
                            unbound = true;
                            return Some(None);
                        }
                        if managed.contains_key(source) && !context.global.contains_key(source) {
                            return None;
                        }
                        let found = context.lookup(source)?;
                        unbound |= required && found.is_none() && !readable(source);
                        private |= found.is_some() || (required && readable(source));
                        Some(found)
                    })?;
                    if private && (unbound || !readable(key)) {
                        return None;
                    }
                    Some(value)
                }
                Value::Bool(v) => Some(v.to_string()),
                Value::Number(v) => {
                    let n = v.as_f64()?;
                    if !n.is_finite() {
                        return None;
                    }
                    Some(ryu_js::Buffer::new().format_finite(n).to_owned())
                }
                _ => return None,
            };
            if unbound {
                result.unbound.insert(key.to_owned());
            } else if let Some(value) = value {
                if private {
                    result.delivered.insert(key.to_owned(), value.clone());
                }
                result.resolved.insert(key.to_owned(), value);
            }
            result.changed |= private;
            result
                .public
                .insert(name, if private { Value::Null } else { literal });
        }
        Some(result)
    }

    fn apply_files(&mut self, files: Values) -> Option<BTreeSet<String>> {
        let mut bindings = BTreeSet::new();
        for (key, value) in files {
            if self.public.contains_key(&key) || self.unset.contains(&key) {
                continue;
            }
            self.public.insert(Value::String(key.clone()), Value::Null);
            self.delivered.insert(key.clone(), value);
            bindings.insert(key);
        }
        if !bindings.is_empty() {
            for (name, literal) in &mut self.public {
                if let Value::String(text) = literal
                    && let Some(value) = self.resolved.get(name.as_str()?)
                    && syntax::references(text).any(|n| bindings.contains(n))
                {
                    *text = value.replace('$', "$$");
                }
            }
        }
        Some(bindings)
    }
}

pub(super) fn normalize(
    document: &mut Mapping,
    values: &mut Values,
    context: &Context<'_>,
    sources: &mut Sources<'_>,
    active: bool,
) -> Option<()> {
    if document.contains_key("x-hack-unset-environment") {
        return None;
    }
    let mut result = Resolution::resolve(context, document, values)?;
    let source_list = document.remove("env_file");
    let specs = sources::specs(source_list.as_ref())?;
    let mut files = Values::new();
    if active {
        for spec in &specs {
            let Some(text) = sources.read(spec)? else {
                continue;
            };
            dotenv::parse(&mut files, text, spec.raw, false, |key| {
                if let Some(found) = context.lookup(key)? {
                    return Some(Some(found));
                }
                if key == "COMPOSE_PROJECT_NAME" || result.unbound.contains(key) {
                    return None;
                }
                Some(result.resolved.get(key).cloned())
            })?;
        }
    }
    let bindings = result.apply_files(files)?;
    public::check_service(context, document, values, &bindings)?;
    if result.changed || !specs.is_empty() {
        document.insert(
            Value::String("environment".into()),
            Value::Mapping(result.public),
        );
    }
    if !result.unset.is_empty() {
        document.insert(
            Value::String("x-hack-unset-environment".into()),
            serde_yaml_ng::to_value(result.unset).ok()?,
        );
    }
    values.extend(result.delivered);
    (values.len() <= 256
        && values.values().all(|v| !v.contains('\0'))
        && serde_json::to_vec(values).ok()?.len() <= 32 * 1024)
        .then_some(())
}
