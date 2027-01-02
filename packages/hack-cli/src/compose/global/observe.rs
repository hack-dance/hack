//! One bounded snapshot per dependency. No startup, discovery through the
//! daemon, refresh, reconciliation or repair is allowed on this path.
mod dns;
pub(super) use dns::domains as resolver_domains;
#[cfg(target_os = "linux")]
pub(super) use dns::valid_interface;

pub(crate) fn installation_dns(signal: &AtomicUsize) -> Value {
    dns::inspect(None, signal)
}
pub(crate) fn default_dns(signal: &AtomicUsize) -> Value {
    dns::inspect_built_in(signal)
}
mod proxy;
pub(super) mod status;
use super::*;
use crate::inputs;
use serde_json::{Value, json};
use std::thread;

const UNKNOWN: &str = "unknown";
const INGRESS: &str = "hack-dev";
const LOGGING: &str = "hack-logging";
const READ_LIMIT: Duration = Duration::from_secs(5);
const UNREADABLE: &str = "This part could not be read";

fn all(checks: &[&Value]) -> Value {
    if checks.iter().any(|v| v.as_bool() == Some(false)) {
        json!(false)
    } else if checks.iter().all(|v| v.as_bool() == Some(true)) {
        json!(true)
    } else {
        json!(UNKNOWN)
    }
}

pub(super) fn strict_rows(raw: &[u8]) -> Option<Vec<Value>> {
    let text = std::str::from_utf8(raw).ok()?.trim();
    let rows = match serde_json::from_str(text) {
        Ok(Value::Array(list)) => list,
        Ok(v) => vec![v],
        Err(_) => text
            .lines()
            .filter(|s| !s.trim().is_empty())
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()
            .ok()?,
    };
    rows.iter().all(Value::is_object).then_some(rows)
}

fn value<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or_default()
}

/// Docker's status text for a container that is up: `Up` or `Up ...` (or
/// `running`, from older Compose), not marked paused or unhealthy. A
/// healthcheck that is still starting counts as up.
fn is_up(status: &str) -> bool {
    let status = status.to_lowercase();
    let up = matches!(status.split(' ').next(), Some("up" | "running"));
    up && !status.contains("(paused)") && !status.contains("(unhealthy)")
}

fn missing(error: &str) -> Value {
    json!({"ok":UNKNOWN,"error":error,"services":[]})
}

fn networks_missing(error: &str) -> Value {
    json!({"ok":UNKNOWN,"error":error,"networks":[],"missing":[]})
}

struct Client<'a> {
    stack: &'a Stack,
    signal: &'a AtomicUsize,
}
impl Client<'_> {
    fn read(&self, cmd: &mut Command) -> Option<Vec<u8>> {
        Task::inspect(cmd, self.signal, READ_LIMIT)
    }
    fn networks(&self) -> Value {
        let Some(raw) = self.read(
            self.stack
                .command()
                .args(["network", "ls", "--format", "json"]),
        ) else {
            return networks_missing("docker network ls did not answer");
        };
        let Some(rows) =
            strict_rows(&raw).filter(|rows| rows.iter().all(|r| r["Name"].is_string()))
        else {
            return networks_missing("docker network ls gave output that could not be read");
        };
        Self::networks_from_rows(&rows)
    }
    fn networks_from_rows(rows: &[Value]) -> Value {
        let names = [INGRESS, LOGGING];
        let networks:Vec<_>=rows.iter().filter(|r|names.contains(&value(r,"Name"))).map(|r|
            json!({"name":r["Name"],"id":value(r,"ID"),"driver":value(r,"Driver"),"scope":value(r,"Scope")})
        ).collect();
        let missing: Vec<_> = names
            .into_iter()
            .filter(|n| !networks.iter().any(|r| r["name"] == *n))
            .collect();
        json!({"ok":missing.is_empty(),"error":null,"networks":networks,"missing":missing})
    }

    fn logging_off(&self, limit: Duration) -> Value {
        let raw = Task::inspect(
            self.stack.command().args([
                "ps",
                "--filter",
                "label=com.docker.compose.project=hack-logging",
                "--format",
                "{{.ID}}\t{{.Label \"com.docker.compose.project.working_dir\"}}",
            ]),
            self.signal,
            limit,
        );
        let Some(lines) = raw.as_ref().and_then(|b| std::str::from_utf8(b).ok()) else {
            return json!({"ok":UNKNOWN,"error":"Could not ask Docker for the logging stack's containers","enabled":false,"services":[]});
        };
        let dir = self.stack.home.join("logging");
        let canonical = dir.canonicalize().unwrap_or_else(|_| dir.clone());
        let running = lines
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .filter(|(id, path)| {
                let root = Path::new(path.trim());
                !id.is_empty() && (root == dir || root == canonical)
            })
            .count();
        let reason=(running>0).then(||{
            let (verb,pronoun)=if running==1{("container is","it")}else{("containers are","them")};
            format!("Logging is off, but {running} logging {verb} still running. Stop {pronoun} with: hack global up")
        });
        json!({"ok":running==0,"error":reason,"enabled":false,"services":[]})
    }
    fn logging(&self, missing_hint: &str) -> Value {
        match logging_enabled(&self.stack.home) {
            Some(false) => self.logging_off(READ_LIMIT),
            Some(true) => self.stack_status("logging", missing_hint).0,
            None => missing(UNREADABLE),
        }
    }
    fn stack_status(&self, dir: &str, missing_hint: &str) -> (Value, Value) {
        let directory = self.stack.home.join(dir);
        let file = directory.join("docker-compose.yml");
        let file_text = match settings::read_regular(&file, 2 * 1024 * 1024) {
            Ok(b) => b,
            Err(e) => {
                // A dangling link also produces ENOENT. Only recommend
                // installation when the directory or file entry is absent.
                let absent = e.kind() == io::ErrorKind::NotFound
                    && (inputs::absent(&directory)
                        || (directory.is_dir() && inputs::absent(&file)));
                let (ok, error) = if absent {
                    (
                        json!(false),
                        format!("Missing {} ({missing_hint})", file.display()),
                    )
                } else {
                    (json!(UNKNOWN), format!("Could not read {}", file.display()))
                };
                return (
                    json!({"ok":ok,"error":error,"services":[]}),
                    json!({"ok":ok,"error":error,"issues":[],"readable":false}),
                );
            }
        };
        let Some(raw) = self.read(self.stack.compose(dir).args(["ps", "--format", "json"])) else {
            return (
                missing(&format!(
                    "docker compose ps did not answer for {}",
                    file.display()
                )),
                proxy::unknown(),
            );
        };
        let rows = strict_rows(&raw);
        let network = if dir == "caddy" {
            self.proxy(rows.as_deref(), &String::from_utf8_lossy(&file_text))
                .unwrap_or_else(proxy::unknown)
        } else {
            Value::Null
        };
        let Some(rows) = rows.filter(|rs| {
            rs.iter()
                .all(|r| r["Service"].is_string() && r["Status"].is_string())
        }) else {
            return (
                missing(&format!(
                    "docker compose ps gave output that could not be read for {}",
                    file.display()
                )),
                network,
            );
        };
        (Self::services(dir, &rows), network)
    }
    /// `compose ps` leaves stopped containers out, so the proxy stack is up
    /// only when Caddy, which serves the routes, is among the rows.
    fn services(dir: &str, rows: &[Value]) -> Value {
        let ok = !rows.is_empty()
            && rows.iter().all(|r| is_up(value(r, "Status")))
            && (dir != "caddy" || rows.iter().any(|r| value(r, "Service") == "caddy"));
        let services=rows.iter().map(|r|json!({"service":value(r,"Service"),"name":value(r,"Name"),"status":value(r,"Status"),"ports":value(r,"Ports")})).collect::<Vec<_>>();
        json!({"ok":ok,"error":null,"services":services})
    }
}

pub(in crate::compose) fn logging_enabled(home: &Path) -> Option<bool> {
    if let Some(text) = inputs::global_document(None)? {
        let doc: Value = serde_json::from_str(&text).ok()?;
        if let Some(v) = doc.pointer("/logging/enabled") {
            return match v.as_str() {
                Some("true") => Some(true),
                Some("false") => Some(false),
                _ => v.as_bool(),
            };
        }
    }
    home.join("logging").try_exists().ok()
}

fn probe_docker(
    stack: Option<&Stack>,
    signal: &AtomicUsize,
) -> (Value, Value, Option<&'static str>) {
    let Some(stack) = stack else {
        return (
            json!({"state":"not_installed","detail":"docker is not on PATH"}),
            json!(false),
            Some("Docker is not installed"),
        );
    };
    let result = Task::capture(
        stack
            .command()
            .args(["info", "--format", "{{.ServerVersion}}"]),
        &[],
        signal,
        Duration::from_secs(3),
    );
    match result.ok().and_then(|output| output.status.code()) {
        Some(0) => (json!({"state":"running","detail":null}), json!(true), None),
        Some(124) | None => (
            json!({"state":UNKNOWN,"detail":"docker info did not answer within 3 s"}),
            json!(UNKNOWN),
            Some("Docker did not answer in time"),
        ),
        // Diagnostic stderr can contain private socket names, credentials
        // or configuration. Preserve the exit code without echoing it.
        Some(code) => (
            json!({"state":"not_running","detail":format!("docker info exited {code}")}),
            json!(false),
            Some("Docker is not running (not started: this is an observe-only read)"),
        ),
    }
}

pub(super) fn run(
    cmd: &Invocation,
    home: PathBuf,
    missing_hint: &str,
    signal: &AtomicUsize,
) -> io::Result<ExitCode> {
    if !cmd.flag("json") {
        output::diagnostic(
            "ERROR: --observe prints JSON only: run hack global status --json --observe",
        );
        return Ok(ExitCode::from(2));
    }
    let stack = Program::on_path("docker")
        .and_then(|p| p.into_os_string().into_string().ok())
        .map(|docker| Stack {
            docker,
            home,
            context: None,
        });
    let (docker, docker_ok, reason) = probe_docker(stack.as_ref(), signal);
    if let Some(exit) = interrupted_exit(signal) {
        return Ok(exit);
    }
    let client = stack
        .as_ref()
        .filter(|_| reason.is_none())
        .map(|stack| Client { stack, signal });
    let (caddy, logging, networks, proxy, host) = thread::scope(|scope| {
        let dns = scope.spawn(|| dns::inspect(client.as_ref(), signal));
        let (caddy, logging, networks, proxy) = if let Some(client) = &client {
            let logs = scope.spawn(|| client.logging(missing_hint));
            let networks = scope.spawn(|| client.networks());
            let (caddy, proxy) = client.stack_status("caddy", missing_hint);
            (
                caddy,
                logs.join().unwrap_or_else(|_| missing(UNREADABLE)),
                networks
                    .join()
                    .unwrap_or_else(|_| networks_missing(UNREADABLE)),
                proxy,
            )
        } else {
            let message = reason.unwrap_or(UNREADABLE);
            (
                missing(message),
                missing(message),
                networks_missing(message),
                json!({"ok":UNKNOWN,"error":message,"issues":[],"readable":false}),
            )
        };
        (
            caddy,
            logging,
            networks,
            proxy,
            dns.join().unwrap_or_else(|_| dns::unknown()),
        )
    });
    if let Some(exit) = interrupted_exit(signal) {
        return Ok(exit);
    }
    let ok = all(&[
        &docker_ok,
        &caddy["ok"],
        &logging["ok"],
        &networks["ok"],
        &proxy["ok"],
        &host["ok"],
    ]);
    let summary = json!({"ok":ok,"docker_ok":docker_ok,"caddy_ok":caddy["ok"],"logging_ok":logging["ok"],
        "networks_ok":networks["ok"],"proxy_network_ok":proxy["ok"],"host_dns_ok":host["ok"]});
    output::result(json!({
        "schema":"hack.global-status.observe.v1","generated_at":output::now(),"observe":true,"platform":dns::PLATFORM,
        "docker":docker,"caddy":caddy,"logging":logging,"networks":networks,"proxy_network":proxy,"host_dns":host,"summary":summary,
    }))?;
    Ok(ExitCode::SUCCESS)
}

pub(super) fn proxy_issues(stack: &Stack, signal: &AtomicUsize, file: &str) -> Option<Vec<String>> {
    let client = Client { stack, signal };
    let raw = client.read(stack.compose("caddy").args(["ps", "--format", "json"]))?;
    let rows = strict_rows(&raw)?;
    let result = client.proxy(Some(&rows), file)?;
    result["issues"]
        .as_array()?
        .iter()
        .map(|v| Some(format!("- {}", v["message"].as_str()?)))
        .collect()
}
