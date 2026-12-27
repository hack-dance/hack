//! Report where each setting came from, without the values.
use super::*;
use std::env;

pub(super) fn display(name: &str) -> Option<String> {
    let file = native::machine::directory(name)?.join("settings.json");
    let home = env::var_os("HOME")?;
    let path = match file.strip_prefix(home) {
        Ok(rest) => format!("~/{}", rest.to_str()?),
        Err(_) => file.to_str()?.to_owned(),
    };
    (!path.chars().any(char::is_control)).then_some(path)
}

fn routed_without_probe(service: &Value) -> bool {
    if !["caddy", "caddy.tls", "caddy.reverse_proxy"]
        .iter()
        .any(|&key| {
            let labels = &service["labels"];
            labels.get(key).is_some()
                || labels.as_array().is_some_and(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .any(|s| s.split('=').next() == Some(key))
                })
        })
    {
        return false;
    }
    let Some(health) = service.get("healthcheck") else {
        return false;
    };
    if health["disable"] == true || !health.is_object() {
        return true;
    }
    let test = &health["test"];
    !(health.get("x-hack-http").is_some()
        || test.as_str().is_some_and(|s| !s.is_empty())
        || test
            .as_array()
            .is_some_and(|v| !v.is_empty() && v[0] != "NONE"))
}

impl Check<'_> {
    /// A Direct VM on Linux has no routes, so probe advice does not apply.
    pub(super) fn origins(&self, audit: &mut Audit, routed: bool) {
        let start = Instant::now();
        let info = &self.info;
        let project = info.project_adaptation;
        let mut origins = json!({});
        let mut description = vec![];
        let origin = |key: &str, machine: bool| {
            if env::var_os(key).is_some() {
                "env"
            } else if machine {
                "machine"
            } else {
                "unset"
            }
        };
        for (key, value) in [
            ("adaptation", if project { "project" } else { "unset" }),
            (
                "sharedSource",
                origin("HACK_NATIVE_SHARED_SOURCE", info.machine_share),
            ),
            (
                "dependencies",
                origin("HACK_NATIVE_DEPENDENCIES", info.dependencies),
            ),
            (
                "allowHosts",
                origin("HACK_NATIVE_ALLOW_HOSTS", info.machine_hosts),
            ),
            (
                "preparedBase",
                if env::var_os("HACK_NATIVE_PREPARED_BASE_STORE").is_some() {
                    "env"
                } else {
                    origin("HACK_NATIVE_PREPARED_BASE", info.machine_base)
                },
            ),
            (
                "https",
                origin("HACK_NATIVE_CADDY_BINARY", info.machine_https),
            ),
            ("aws", "unset"),
            ("gcloud", origin("HACK_NATIVE_GCLOUD_ADC", false)),
        ] {
            origins[key] = json!(value);
            description.push(format!("{key}: {value}"));
        }
        let mut warnings = vec![];
        let mut reasons = vec![];
        let mut warn = |code: &'static str, message: String| {
            warnings.push(code);
            reasons.push(message);
        };
        if !info.shared {
            warn("shared_source_not_granted","the project share is not granted (set sharedSource in the machine settings or HACK_NATIVE_SHARED_SOURCE=1), so native up and restart refuse".into());
        }
        let internal = &self.config["internal"];
        if internal["dns"] != false || internal["tls"] != false {
            warn("internal_dns_tls_not_applied","hack.config.json internal DNS and container CA trust are not applied on native, so containers cannot reach routes by their HTTPS names".into());
        }
        let routes = self.doc["services"]
            .as_object()
            .expect("validated services")
            .values()
            .filter(|s| routed && routed_without_probe(s))
            .count();
        if routes > 0 {
            warn(
                "routes_without_probes",
                format!(
                    "{routes} routed service(s) have a disabled or timing-only healthcheck, which native route readiness cannot use (add httpProbes to the adaptation)"
                ),
            );
        }
        if env::var_os("HACK_NATIVE_AWS_REGION").is_some_and(|v| !v.is_empty()) {
            warn(
                "aws_region_without_profile",
                "HACK_NATIVE_AWS_REGION is ignored without HACK_NATIVE_AWS_PROFILE".into(),
            );
        }
        if info.unread_files {
            warn("unread_project_settings_files","files in .hack/native/ other than adaptation*.json are not read (grants and host settings belong in the machine settings file)".into());
        }
        let mut msg = format!(
            "Origins ({}). Machine settings: {} ({}).",
            description.join(", "),
            self.settings_file,
            if info.machine_present {
                "read"
            } else {
                "absent"
            }
        );
        let status = if warnings.is_empty() {
            "ok"
        } else {
            msg.push_str(&format!(" Native: {}.", reasons.join("; ")));
            "warn"
        };
        let mut report = json!({"origins":origins,"adaptationFiles":if project {vec![".hack/native/adaptation.json"]} else {vec![]},
            "machineSettings":{"path":self.settings_file,"present":info.machine_present},"warnings":warnings});
        if routes > 0 {
            report["routesWithoutProbes"] = json!(routes);
        }
        audit.record("native settings", start, status, msg)["nativeSettings"] = report;
    }
}
