//! Scaffolds use the same draft services and route labels for both formats.
//! Backend selection affects source permissions and readiness independently.
use super::{Engine, Plan};
use indexmap::IndexMap;
use serde::Serialize;
use std::collections::BTreeSet;
use std::fmt::Write;

#[derive(Clone, PartialEq)]
pub(super) struct Draft {
    pub name: String,
    pub image: String,
    pub work: String,
    pub command: String,
    pub port: Option<u16>,
    pub label: String,
    pub comments: Vec<String>,
}

impl Draft {
    pub fn manual() -> Self {
        Self {
            name: "app".into(),
            image: "imbios/bun-node:latest".into(),
            work: "/app".into(),
            command: "bun run dev -- --port 3000 --host 0.0.0.0".into(),
            port: Some(3000),
            label: String::new(),
            comments: Vec::new(),
        }
    }
}

#[derive(Serialize)]
struct Oauth<'a> {
    enabled: bool,
    tld: &'a str,
}
#[derive(Serialize)]
struct Native<'a> {
    schema_version: u8,
    name: &'a str,
    dev_host: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    oauth: Option<Oauth<'a>>,
    services: IndexMap<&'a str, Service<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    routes: Option<Routes<'a>>,
}
#[derive(Serialize)]
struct Service<'a> {
    image: &'a str,
    working_directory: &'a str,
    command: Shell<'a>,
    mounts: [Mount; 1],
}
#[derive(Serialize)]
struct Shell<'a> {
    shell: &'a str,
}
#[derive(Serialize)]
struct Mount {
    source: &'static str,
    target: &'static str,
    access: &'static str,
}
#[derive(Serialize)]
struct Routes<'a> {
    http: IndexMap<&'a str, Route<'a>>,
}
#[derive(Serialize)]
struct Route<'a> {
    service: &'a str,
    port: u16,
    hostname: String,
}

fn alias(host: &str, tld: &str) -> Option<String> {
    if let Some(prefix) = host.strip_suffix(".hack.local") {
        return Some(format!("{prefix}.hack.{tld}"));
    }
    host.ends_with(".hack").then(|| format!("{host}.{tld}"))
}

impl Plan {
    fn access(&self) -> &'static str {
        if self.engine == Engine::Native {
            "read-only"
        } else {
            "read-write"
        }
    }
    pub fn readme(&self) -> String {
        let (template, sub) = if self.native {
            (include_str!("native.md.in"), "hostname")
        } else {
            (concat!(include_str!("compose.md.in"), "\n"), "sub")
        };
        let notice=self.oauth.as_ref().and_then(|tld|alias(&self.host,tld)).map_or_else(String::new,|host|format!("\nOAuth note:\n- OAuth-safe alias (public suffix): https://{host}\n- OAuth-safe subdomains: https://<{sub}>.{host} (e.g. api.{host})\n"));
        let unrouted = if self.routed() {
            ""
        } else {
            "No service has an HTTP route yet, so nothing is served and `hack open` has\nnothing to open. Once `routes.http` has an entry:\n\n"
        };
        let runtime = if self.engine == Engine::Native {
            "Native mounts the checkout read-only, including ignored files. Only share it\nwith services you trust. To grant access for one start, run\n`HACK_NATIVE_SHARED_SOURCE=1 hack up --detach`.\n\nHTTP routes use the Native HTTPS frontend."
        } else {
            "Routes go through the global proxy, which `hack global install` sets up\n(needs sudo)."
        };
        template
            .replace("@RUNTIME@", runtime)
            .replace("@ACCESS@", self.access())
            .replace("@UNROUTED@", unrouted)
            .replace("@OAUTH@", &notice)
            .replace("@DEV_HOST@", &self.host)
    }
    pub fn config(&self) -> Option<String> {
        let json = if self.native {
            self.native_json()?
        } else {
            self.legacy_json()?
        };
        Some(json + "\n")
    }
    fn native_json(&self) -> Option<String> {
        let mut services = IndexMap::new();
        let mut http = IndexMap::new();
        let mut labels = BTreeSet::from(["project".to_string()]);
        let mut primary = true;
        for service in &self.services {
            let name = service.name.as_str();
            let entry = Service {
                image: &service.image,
                working_directory: &service.work,
                command: Shell {
                    shell: &service.command,
                },
                mounts: [Mount {
                    source: ".",
                    target: "/app",
                    access: self.access(),
                }],
            };
            if services.insert(name, entry).is_some() {
                return None;
            }
            if let Some(port) = service.port {
                let hostname = if service.label.is_empty() && primary {
                    primary = false;
                    "project".to_owned()
                } else {
                    let base = if service.label.is_empty() {
                        name
                    } else {
                        service.label.as_str()
                    };
                    let mut next = base.to_owned();
                    let mut n = 2;
                    while !labels.insert(next.clone()) {
                        next = format!("{base}-{n}");
                        n += 1;
                    }
                    next
                };
                http.insert(
                    name,
                    Route {
                        service: name,
                        port,
                        hostname,
                    },
                );
            }
        }
        let oauth = self.oauth.as_ref().map(|tld| Oauth { enabled: true, tld });
        let routes = (!http.is_empty()).then_some(Routes { http });
        serde_json::to_string_pretty(&Native {
            schema_version: 1,
            name: &self.name,
            dev_host: &self.host,
            oauth,
            services,
            routes,
        })
        .ok()
    }
    fn legacy_json(&self) -> Option<String> {
        #[derive(Serialize)]
        struct Legacy<'a> {
            #[serde(rename = "$schema")]
            schema: &'static str,
            name: &'a str,
            dev_host: &'a str,
            logs: Logs,
            internal: Network,
            oauth: Oauth<'a>,
            open: Open,
        }
        #[derive(Serialize)]
        struct Logs {
            follow_backend: &'static str,
            snapshot_backend: &'static str,
            clear_on_down: bool,
        }
        #[derive(Serialize)]
        struct Network {
            dns: bool,
            tls: bool,
        }
        #[derive(Serialize)]
        struct Open {
            prefer: &'static str,
        }
        serde_json::to_string_pretty(&Legacy {
            schema: "https://schemas.hack.local/hack.config.schema.json",
            name: &self.name,
            dev_host: &self.host,
            logs: Logs {
                follow_backend: "compose",
                snapshot_backend: "loki",
                clear_on_down: false,
            },
            internal: Network {
                dns: true,
                tls: true,
            },
            oauth: Oauth {
                enabled: self.oauth.is_some(),
                tld: self.oauth.as_deref().unwrap_or("gy"),
            },
            open: Open { prefer: "auto" },
        })
        .ok()
    }
}

fn scalar(value: &str) -> Option<String> {
    // Keep commands and host names single-line. JSON strings are valid YAML.
    let safe = !value.contains(['\n', '\r', '\t', '#'])
        && !value.contains(": ")
        && value.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '/')
        && serde_yaml_ng::from_str::<serde_yaml_ng::Value>(value)
            .is_ok_and(|v| v.as_str() == Some(value));
    if safe {
        Some(value.to_owned())
    } else {
        serde_json::to_string(value).ok()
    }
}

impl Plan {
    pub fn compose(&self) -> Option<String> {
        let mut doc = String::new();
        if !self.header.is_empty() {
            doc.push_str("# --- hack-init discovery notes ---\n");
            for line in &self.header {
                if line.is_empty() {
                    doc.push_str("#\n")
                } else {
                    writeln!(doc, "# {line}").ok()?;
                }
            }
            doc.push('\n');
        }
        writeln!(doc, "name: {}\nservices:", scalar(&self.name)?).ok()?;
        let native = self.engine == Engine::Native;
        for service in &self.services {
            let name = scalar(&service.name)?;
            let probe = service.port.filter(|_| native);
            if !service.comments.is_empty() || probe.is_some() {
                writeln!(doc, "  # hack-init: {}", service.name).ok()?;
                for line in &service.comments {
                    writeln!(doc, "  # {line}").ok()?;
                }
                if let Some(port) = probe {
                    writeln!(doc,"  # Native readiness: GET / on port {port} inside the container must return 2xx.\n  # Point healthcheck.x-hack-http.path at your app's health endpoint if / does not.").ok()?;
                }
            }
            writeln!(doc,"  {name}:\n    image: {}\n    working_dir: {}\n    volumes:\n      - ..:/app\n    command: {}",scalar(&service.image)?,scalar(&service.work)?,scalar(&service.command)?).ok()?;
            if let Some(port) = service.port {
                let host = if service.label.is_empty() {
                    self.host.clone()
                } else {
                    format!("{}.{}", service.label, self.host)
                };
                let primary = match self.oauth.as_ref().and_then(|tld| alias(&host, tld)) {
                    Some(other) => serde_json::to_string(&format!("{host}, {other}")).ok()?,
                    None => scalar(&host)?,
                };
                writeln!(doc,"    labels:\n      caddy: {primary}\n      caddy.reverse_proxy: \"{{{{upstreams {port}}}}}\"\n      caddy.tls: internal\n    networks:\n      - hack-dev\n      - default").ok()?;
            }
            if let Some(port) = probe {
                writeln!(doc,"    healthcheck:\n      x-hack-http:\n        port: {port}\n        path: /\n        interval_ms: 1000\n        timeout_ms: 2000\n        retries: 60\n        start_period_ms: 120000").ok()?;
            }
        }
        doc.push_str("networks:\n  hack-dev:\n    external: true\n");
        if native {
            doc.push_str("    x-hack-isolated: true\n");
        }
        Some(doc)
    }
}
