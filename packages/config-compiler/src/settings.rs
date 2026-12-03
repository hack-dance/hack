//! Project settings carried over from the legacy `hack.config.json` under the
//! same top-level names (HACK-2854). The compiler validates their shape and
//! leaves them out of the plan, so they never change workload identity or the
//! semantic hash. The CLI reads them from the authored document.
//!
//! Objects are strict (unknown keys refuse), except maps whose keys the user
//! chooses in the legacy schema too: `tools`, `tools.<name>.os`, `requires`
//! and `internal.extra_hosts`.
use crate::Diagnostic;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use ts_rs::TS;

type At<'a> = dyn Fn(&str, &str) -> Diagnostic + 'a;

/// `internal`: Hack-provided DNS and TLS inside containers.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, TS)]
#[serde(deny_unknown_fields)]
pub struct InternalSettings {
    #[serde(
        default,
        deserialize_with = "crate::model::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "bool")]
    #[ts(optional, type = "boolean")]
    pub dns: Option<bool>,
    #[serde(
        default,
        deserialize_with = "crate::model::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "bool")]
    #[ts(optional, type = "boolean")]
    pub tls: Option<bool>,
    /// Extra host name to address entries; the host names are the user's.
    #[serde(
        default,
        deserialize_with = "crate::model::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "BTreeMap<String, String>")]
    #[ts(optional, type = "{ [key in string]: string }")]
    pub extra_hosts: Option<BTreeMap<String, String>>,
}

/// `oauth`: the OAuth alias host.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, TS)]
#[serde(deny_unknown_fields)]
pub struct OauthSettings {
    #[serde(
        default,
        deserialize_with = "crate::model::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "bool")]
    #[ts(optional, type = "boolean")]
    pub enabled: Option<bool>,
    #[serde(
        default,
        deserialize_with = "crate::model::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "String")]
    #[ts(optional, type = "string")]
    pub tld: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, TS)]
#[serde(rename_all = "snake_case")]
pub enum SessionMux {
    Auto,
    Tmux,
    None,
}

/// `sessions`: the terminal multiplexer for `hack session`.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, TS)]
#[serde(deny_unknown_fields)]
pub struct SessionsSettings {
    #[serde(
        default,
        deserialize_with = "crate::model::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "SessionMux")]
    #[ts(optional, type = "SessionMux")]
    pub mux: Option<SessionMux>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, TS)]
#[serde(rename_all = "snake_case")]
pub enum LogBackend {
    Compose,
    Loki,
}

/// `logs`: log backends and retention.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, TS)]
#[serde(deny_unknown_fields)]
pub struct LogsSettings {
    #[serde(
        default,
        deserialize_with = "crate::model::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "LogBackend")]
    #[ts(optional, type = "LogBackend")]
    pub follow_backend: Option<LogBackend>,
    #[serde(
        default,
        deserialize_with = "crate::model::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "LogBackend")]
    #[ts(optional, type = "LogBackend")]
    pub snapshot_backend: Option<LogBackend>,
    #[serde(
        default,
        deserialize_with = "crate::model::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "bool")]
    #[ts(optional, type = "boolean")]
    pub clear_on_down: Option<bool>,
    #[serde(
        default,
        deserialize_with = "crate::model::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "String")]
    #[ts(optional, type = "string")]
    pub retention_period: Option<String>,
}

/// Per-OS override of a tool's binaries, version or install hint.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, TS)]
#[serde(deny_unknown_fields)]
pub struct ToolOsSettings {
    #[serde(
        default,
        deserialize_with = "crate::model::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Vec<String>", length(min = 1))]
    #[ts(optional, type = "Array<string>")]
    pub bins: Option<Vec<String>>,
    #[serde(
        default,
        deserialize_with = "crate::model::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "String")]
    #[ts(optional, type = "string")]
    pub version: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::model::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "String")]
    #[ts(optional, type = "string")]
    pub install: Option<String>,
}

/// One entry of `tools`, keyed by a tool name the user chooses.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, TS)]
#[serde(deny_unknown_fields)]
pub struct ToolSettings {
    #[schemars(length(min = 1))]
    pub bins: Vec<String>,
    #[serde(
        default,
        deserialize_with = "crate::model::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "String")]
    #[ts(optional, type = "string")]
    pub version: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::model::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "String")]
    #[ts(optional, type = "string")]
    pub install: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::model::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "bool")]
    #[ts(optional, type = "boolean")]
    pub optional: Option<bool>,
    #[serde(
        default,
        deserialize_with = "crate::model::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "String")]
    #[ts(optional, type = "string")]
    pub lose: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::model::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "bool")]
    #[ts(optional, type = "boolean")]
    pub always: Option<bool>,
    /// Overrides keyed by OS name.
    #[serde(
        default,
        deserialize_with = "crate::model::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "BTreeMap<String, ToolOsSettings>")]
    #[ts(optional, type = "{ [key in string]: ToolOsSettings }")]
    pub os: Option<BTreeMap<String, ToolOsSettings>>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, TS)]
pub enum AwsSso {
    #[serde(rename = "aws-sso")]
    AwsSso,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, TS)]
pub enum GcloudAdc {
    #[serde(rename = "gcloud-adc")]
    GcloudAdc,
}

/// An AWS SSO profile requirement.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, TS)]
#[serde(deny_unknown_fields)]
pub struct AwsSsoRequirement {
    pub kind: AwsSso,
    pub profile: String,
    #[serde(
        default,
        deserialize_with = "crate::model::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Vec<String>")]
    #[ts(optional, type = "Array<string>")]
    pub tools: Option<Vec<String>>,
}

/// A gcloud application-default credentials requirement.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, TS)]
#[serde(deny_unknown_fields)]
pub struct GcloudAdcRequirement {
    pub kind: GcloudAdc,
    #[serde(
        default,
        deserialize_with = "crate::model::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Vec<String>")]
    #[ts(optional, type = "Array<string>")]
    pub tools: Option<Vec<String>>,
}

/// A custom check and login command pair.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, TS)]
#[serde(deny_unknown_fields)]
pub struct CommandRequirement {
    #[schemars(length(min = 1))]
    pub check: Vec<String>,
    #[schemars(length(min = 1))]
    pub login: Vec<String>,
    #[serde(
        default,
        deserialize_with = "crate::model::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Vec<String>")]
    #[ts(optional, type = "Array<string>")]
    pub tools: Option<Vec<String>>,
}

/// One entry of `requires`, keyed by a requirement name the user chooses.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, TS)]
#[serde(untagged)]
pub enum Requirement {
    AwsSso(AwsSsoRequirement),
    GcloudAdc(GcloudAdcRequirement),
    Command(CommandRequirement),
}

/// `native`: settings the native backend reads.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, TS)]
#[serde(deny_unknown_fields)]
pub struct NativeSettings {
    /// Limit on selected project source content, in MiB (default 128).
    #[serde(
        rename = "sourceLimitMiB",
        default,
        deserialize_with = "crate::model::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "u32", range(min = 1, max = 512))]
    #[ts(optional, type = "number")]
    pub source_limit_mib: Option<u32>,
    /// Graph start budget in seconds (default 300).
    #[serde(
        rename = "startTimeoutSeconds",
        default,
        deserialize_with = "crate::model::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "u32", range(min = 60, max = 600))]
    #[ts(optional, type = "number")]
    pub start_timeout_seconds: Option<u32>,
}

pub const LOCAL_DIRECTORIES_MAX: usize = 32;

fn local_segment(part: &str) -> bool {
    (1..=128).contains(&part.len())
        && part != "."
        && part != ".."
        && part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'@' | b'+' | b'-'))
}

/// Same rule as the legacy `localDirectories` reader: up to 32 distinct
/// relative paths, no `.`/`..` segments, not under `.git` or `.hack`, none
/// inside another.
fn local_directories(entries: &[String]) -> bool {
    if entries.len() > LOCAL_DIRECTORIES_MAX {
        return false;
    }
    for (index, entry) in entries.iter().enumerate() {
        let parts: Vec<&str> = entry.split('/').collect();
        if entry.is_empty()
            || entry.len() > 256
            || !parts.iter().all(|part| local_segment(part))
            || matches!(parts[0], ".git" | ".hack")
            || entries[..index].contains(entry)
        {
            return false;
        }
    }
    !entries.iter().any(|entry| {
        entries
            .iter()
            .any(|other| other != entry && entry.starts_with(&format!("{other}/")))
    })
}

fn argv(values: &[String]) -> bool {
    !values.is_empty()
}

/// Rules the JSON shape cannot state on its own; checked before lowering.
pub(crate) fn validate(project: &crate::model::Project, at: &At) -> Result<(), Diagnostic> {
    if (project.tools.is_some() || project.requires.is_some()) && project.min_cli_version.is_none()
    {
        return Err(at("missing_min_cli_version", "/min_cli_version"));
    }
    if let Some(tools) = &project.tools {
        for (name, tool) in tools {
            let pointer = crate::json::child("/tools", name);
            if !argv(&tool.bins) {
                return Err(at("invalid_shape", &crate::json::child(&pointer, "bins")));
            }
            for (os, entry) in tool.os.iter().flatten() {
                if entry.bins.as_deref().is_some_and(|bins| !argv(bins)) {
                    return Err(at(
                        "invalid_shape",
                        &crate::json::child(&crate::json::child(&pointer, "os"), os),
                    ));
                }
            }
        }
    }
    if let Some(requires) = &project.requires {
        for (name, requirement) in requires {
            if let Requirement::Command(command) = requirement
                && !(argv(&command.check) && argv(&command.login))
            {
                return Err(at("invalid_shape", &crate::json::child("/requires", name)));
            }
        }
    }
    if let Some(native) = &project.native {
        if native
            .source_limit_mib
            .is_some_and(|v| !(1..=512).contains(&v))
        {
            return Err(at("invalid_range", "/native/sourceLimitMiB"));
        }
        if native
            .start_timeout_seconds
            .is_some_and(|v| !(60..=600).contains(&v))
        {
            return Err(at("invalid_range", "/native/startTimeoutSeconds"));
        }
    }
    if project
        .local_directories
        .as_deref()
        .is_some_and(|entries| !local_directories(entries))
    {
        return Err(at("invalid_local_directories", "/localDirectories"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dirs(values: &[&str]) -> bool {
        local_directories(&values.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn local_directories_match_the_legacy_reader() {
        assert!(dirs(&["node_modules", "apps/web/.next"]));
        assert!(dirs(&[]));
        for bad in [
            &["../x"][..],
            &["/abs"],
            &["a//b"],
            &["a/"],
            &[".git/x"],
            &[".hack"],
            &["a", "a"],
            &["a", "a/b"],
            &["sp ace"],
            &["a/./b"],
        ] {
            assert!(!dirs(bad), "{bad:?}");
        }
        let many: Vec<String> = (0..33).map(|i| format!("d{i}")).collect();
        assert!(!local_directories(&many));
        assert!(!dirs(&[&"x".repeat(129)]));
    }
}
