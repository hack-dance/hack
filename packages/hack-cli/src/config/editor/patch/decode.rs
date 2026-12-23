use super::*;
use serde::Deserialize;

#[derive(Deserialize)]
pub(super) struct Patch {
    pub base: IndexMap<String, String>,
    pub changes: Vec<Change>,
}

#[derive(Deserialize)]
pub(super) struct Change {
    pub layer: String,
    #[serde(flatten)]
    pub edit: Edit,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub(super) enum Edit {
    Project {
        path: String,
        value: Value,
    },
    Source {
        text: String,
    },
    Route {
        service: String,
        sites: String,
        port: Value,
    },
    Service {
        service: String,
        field: String,
        value: Value,
    },
    Env {
        scope: String,
        key: String,
        value: Value,
        #[serde(default)]
        secret: bool,
    },
}

fn short(s: &str, limit: usize) -> bool {
    s.encode_utf16().count() <= limit
}
impl Patch {
    pub fn read(raw: &[u8]) -> Option<Self> {
        let bytes = raw.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(raw);
        let patch: Self = serde_json::from_slice(bytes).ok()?;
        if patch.changes.len() > 200
            || !patch
                .changes
                .iter()
                .all(|c| short(&c.layer, 130) && c.edit.valid())
            || !patch.base.iter().all(|(key, value)| {
                short(key, 130)
                    && value.len() == 64
                    && value
                        .bytes()
                        .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
            })
        {
            return None;
        }
        Some(patch)
    }
}
impl Edit {
    fn valid(&self) -> bool {
        let id = |s: &str| short(s, 160) && field::identifier(s);
        match self {
            Self::Project { path, value } => {
                short(path, 120) && (value.is_string() || value.is_boolean())
            }
            Self::Source { text } => short(text, LIMIT),
            Self::Route { service, port, .. } => {
                id(service) && (port.is_string() || port.is_number())
            }
            Self::Service {
                service,
                field,
                value,
            } => {
                id(service)
                    && matches!(field.as_str(), "image" | "ports" | "depends_on")
                    && (value.is_string()
                        || value.as_array().is_some_and(|list| {
                            list.iter().all(|v| v.is_string() || v.is_number())
                        }))
            }
            Self::Env {
                scope, key, value, ..
            } => {
                short(scope, 160)
                    && short(key, 160)
                    && environment::layers::variable(key)
                    && (value.is_string() || value.is_null())
            }
        }
    }
    pub fn matches(&self, kind: &str) -> bool {
        match self {
            Self::Project { .. } => kind == "project",
            Self::Source { .. } => matches!(kind, "project" | "compose" | "env"),
            Self::Service { .. } | Self::Route { .. } => kind == "compose",
            Self::Env { .. } => kind == "env",
        }
    }
}
