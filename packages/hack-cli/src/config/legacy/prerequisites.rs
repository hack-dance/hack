//! Validate the declarative part of Compose prerequisites. Checking a
//! project never starts a tool, obtains credentials or opens a tunnel.
use super::{Issue, port, variable};
use serde_json::Value;

type Check = Result<(), Issue>;
const TOOL: &str = "E_INVALID_HOST_TOOL";
const REQUIRE: &str = "E_INVALID_PREREQUISITE";
const REMOTE: &str = "E_INVALID_REMOTE";

pub(crate) fn name(s: &str) -> bool {
    s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
}
fn names(v: &Value) -> bool {
    v.as_array()
        .is_some_and(|a| a.iter().all(|n| n.as_str().is_some_and(name)))
}
fn argument(s: &str) -> bool {
    !s.bytes().any(|c| c < 32 || c == 127)
}
fn argv(v: &Value) -> bool {
    v.as_array().is_some_and(|a| {
        a.first().and_then(Value::as_str).is_some_and(name)
            && a.iter().all(|v| v.as_str().is_some_and(argument))
    })
}
fn only(v: &Value, allowed: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|o| o.keys().all(|k| allowed.contains(&k.as_str())))
}
fn flag(v: &Value, key: &str) -> bool {
    v.get(key).is_none_or(Value::is_boolean)
}
fn optional(v: &Value, key: &str) -> bool {
    v.get(key)
        .is_none_or(|s| s.as_str().is_some_and(|s| !s.is_empty() && argument(s)))
}
fn entries<'a>(
    v: Option<&'a Value>,
    code: &'static str,
) -> Result<impl Iterator<Item = (&'a String, &'a Value)>, Issue> {
    if let Some(value) = v
        && !value.as_object().is_some_and(|o| o.keys().all(|s| name(s)))
    {
        return Err(Issue::new(
            code,
            "Expected an object keyed by configuration names.",
        ));
    }
    Ok(v.and_then(Value::as_object).into_iter().flatten())
}

fn version(config: &Value) -> Check {
    let Some(value) = config.get("min_cli_version") else {
        return if ["requires", "tools", "remotes"]
            .iter()
            .any(|key| config.get(key).is_some())
        {
            Err(Issue::new(
                "E_MIN_CLI_VERSION_REQUIRED",
                "requires, remotes and tools need min_cli_version.",
            ))
        } else {
            Ok(())
        };
    };
    let version = value
        .as_str()
        .and_then(|s| semver::Version::parse(s).ok())
        .ok_or_else(|| {
            Issue::new(
                "E_INVALID_MIN_CLI_VERSION",
                "min_cli_version must be a SemVer version.",
            )
        })?;
    let cli = semver::Version::parse(crate::cli::VERSION).expect("build checks the CLI version");
    if cli.cmp_precedence(&version).is_lt() {
        return Err(Issue::new(
            "E_CLI_VERSION_TOO_OLD",
            format!("This project requires Hack {version} or later."),
        ));
    }
    Ok(())
}

fn tool(value: &Value) -> Check {
    let bins = |v: &Value| names(v) && v.as_array().is_some_and(|a| !a.is_empty());
    if !only(
        value,
        &[
            "bins", "version", "optional", "lose", "os", "install", "always",
        ],
    ) || !bins(&value["bins"])
        || !optional(value, "version")
        || !optional(value, "install")
        || !optional(value, "lose")
        || !flag(value, "optional")
        || !flag(value, "always")
    {
        return Err(Issue::new(TOOL, "Invalid host tool declaration."));
    }
    for (_, os) in entries(value.get("os"), TOOL)? {
        if !only(os, &["bins", "version", "install"])
            || os.get("bins").is_some_and(|v| !bins(v))
            || !optional(os, "version")
            || !optional(os, "install")
        {
            return Err(Issue::new(TOOL, "Invalid host tool OS override."));
        }
    }
    Ok(())
}

fn references(value: &Value, config: &Value) -> Check {
    if let Some(tools) = value.get("tools") {
        if !names(tools) {
            return Err(Issue::new(TOOL, "Expected an array of host tool names."));
        }
        for name in tools
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if config["tools"].get(name).is_none() {
                return Err(Issue::new(
                    "E_UNKNOWN_HOST_TOOL",
                    format!("Host tool {name} is not declared."),
                ));
            }
        }
    }
    Ok(())
}

fn required(value: &Value, config: &Value) -> Check {
    if !value.is_object() {
        return Err(Issue::new(REQUIRE, "Expected a prerequisite object."));
    }
    references(value, config)?;
    let allowed = match value["kind"].as_str() {
        Some("aws-sso") => {
            only(value, &["kind", "profile", "tools"])
                && value["profile"].as_str().is_some_and(name)
        }
        Some("gcloud-adc") => only(value, &["kind", "tools"]),
        _ => {
            only(value, &["check", "login", "tools"])
                && argv(&value["check"])
                && argv(&value["login"])
        }
    };
    if !allowed {
        return Err(Issue::new(
            REQUIRE,
            "Expected a known preset or check and login argv arrays.",
        ));
    }
    Ok(())
}

fn address(value: &Value) -> bool {
    if let Some(service) = value.get("service") {
        return service.as_str().is_some_and(name)
            && value.get("hostname").is_none()
            && value.get("via").is_none();
    }
    let host = &value["hostname"];
    if let Some(s) = host.as_str() {
        return s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".:-".contains(&b));
    }
    only(host, &["env_ref"]) && host["env_ref"].as_str().is_some_and(variable)
}

fn target(config: &Value, remote: &str, target: &str, value: &Value) -> Check {
    if !only(
        value,
        &[
            "service",
            "hostname",
            "port",
            "requires",
            "confirm",
            "via",
            "intercept",
        ],
    ) || port(&value["port"]).is_none()
        || !flag(value, "confirm")
        || !flag(value, "intercept")
        || value.get("requires").is_some_and(|v| !names(v))
    {
        return Err(Issue::new(
            REMOTE,
            format!("Invalid target {remote} ({target})."),
        ));
    }
    if !address(value) {
        return Err(Issue::new(
            REMOTE,
            format!("Invalid address for {remote} ({target})."),
        ));
    }
    for name in value["requires"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if config["requires"].get(name).is_none() {
            return Err(Issue::new(
                "E_UNKNOWN_PREREQUISITE",
                format!("{remote} ({target}) refers to undeclared prerequisite {name}."),
            ));
        }
    }
    if let Some(via) = value.get("via") {
        if !only(via, &["kind", "instance", "region", "listen", "tools"])
            || via["kind"] != "aws-ssm"
            || !via["instance"].as_str().is_some_and(name)
            || !via["region"].as_str().is_some_and(name)
            || port(&via["listen"]).is_none()
        {
            return Err(Issue::new(REMOTE, "Invalid remote tunnel declaration."));
        }
        references(via, config)?;
    }
    Ok(())
}

fn template(mut text: &str) -> bool {
    if text.is_empty() || !argument(text) {
        return false;
    }
    while let Some(index) = text.find(['{', '}']) {
        let suffix = &text[index..];
        let Some(rest) = suffix
            .strip_prefix("{host}")
            .or_else(|| suffix.strip_prefix("{port}"))
        else {
            return false;
        };
        text = rest;
    }
    true
}

fn remote(config: &Value, remote: &str, value: &Value) -> Check {
    let Some(default) = value["default"]
        .as_str()
        .filter(|s| name(s) && only(value, &["default", "targets", "env"]))
    else {
        return Err(Issue::new(REMOTE, format!("Invalid remote {remote}.")));
    };
    for (key, entry) in entries(value.get("targets"), REMOTE)? {
        target(config, remote, key, entry)?;
    }
    let Some(selected) = value["targets"].get(default) else {
        return Err(Issue::new(
            "E_UNKNOWN_REMOTE_TARGET",
            format!("Remote {remote} has no target named {default}."),
        ));
    };
    if selected["confirm"] == true {
        return Err(Issue::new(
            REMOTE,
            format!("Remote {remote} cannot default to a target that requires confirmation."),
        ));
    }
    for (key, entry) in entries(value.get("env"), REMOTE)? {
        if !variable(key) || !entry.as_str().is_some_and(template) {
            return Err(Issue::new(REMOTE, "Invalid remote environment mapping."));
        }
    }
    Ok(())
}

pub(crate) fn validate(config: &Value) -> Check {
    version(config)?;
    for (_, item) in entries(config.get("tools"), TOOL)? {
        tool(item)?;
    }
    for (_, item) in entries(config.get("requires"), REQUIRE)? {
        required(item, config)?;
    }
    for (key, item) in entries(config.get("remotes"), REMOTE)? {
        remote(config, key, item)?;
    }
    Ok(())
}
