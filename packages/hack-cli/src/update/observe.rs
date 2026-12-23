//! The observer also works for managed installations that must not self-update.
//! Do not infer "up to date" from a failed read or an incomplete release list.
use super::{
    Invocation, VERSION,
    api::{self, Error, Query},
    output, version,
};
use crate::{
    installation::{self, Install},
    settings,
};
use semver::Version;
use serde::Serialize;
use serde_json::Value;
use std::{io, path::Path, process::ExitCode, time::Duration};

const UNKNOWN: &str = "release-unavailable";

fn parse(raw: &str) -> Option<Version> {
    let raw = settings::trim(raw);
    let v = Version::parse(raw.strip_prefix('v').unwrap_or(raw)).ok()?;
    if !v.build.is_empty() {
        return None;
    }
    if !v.pre.is_empty() {
        let n = v.pre.strip_prefix("next.")?;
        if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
    }
    Some(v)
}

fn tag(data: &Value) -> Option<Version> {
    if data["draft"] == true {
        return None;
    }
    parse(data["tag_name"].as_str()?)
}

fn latest(
    current: &Version,
    read: impl FnOnce(Query<'_>) -> Result<Value, Error>,
) -> Result<Version, &'static str> {
    let stable = current.pre.is_empty();
    let data = read(if stable { Query::Latest } else { Query::Next }).map_err(|e| match e {
        Error::Network => "network-unavailable",
        _ => UNKNOWN,
    })?;
    if stable {
        return tag(&data).filter(|v| v.pre.is_empty()).ok_or(UNKNOWN);
    }
    let releases = data.as_array().ok_or(UNKNOWN)?;
    let mut includes_current = false;
    let result = releases
        .iter()
        .filter_map(tag)
        .filter(|v| v.major == current.major && !v.pre.is_empty())
        .inspect(|v| includes_current |= v == current)
        .max()
        .ok_or(UNKNOWN)?;
    if result <= *current && releases.len() >= api::PAGE && !includes_current {
        return Err(UNKNOWN);
    }
    Ok(result)
}

fn candidate(executor: &Path, current: &str, latest: &str) -> Option<Vec<String>> {
    if !executor.is_absolute()
        || !executor.ends_with(
            Path::new("versions")
                .join(current)
                .join("bundle/hack-native"),
        )
    {
        return None;
    }
    let launcher = executor.ancestors().nth(4)?.join("bin/hack-next");
    launcher.symlink_metadata().ok()?.is_file().then_some(())?;
    Some(vec![
        launcher.to_str()?.into(),
        "--manager".into(),
        "upgrade".into(),
        "--version".into(),
        latest.into(),
    ])
}

fn upgrade(exe: &Path, kind: &str, channel: &str, latest: &str) -> Option<Vec<String>> {
    if kind == "candidate" {
        if settings::var("HACK_CANDIDATE_ENTRYPOINT")? != "hack-next" {
            return None;
        }
        return candidate(
            Path::new(&settings::var("HACK_NATIVE_BINARY")?),
            VERSION,
            latest,
        );
    }
    if channel != "stable" {
        return None;
    }
    match kind {
        "homebrew" => Some(vec![
            "brew".into(),
            "upgrade".into(),
            "hack-dance/tap/hack".into(),
        ]),
        "standalone"
            if crate::launcher::archive_entry(exe) && !super::install::archive::installed(exe) =>
        {
            None
        }
        "standalone" => Some(vec![exe.to_str()?.into(), "update".into()]),
        _ => None,
    }
}

#[derive(Serialize)]
struct Report {
    current: &'static str,
    channel: &'static str,
    latest: Option<String>,
    available: Option<bool>,
    install_kind: &'static str,
    upgrade_command: Option<Vec<String>>,
    reason: Option<&'static str>,
    schema: &'static str,
}

fn report(exe: &Path) -> Report {
    let kind = if settings::var("HACK_CANDIDATE_ENTRYPOINT").is_some_and(|v| !v.is_empty()) {
        "candidate"
    } else {
        match installation::detect(exe) {
            Install::Missing => "unknown",
            kind => kind.name(),
        }
    };
    let mut report = Report {
        current: VERSION,
        channel: version::channel(VERSION),
        latest: None,
        available: None,
        install_kind: kind,
        upgrade_command: None,
        reason: None,
        schema: "hack.update-check.v1",
    };
    let Some(current) = parse(VERSION) else {
        report.reason = Some("version-unrecognized");
        return report;
    };
    match latest(&current, |query| api::get(query, Duration::from_secs(10))) {
        Err(reason) => report.reason = Some(reason),
        Ok(target) => {
            let available = target > current;
            let tag = target.to_string();
            if available {
                report.upgrade_command = upgrade(exe, kind, report.channel, &tag)
            }
            report.available = Some(available);
            report.latest = Some(tag);
        }
    }
    report
}

pub(super) fn run(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    let error = if !(cmd.flag("check") && cmd.flag("json")) {
        Some("--observe requires --check and --json.")
    } else if cmd.flag("yes") || cmd.value("tag").is_some() {
        Some("--observe cannot use --yes or --tag.")
    } else if cmd.flag("repair") {
        Some("--observe cannot use --repair.")
    } else {
        None
    };
    if let Some(error) = error {
        return Some(output::usage(cmd.flag("json"), "update", error));
    }
    Some(output::result(report(exe)).map(|()| ExitCode::SUCCESS))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn an_incomplete_archive_has_no_self_update_command() {
        let missing = std::env::current_exe().unwrap().join("hack-rust");
        assert_eq!(upgrade(&missing, "standalone", "stable", "5.0.2"), None);
    }

    #[test]
    fn channel_and_numeric_order_are_strict() {
        for invalid in [
            "1.2",
            "v1.02.3",
            "1.2.3-next.00",
            "1.2.3-beta",
            "1.2.3+build",
            "1.2.3-next.1.2",
        ] {
            assert!(parse(invalid).is_none())
        }
        let current = parse("v5.0.0-next.3").unwrap();
        let version = latest(&current, |q| {
            assert!(matches!(q, Query::Next));
            Ok(
                json!([{"tag_name":"5.0.0-next.21","draft":true},{"tag_name":"v5.0.0-next.10"},
     {"tag_name":"v6.0.0-next.11"},{"tag_name":"v5.0.0-next.8"},{"tag_name":"5.0.0"}]),
            )
        })
        .unwrap();
        assert_eq!(version.to_string(), "5.0.0-next.10");
        assert!(version < parse("5.0.0").unwrap());
    }
    #[test]
    fn partial_pages_and_errors_never_report_current() {
        let current = parse("v5.0.0-next.3").unwrap();
        let mut page = vec![json!({"tag_name":"v5.0.0-next.2"}); 100];
        assert_eq!(latest(&current, |_| Ok(json!(page))), Err(UNKNOWN));
        page[78] = json!({"tag_name":"v5.0.0-next.3"});
        assert_eq!(latest(&current, |_| Ok(json!(page))).unwrap(), current);
        let current = parse("5.0.0").unwrap();
        assert_eq!(
            latest(&current, |q| {
                assert!(matches!(q, Query::Latest));
                Err(Error::Network)
            }),
            Err("network-unavailable")
        );
        assert_eq!(
            latest(&current, |_| Ok(json!({"tag_name":"v5.0.2-next.1"}))),
            Err(UNKNOWN)
        );
        assert_eq!(
            latest(&current, |_| Ok(json!({"tag_name":"v5.0.2"}))).unwrap(),
            parse("5.0.2").unwrap()
        );
    }
}
