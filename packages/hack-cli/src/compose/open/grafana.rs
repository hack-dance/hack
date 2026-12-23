//! A logs target uses the installed global stack, independently of the
//! project's branch, service labels, preferred DNS suffix and replicas.
use super::{Outcome, Route, Yaml, caddy, ingress, interrupted_exit, output, ports, settings};
use crate::{compose::global, routes::Backend};
use std::{path::Path, sync::atomic::AtomicUsize};
use url::Url;

fn declared_host(yaml: &Yaml) -> Option<&'static str> {
    let labels = yaml.get("services")?.get("grafana")?.get("labels")?;
    let value = if let Some(list) = labels.as_sequence() {
        let mut entries = list
            .iter()
            .filter_map(|entry| entry.as_str()?.strip_prefix("caddy="));
        let first = entries.next()?;
        if entries.next().is_some() {
            return None;
        }
        first
    } else {
        labels.get("caddy")?.as_str()?
    };
    if value.contains('$') {
        return None;
    }
    ["logs.hack.local", "logs.hack"]
        .into_iter()
        .find(|name| value.split(',').any(|v| settings::trim(v) == *name))
}

fn installed(home: &Path) -> Option<&'static str> {
    let file = home.join("logging/docker-compose.yml");
    let bytes = settings::read_regular(&file, 1024 * 1024).ok()?;
    let yaml = serde_yaml_ng::from_str(std::str::from_utf8(&bytes).ok()?).ok()?;
    declared_host(&yaml)
}

pub(super) fn open(machine: bool, notice: Option<&str>, signal: &AtomicUsize) -> Option<Outcome> {
    let home = settings::home()?;
    if !global::logging_enabled(&home)? {
        return Some(output::failure(
            machine,
            "E_LOGGING_OFF",
            "Grafana (hack open logs) cannot run: the global logging stack (Loki, Alloy, Grafana) is off. Turn it on with: hack global up --logging",
        ));
    }
    let Some(host) = installed(&home) else {
        return Some(output::usage(
            machine,
            "open",
            "Cannot identify a configured global Grafana route; review the global logging Compose file or pass an explicit URL.",
        ));
    };
    let url = format!("https://{host}");
    let inventory = ingress::grafana(signal);
    let proxy = inventory.as_ref().and_then(|_| caddy(signal));
    if let Some(code) = interrupted_exit(signal) {
        return Some(Ok(code));
    }
    if !global::logging_enabled(&home)? || installed(&home) != Some(host) {
        return Some(output::failure(
            machine,
            "E_CONFIG_INVALID",
            "The configured Grafana route changed while checking service status. Run hack open again.",
        ));
    }
    let running = inventory
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter(|item| item.running);
    let serving = inventory.as_ref().map(|_| running.clone().next().is_some());
    let direct = ports::direct(
        &Url::parse(&url).ok()?,
        running.map(|item| item.ports.as_str()),
        Some(&ports::GRAFANA),
    );
    Route {
        url: &url,
        service: Some("grafana"),
        serving,
        direct,
        backend: Backend::Compose(proxy.as_deref()),
    }
    .show(machine, notice, signal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_literal_label_can_select_an_installed_grafana_host() {
        let select = |labels: &str| {
            let yaml =
                serde_yaml_ng::from_str(&format!("services:\n  grafana:\n    labels: {labels}\n"))
                    .unwrap();
            declared_host(&yaml)
        };
        assert_eq!(
            select(r#"{caddy: "logs.hack, logs.hack.local"}"#),
            Some("logs.hack.local")
        );
        assert_eq!(select("[a=b,caddy=logs.hack]"), Some("logs.hack"));
        for labels in [
            r#"{caddy: "logs.hack, $ROUTE"}"#,
            r#"["caddy=logs.hack", "caddy=logs.hack.local"]"#,
            "{caddy: custom.test}",
            "{caddy: true}",
            "[]",
        ] {
            assert_eq!(select(labels), None, "{labels}");
        }
    }
}
