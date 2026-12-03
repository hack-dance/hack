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

/// Legacy configuration name: `^[a-zA-Z0-9][a-zA-Z0-9_.-]*$`.
fn config_name(value: &str) -> bool {
    value
        .bytes()
        .enumerate()
        .all(|(i, b)| b.is_ascii_alphanumeric() || (i > 0 && matches!(b, b'_' | b'.' | b'-')))
        && !value.is_empty()
}
/// Legacy argument: no ASCII control characters.
fn argument(value: &str) -> bool {
    !value.bytes().any(|b| b < 0x20 || b == 0x7f)
}
/// Legacy optional text: non-empty, no control characters.
fn text(value: Option<&String>) -> bool {
    value.is_none_or(|v| !v.is_empty() && argument(v))
}
/// Legacy argv: a name first, then any arguments without control characters.
fn argv(values: &[String]) -> bool {
    values.first().is_some_and(|first| config_name(first)) && values.iter().all(|v| argument(v))
}
fn names(values: &[String]) -> bool {
    values.iter().all(|v| config_name(v))
}
fn numeric(part: &str) -> bool {
    !part.is_empty()
        && part.bytes().all(|b| b.is_ascii_digit())
        && (part == "0" || !part.starts_with('0'))
}
fn identifiers(part: &str) -> bool {
    part.split('.')
        .all(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}
/// SemVer 2.0 core with optional pre-release and build, as the legacy reader.
fn semver(value: &str) -> bool {
    let (rest, build) = match value.split_once('+') {
        Some((rest, build)) => (rest, Some(build)),
        None => (value, None),
    };
    let (core, pre) = match rest.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (rest, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|p| numeric(p))
        && pre.is_none_or(identifiers)
        && build.is_none_or(identifiers)
}

fn tools(tools: &BTreeMap<String, ToolSettings>, at: &At) -> Result<(), Diagnostic> {
    for (name, tool) in tools {
        let pointer = crate::json::child("/tools", name);
        let field = |key: &str| crate::json::child(&pointer, key);
        if !config_name(name) {
            return Err(at("invalid_setting", &pointer));
        }
        if tool.bins.is_empty() || !names(&tool.bins) {
            return Err(at("invalid_setting", &field("bins")));
        }
        for (key, value) in [
            ("version", &tool.version),
            ("install", &tool.install),
            ("lose", &tool.lose),
        ] {
            if !text(value.as_ref()) {
                return Err(at("invalid_setting", &field(key)));
            }
        }
        for (os, entry) in tool.os.iter().flatten() {
            let os_pointer = crate::json::child(&field("os"), os);
            if !config_name(os)
                || entry
                    .bins
                    .as_deref()
                    .is_some_and(|bins| bins.is_empty() || !names(bins))
                || !text(entry.version.as_ref())
                || !text(entry.install.as_ref())
            {
                return Err(at("invalid_setting", &os_pointer));
            }
        }
    }
    Ok(())
}

fn requires(project: &crate::model::Project, at: &At) -> Result<(), Diagnostic> {
    let Some(requires) = &project.requires else {
        return Ok(());
    };
    let declared = project.tools.as_ref();
    for (name, requirement) in requires {
        let pointer = crate::json::child("/requires", name);
        let field = |key: &str| crate::json::child(&pointer, key);
        if !config_name(name) {
            return Err(at("invalid_setting", &pointer));
        }
        let references = match requirement {
            Requirement::AwsSso(aws) => {
                if !config_name(&aws.profile) {
                    return Err(at("invalid_setting", &field("profile")));
                }
                &aws.tools
            }
            Requirement::GcloudAdc(gcloud) => &gcloud.tools,
            Requirement::Command(command) => {
                for (key, values) in [("check", &command.check), ("login", &command.login)] {
                    if !argv(values) {
                        return Err(at("invalid_setting", &field(key)));
                    }
                }
                &command.tools
            }
        };
        for tool in references.iter().flatten() {
            if !config_name(tool) {
                return Err(at("invalid_setting", &field("tools")));
            }
            if !declared.is_some_and(|tools| tools.contains_key(tool)) {
                return Err(at("unknown_tool", &field("tools")));
            }
        }
    }
    Ok(())
}

/// Rules the JSON shape cannot state on its own, matching the legacy reader
/// (`src/lib/project-remotes-config.ts`) so native is never wider; checked
/// before lowering.
pub(crate) fn validate(project: &crate::model::Project, at: &At) -> Result<(), Diagnostic> {
    // dev_host becomes the project origin's host, so it must be a domain.
    // Case is folded as legacy branch hosts fold it; a trailing dot has no
    // single meaning across routing and admission, so it is refused.
    if project
        .dev_host
        .as_deref()
        .is_some_and(|host| !crate::routing::domain(&host.to_ascii_lowercase()))
    {
        return Err(at("invalid_domain", "/dev_host"));
    }
    match &project.min_cli_version {
        None if project.tools.is_some() || project.requires.is_some() => {
            return Err(at("missing_min_cli_version", "/min_cli_version"));
        }
        Some(version) if !semver(version) => {
            return Err(at("invalid_version", "/min_cli_version"));
        }
        _ => {}
    }
    if let Some(declared) = &project.tools {
        tools(declared, at)?;
    }
    requires(project, at)?;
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
    fn names_arguments_and_versions_match_the_legacy_reader() {
        for good in ["node", "a1", "Node_2.x-y"] {
            assert!(config_name(good), "{good}");
        }
        for bad in ["", "-x", ".x", "a b", "bad key!", "/usr/bin/node"] {
            assert!(!config_name(bad), "{bad}");
        }
        assert!(argv(&["vpn".into(), "--name=a b".into()]));
        assert!(!argv(&["".into(), "x".into()]));
        assert!(!argv(&["vpn".into(), "a\nb".into()]));
        assert!(!argv(&[]));
        for good in ["5.0.0", "0.1.2-next.12", "1.2.3+build.5", "1.2.3-rc-1+b"] {
            assert!(semver(good), "{good}");
        }
        for bad in [
            "banana",
            "5.0",
            "05.0.0",
            "1.2.3-",
            "1.2.3+",
            "1.2.3-a..b",
            "v1.2.3",
        ] {
            assert!(!semver(bad), "{bad}");
        }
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
