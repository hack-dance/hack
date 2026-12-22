//! A service file supplies runtime values, never Compose interpolation.
//! Freeze public defaults for file-bound names before the runtime can
//! substitute them. The normalized document must not capture private data.
use super::{Context, Values, readable, syntax};
use serde_yaml_ng::{Mapping, Value};
use std::collections::BTreeSet;

fn ignored(field: &str) -> bool {
    field.starts_with("x-") && !field.starts_with("x-hack-")
}

struct Fields<'a> {
    context: &'a Context<'a>,
    bindings: &'a BTreeSet<String>,
    managed: &'a Values,
}

impl Fields<'_> {
    fn text(&self, text: &str, executable: bool) -> Option<Option<String>> {
        if !text.contains('$') {
            return Some(None);
        }
        let expanded = syntax::expand(text, |name, _| {
            self.context.lookup(name)?.is_none().then_some(None)
        })?;
        if executable && syntax::references(text).any(|n| self.bindings.contains(n)) {
            if syntax::references(text).any(|n| !readable(n) || self.managed.contains_key(n)) {
                return None;
            }
            return Some(Some(expanded.replace('$', "$$")));
        }
        Some(None)
    }

    fn visit(&self, value: &mut Value, field: &str, freeze: bool) -> Option<()> {
        match value {
            Value::String(text) => {
                if let Some(frozen) = self.text(text, freeze)? {
                    *text = frozen;
                }
            }
            Value::Mapping(map) => {
                if field == "extra_hosts" {
                    for (mut key, mut item) in std::mem::take(map) {
                        let Value::String(name) = &mut key else {
                            return None;
                        };
                        if let Some(frozen) = self.text(name, freeze)? {
                            *name = frozen;
                        }
                        self.visit(&mut item, field, freeze)?;
                        if map.insert(key, item).is_some() {
                            return None;
                        }
                    }
                } else {
                    for (key, item) in map {
                        self.visit(
                            item,
                            field,
                            freeze || field == "healthcheck" && key.as_str() == Some("test"),
                        )?;
                    }
                }
            }
            Value::Sequence(list) => {
                for item in list {
                    self.visit(item, field, freeze)?;
                }
            }
            Value::Tagged(_) => return None,
            _ => (),
        }
        Some(())
    }
}

pub(super) fn check_root(context: &Context<'_>, doc: &mut Mapping) -> Option<()> {
    if context.private {
        let fields = Fields {
            context,
            bindings: &BTreeSet::new(),
            managed: &Values::new(),
        };
        for (key, value) in doc {
            let field = key.as_str()?;
            if field != "services" && !ignored(field) {
                fields.visit(value, field, false)?;
            }
        }
    }
    Some(())
}

pub(super) fn check_service(
    context: &Context<'_>,
    doc: &mut Mapping,
    managed: &Values,
    bindings: &BTreeSet<String>,
) -> Option<()> {
    if context.private {
        let fields = Fields {
            context,
            bindings,
            managed,
        };
        for (key, value) in doc {
            let field = key.as_str()?;
            if field != "environment" && !ignored(field) {
                fields.visit(
                    value,
                    field,
                    matches!(field, "command" | "entrypoint" | "user" | "extra_hosts"),
                )?;
            }
        }
    }
    Some(())
}
