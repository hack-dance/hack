//! Ordinary global status has a different wire format from --observe.
//! It can delegate backend startup, but only before selecting a live daemon.
//! Both reports use one Caddy snapshot for the service and ingress checks.
mod display;
use super::*;
use crate::project::registry;

// Interactive status waits as long for a stack as for docker info. Keep the
// short deadline for the independent --observe and proxy inspect probes.
const STATUS_LIMIT: Duration = Duration::from_secs(15);

// An uninstalled stack is a status result. A path we cannot validate
// still belongs to the compatibility reader before any engine contact.
#[derive(PartialEq)]
enum StackFile {
    Missing,
    Installed(String),
}

impl StackFile {
    fn read(home: &Path, name: &str) -> Option<Self> {
        let dir = home.join(name);
        if inputs::absent(&dir) {
            return Some(Self::Missing);
        }
        Some(match inputs::document(&dir.join("docker-compose.yml"))? {
            None => Self::Missing,
            Some(text) => Self::Installed(text),
        })
    }
}

#[derive(PartialEq)]
struct Plan {
    config: PathBuf,
    caddy: StackFile,
    logging: Option<StackFile>,
    #[cfg(target_os = "linux")]
    domains: Vec<String>,
}

impl Plan {
    fn read(home: &Path) -> Option<Self> {
        let config = settings::config_path()?;
        if !config.is_absolute() || !local(home) {
            return None;
        }
        config.to_str()?;
        // Preserve the inactive fields of the original status document for
        // local-only installations. Leave non-default configurations and
        // credential stores with their owner without opening the store.
        if !inputs::absent(&home.join("daemon/gateway")) {
            return None;
        }
        if let Some(text) = inputs::global_document(None)? {
            let value: Value = serde_json::from_str(&text).ok()?;
            if let Some(control) = value.as_object()?.get("controlPlane")
                && !control.as_object()?.is_empty()
            {
                return None;
            }
        }
        let projects = registry::read(&config.with_file_name("projects.json"))?;
        for (row, _) in registry::entries(&projects) {
            let dir = Path::new(row["projectDir"].as_str()?);
            let root = Path::new(row["repoRoot"].as_str()?);
            if !root.is_absolute() || dir != root.join(row["projectDirName"].as_str()?) {
                return None;
            }
            if inputs::absent(dir) {
                continue;
            }
            if let Some(source) = inputs::document(&dir.join("hack.config.json"))? {
                let doc: Value = serde_json::from_str(&source).ok()?;
                if doc.pointer("/controlPlane/gateway").is_some() {
                    return None;
                }
            }
        }
        let caddy = StackFile::read(home, "caddy")?;
        let logging = if logging_enabled(home)? {
            Some(StackFile::read(home, "logging")?)
        } else {
            None
        };
        Some(Self {
            config,
            caddy,
            logging,
            #[cfg(target_os = "linux")]
            domains: dns::domains()?,
        })
    }
}

// The classic command consumes Docker's JSON Lines, skipping malformed
// lines. Observe has a separate strict parser and reports incomplete input.
fn lines(raw: &[u8]) -> Vec<Value> {
    raw.split(|b| *b == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .filter(Value::is_object)
        .collect()
}

impl Client<'_> {
    fn classic_stack(
        &self,
        name: &str,
        stack: &StackFile,
        hint: &str,
    ) -> (Value, Option<Vec<Value>>) {
        if *stack == StackFile::Missing {
            let file = self.stack.home.join(name).join("docker-compose.yml");
            let message = format!("Missing {} ({hint})", file.display());
            return (json!({"ok":false, "error":message, "services":[]}), None);
        }
        let Some(bytes) = Task::inspect(
            self.stack.compose(name).args(["ps", "--format", "json"]),
            self.signal,
            STATUS_LIMIT,
        ) else {
            let file = self.stack.home.join(name).join("docker-compose.yml");
            let message = format!("Failed to read status for {}", file.display());
            return (json!({"ok":false, "error":message, "services":[]}), None);
        };
        let mut rows = lines(&bytes);
        let services = Self::services(name, &rows);
        // A row without an ID is still a displayed service. Only pass
        // actual IDs to the shared, strict Docker inspect argument check.
        rows.retain(|row| !value(row, "ID").is_empty());
        (services, Some(rows))
    }

    fn classic_networks(&self) -> io::Result<Option<Value>> {
        if interrupted_exit(self.signal).is_some() {
            return Ok(None);
        }
        let mut docker = self.stack.command();
        docker.args(["network", "ls", "--format", "json"]);
        // A deadline is not evidence that both expected networks are missing.
        let bytes = match Task::start(&mut docker, process::Kind::Status)
            .and_then(|task| task.inspection(self.signal, STATUS_LIMIT))
        {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::TimedOut => return Err(e),
            Err(_) => return Ok(None),
        };
        let mut result = Self::networks_from_rows(&lines(&bytes));
        if let Some(group) = result.as_object_mut() {
            group.remove("error");
        }
        Ok(Some(result))
    }
}

struct Status {
    caddy: Value,
    logging: Value,
    networks: Option<Value>,
    proxy: Value,
    dns: Option<Value>,
}

#[cfg(target_os = "linux")]
fn linux_dns(plan: &Plan, signal: &AtomicUsize) -> Value {
    let dns = dns::route(plan.domains.clone(), None, signal);
    json!({
        "platform":"linux", "resolver":dns["resolver"], "state":dns["state"],
        "code":dns["code"], "link":dns["link"], "message":dns["message"], "fix":dns["fix"]
    })
}

// Keep the wire types and the text order together. Plan::read rules out
// configured integrations and installations with a credential store.
fn inactive(path: &Path) -> [(&'static str, Value); 11] {
    [
        ("config_path", json!(path)),
        ("gateway_url", json!("http://127.0.0.1:7788")),
        ("gateway_bind", json!("127.0.0.1")),
        ("gateway_port", json!(7788)),
        ("allow_writes", json!(false)),
        ("gateway_enabled", json!(false)),
        ("gateway_projects_enabled", json!(0)),
        ("tokens_active", json!(0)),
        ("tokens_revoked", json!(0)),
        ("tokens_write", json!(0)),
        ("tokens_read", json!(0)),
    ]
}

impl Status {
    fn inspect(client: &Client<'_>, plan: &Plan, hint: &str) -> io::Result<Self> {
        thread::scope(|scope| {
            #[cfg(target_os = "linux")]
            let resolver = scope.spawn(|| linux_dns(plan, client.signal));
            let logs = scope.spawn(|| {
                if let Some(stack) = &plan.logging {
                    client.classic_stack("logging", stack, hint).0
                } else {
                    client.logging_off(STATUS_LIMIT)
                }
            });
            let networks = scope.spawn(|| client.classic_networks());
            let (caddy, rows) = client.classic_stack("caddy", &plan.caddy, hint);
            let proxy = match &plan.caddy {
                StackFile::Installed(text) => client.proxy(rows.as_deref(), text),
                StackFile::Missing => None,
            }
            .unwrap_or_else(|| json!({"ok":null,"readable":false,"issues":[]}));
            let logging = logs.join();
            let networks = networks.join();
            #[cfg(target_os = "linux")]
            let dns = Some(
                resolver
                    .join()
                    .map_err(|_| io::Error::other("DNS check failed"))?,
            );
            #[cfg(not(target_os = "linux"))]
            let dns = None;
            Ok(Self {
                caddy,
                proxy,
                logging: logging.map_err(|_| io::Error::other("Logging check failed"))?,
                networks: networks.map_err(|_| io::Error::other("Network check failed"))??,
                dns,
            })
        })
    }

    fn document(self, path: &Path) -> Value {
        let networks = self
            .networks
            .unwrap_or_else(|| json!({"ok":false,"missing":[INGRESS,LOGGING],"networks":[]}));
        // The classic summary ignores an unknown proxy and reports DNS
        // separately. When Docker cannot list disabled logging containers
        // its state is "unknown", a truthy value in the legacy result.
        let ok = self.caddy["ok"] == true
            && self.logging["ok"] != false
            && networks["ok"] == true
            && self.proxy["ok"] != false;
        let mut summary = json!({
            "caddy_ok":self.caddy["ok"], "logging_ok":self.logging["ok"],
            "networks_ok":networks["ok"], "proxy_network_ok":self.proxy["ok"],
            "gateway_enabled":false, "ok":ok
        });
        if let Some(dns) = &self.dns {
            summary["host_dns_ok"] = json!(dns["state"] == "configured");
        }
        let mut payload = json!({
            "generated_at":output::now(), "caddy":self.caddy, "proxy_network":self.proxy,
            "logging":self.logging, "networks":networks,
            "gateway": {
                "tokens":[], "warnings":[],
                "exposures":[
                  {"id":"lan","label":"Local network","state":"blocked","detail":"Gateway disabled","enabled":false},
                  {"id":"tailscale","label":"Tailscale","state":"disabled","detail":"Extension disabled","enabled":false},
                  {"id":"cloudflare","label":"Cloudflare","state":"disabled","detail":"Extension disabled","enabled":false}
                ]
            }, "summary":summary
        });
        for (key, val) in inactive(path) {
            payload["gateway"][key] = val;
        }
        if let Some(dns) = self.dns {
            payload["host_dns"] = dns;
        }
        payload
    }
}

pub(in crate::compose::global) fn run(
    cmd: &Invocation,
    home: PathBuf,
    native: bool,
    signal: &AtomicUsize,
) -> Option<io::Result<ExitCode>> {
    let plan = Plan::read(&home)?;
    let color = settings::color()?;
    let Some(program) = Program::on_path("docker") else {
        let message = if native {
            "Docker is not on PATH. Global status checks the shared Compose stack. For the selected Native project, run hack ps in its folder."
        } else {
            "Docker is not on PATH. Make the Docker CLI available and retry hack global status."
        };
        return Some(output::failure(
            cmd.flag("json"),
            "E_DOCKER_UNAVAILABLE",
            message,
        ));
    };
    let docker = program.to_str()?.to_owned();
    let stack = Stack {
        home,
        docker,
        context: None,
    };
    // Before a daemon has answered, a backend start may require a prompt.
    probe(stack.command().arg("info"), signal)?;
    if let Some(exit) = interrupted_exit(signal) {
        return Some(Ok(exit));
    }
    let client = Client {
        stack: &stack,
        signal,
    };
    let status = Status::inspect(&client, &plan, status_hint(native));
    if let Some(exit) = interrupted_exit(signal) {
        return Some(Ok(exit));
    }
    let fail = |code: &'static str, message: &str| -> io::Result<ExitCode> {
        if cmd.flag("json") {
            return output::stream::failure(code, message, None::<()>, signal);
        }
        // Losing the diagnostic reader must not turn a refusal into success.
        let _ = output::stream::line(io::stderr(), &format!("ERROR: {code}: {message}"), signal);
        Ok(interrupted_exit(signal).unwrap_or(ExitCode::FAILURE))
    };
    let status = match status {
        Ok(status) => status,
        Err(e) if e.kind() == io::ErrorKind::TimedOut => {
            return Some(fail(
                "E_TIMEOUT",
                "Docker did not list networks within 15 seconds.",
            ));
        }
        Err(error) => return Some(Err(error)),
    };
    if Plan::read(&stack.home).as_ref() != Some(&plan) {
        return Some(fail(
            "E_CONFIG_INVALID",
            "Global settings changed while checking status. Run hack global status again.",
        ));
    }
    Some(if cmd.flag("json") {
        output::stream::json(status.document(&plan.config), signal)
    } else {
        output::stream::write(signal, |out| {
            display::render(out, &status, &plan.config, color)
        })
    })
}
