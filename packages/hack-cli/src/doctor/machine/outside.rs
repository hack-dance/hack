//! The first doctor on a Linux host, before global setup. Compose is the
//! engine, no project is selected and the Hack home has no state to audit.
//! Any existing state keeps its previous owner. Decide that from files
//! alone. Docker, the resolver and the service manager are only read.
use super::*;
use crate::{
    compose::{doctor_plugin, global::default_dns},
    daemon,
    doctor::report::Progress,
    host::Program,
    inputs::absent,
    process::{self, Task, bounded_read, spawn_failure},
    proxy,
    session::config::{Mode, global_mux},
};
use std::{
    env,
    net::{IpAddr, ToSocketAddrs},
    path::PathBuf,
    time::Duration,
};

const TIMED_OUT: &str = "Timed out";
const MISSING_DOCKER: &str = "Executable not found in $PATH: \"docker\"";

/// Selected before the first observation. A later change to these files
/// cannot move this invocation to another owner.
struct Home {
    dir: PathBuf,
    user: PathBuf,
    config: PathBuf,
    registry_home: PathBuf,
    source: &'static str,
    reason: Option<&'static str>,
    mux: (Mode, bool),
    daemon_refusal: Option<String>,
    candidate: bool,
}

fn engine(exe: &Path) -> Option<(&'static str, Option<&'static str>)> {
    match config::configured_engine(None)? {
        // An unused home has no config, so only the environment remains.
        Some(Engine::Compose) => Some(("environment", None)),
        Some(Engine::Native) => None,
        None => {
            let Some(identity) = standard::identity() else {
                return Some(("default", None));
            };
            let available = standard::binary(exe, identity).is_some();
            let (engine, reason) = standard::machine(available)?.ok()?;
            (engine == "compose").then_some(("default", Some(reason)))
        }
    }
}

impl Home {
    fn unused(exe: &Path) -> Option<Self> {
        if !cfg!(target_os = "linux") || settings::pending_candidate() {
            return None;
        }
        for name in ["HACK_FZF_PATH", "HACK_MUTAGEN_PATH"] {
            if !settings::var(name)?.is_empty() {
                return None;
            }
        }
        // Without PATH a tool can still start from the system default. A
        // home from the account database also needs its previous owner.
        let user = PathBuf::from(settings::var("HOME")?);
        if !user.is_absolute() || env::var_os("PATH").is_none_or(|path| path.is_empty()) {
            return None;
        }
        let user = settings::absolute(&user)?;
        let dir = settings::absolute(&settings::home()?)?;
        let config = if settings::var("HACK_GLOBAL_CONFIG_PATH")?.is_empty() {
            dir.join("hack.config.json")
        } else {
            settings::config_path()?
        };
        let state = [
            "projects.json",
            "caddy",
            "logging",
            "bin/fzf",
            "bin/mutagen",
        ];
        if !absent(&config) || state.iter().any(|name| !absent(&dir.join(name))) {
            return None;
        }
        let daemon_refusal = daemon::unused(&dir)?;
        let candidate = !settings::var("HACK_CANDIDATE_ENTRYPOINT")?.is_empty();
        if !candidate && !daemon::service_auditable(&dir)? {
            return None;
        }
        let (source, reason) = engine(exe)?;
        Some(Self {
            mux: global_mux()?,
            candidate,
            dir,
            user,
            config,
            registry_home: registration::home()?,
            source,
            reason,
            daemon_refusal,
        })
    }

    /// The host trusts an extra CA that containers would not receive.
    fn ca_hint(&self) -> Option<String> {
        let own = [
            "caddy-host-trust-bundle.pem",
            "caddy-local-authority.crt",
            "caddy-verified-authority.crt",
        ]
        .map(|name| self.dir.join("caddy/pki").join(name));
        let name = ["SSL_CERT_FILE", "NODE_EXTRA_CA_CERTS"]
            .into_iter()
            .find(|name| {
                let value = env::var_os(name).unwrap_or_default();
                let value = value.to_string_lossy();
                let path = Path::new(settings::trim(&value));
                path.is_absolute()
                    && settings::absolute(path).is_none_or(|path| !own.contains(&path))
            })?;
        Some(format!(
            "Host sets {name}, and containers do not get that CA bundle. If HTTPS fails inside a container (SELF_SIGNED_CERT_IN_CHAIN, certificate verify failed), run: hack config set --global containers.host_ca_bundle auto"
        ))
    }
}

struct Machine<'a> {
    audit: Audit,
    home: &'a Home,
    /// Every request runs the file the docker row reports. A bare name
    /// could also find one in the current directory.
    docker: Option<PathBuf>,
    signal: &'a AtomicUsize,
}

type Finding = (&'static str, String);

fn warn(message: impl Into<String>) -> Finding {
    ("warn", message.into())
}
fn ok(message: impl Into<String>) -> Finding {
    ("ok", message.into())
}

fn shown(path: &Path) -> String {
    path.to_string_lossy().replace(char::is_control, "?")
}

impl Machine<'_> {
    fn check(&mut self, id: &str, run: impl FnOnce(&Self) -> Finding) -> &mut Value {
        let start = Instant::now();
        let (status, message) = run(self);
        self.audit.record(id, start, status, message)
    }

    /// A check made of several bounded reads also has a total budget.
    fn within(&mut self, id: &str, limit: Duration, run: impl FnOnce(&Self) -> Finding) {
        self.check(id, |machine| {
            let start = Instant::now();
            let finding = run(machine);
            if start.elapsed() >= limit {
                return warn(TIMED_OUT);
            }
            finding
        });
    }

    fn tool(&mut self, id: &str, name: &str) {
        self.check(id, |_| match Program::on_path(name) {
            Some(path) => ok(shown(&path)),
            None if name == "fzf" => warn("fzf not found (optional)"),
            None => warn("Not found (optional)"),
        });
    }

    fn mutagen(&self) -> Finding {
        let Some(path) = Program::on_path("mutagen") else {
            return warn("Not found (run: hack doctor --fix)");
        };
        let name = shown(&path);
        let reply = Task::capture_bounded(
            process::tool(&path).arg("version"),
            &[],
            self.signal,
            Duration::from_secs(10),
            64 * 1024,
            64 * 1024,
        );
        match reply {
            Ok(reply) if reply.status.success() => {
                let text = String::from_utf8_lossy(&reply.stdout);
                let line = settings::trim(&text).lines().next().unwrap_or_default();
                let line = settings::trim(line);
                ok(if line.is_empty() { &name } else { line })
            }
            Err(e) if let Some(reason) = spawn_failure(&e, &name) => ("error", reason),
            _ => warn(format!("{name} (version probe failed)")),
        }
    }

    fn tools(&mut self) {
        self.tool("bun", "bun");
        self.check("docker", |m| match &m.docker {
            Some(path) => ok(shown(path)),
            None => ("error", "Not found in PATH".into()),
        });
        self.check("docker compose", |m| {
            match doctor_plugin(m.docker.as_deref(), m.signal) {
                Ok(version) => ok(version),
                Err(message) => ("error", message),
            }
        });
        self.tool("brew (optional)", "brew");
        self.tool("dnsmasq (optional)", "dnsmasq");
        self.tool("mkcert (optional)", "mkcert");
        self.tool("fzf (optional)", "fzf");
        self.tool("tmux (sessions)", "tmux");
        self.check("mutagen", Self::mutagen);
        self.tool("go (optional)", "go");
        self.tool("caddy (optional)", "caddy");
        self.tool("asdf (optional)", "asdf");
    }

    /// Only a completed request describes the engine. A hung one is unknown.
    fn docker(&mut self, id: &str, args: &[&str], describe: impl FnOnce(Option<&[u8]>) -> Finding) {
        self.check(id, |machine| {
            let Some(file) = &machine.docker else {
                return ("error", MISSING_DOCKER.into());
            };
            let reply = Task::capture(
                process::tool(file).args(args),
                &[],
                machine.signal,
                Duration::from_secs(5),
            );
            match reply {
                Err(e) if e.kind() == io::ErrorKind::TimedOut => warn(TIMED_OUT),
                Ok(reply) if reply.status.success() => describe(Some(&reply.stdout)),
                Err(e) if let Some(reason) = spawn_failure(&e, "docker") => ("error", reason),
                _ => describe(None),
            }
        });
    }

    fn engine(&mut self) {
        self.docker("docker daemon", &["info"], |reply| match reply {
            Some(_) => ok("Docker is running"),
            None => ("error", "Docker daemon is not reachable".into()),
        });
        for name in ["hack-dev", "hack-logging"] {
            let args = ["network", "inspect", name];
            self.docker(&format!("network:{name}"), &args, |reply| match reply {
                Some(_) => ok(format!("Exists ({name})")),
                None => (
                    "error",
                    format!("Missing ({name}) (run: hack global install)"),
                ),
            });
        }
        let args = ["network", "inspect", "hack-dev"];
        self.docker("network:hack-dev subnet", &args, |reply| match reply {
            None => warn("Missing hack-dev (run: hack global install)"),
            Some(raw) if crate::compose::global::has_subnet(raw) => {
                ok("Subnet 172.30.0.0/16 present")
            }
            Some(_) => warn("Missing subnet 172.30.0.0/16 (run: hack doctor --fix)"),
        });
    }

    fn installation(&mut self) {
        let home = self.home;
        projects(&mut self.audit, &home.registry_home);
        self.check("global files", |_| {
            warn(format!(
                "Missing compose files under {} (run: hack global install)",
                home.dir.display()
            ))
        });
        self.check("daemon", |_| match &home.daemon_refusal {
            Some(reason) => warn(format!("hackd cannot start: {reason}")),
            None if home.candidate => ok(
                "hackd stopped; hackd is optional for candidate Compose workflows; daemon autostart and automatic repair are disabled.",
            ),
            None => warn("hackd not running (run: hack daemon start)"),
        });
        self.check("autostart login service", |_| {
            ok("No always-on projects marked.")
        });
        // A candidate never manages the login service of the stable release.
        let start = Instant::now();
        if !home.candidate
            && let Some(service) = daemon::audit(self.signal)
            && service.manager == Some("systemd")
        {
            let fix = service
                .next
                .map(|step| format!(" (run: {step})"))
                .unwrap_or_default();
            self.audit.record(
                "daemon service",
                start,
                if service.warn { "warn" } else { "ok" },
                format!("hackd systemd user service: {}{fix}", service.summary),
            );
        }
        self.check("gateway config", |_| {
            ok(format!(
                "Gateway disabled (enable per project if needed). Global config: {}",
                home.config.display()
            ))
        });
        self.check("gateway tokens", |_| {
            ok("active=0 (write=0, read=0), revoked=0")
        });
    }

    /// The system resolver can block on a slow server. Its thread owns no
    /// output and ends with this process.
    fn lookup(&mut self, id: &str, host: &'static str, limit: u64, dynamic: bool) {
        let limit = Duration::from_millis(limit);
        self.within(id, limit, |machine| {
            let until = Instant::now() + limit;
            let reply = bounded_read(machine.signal, limit, move || {
                let mut all = (host, 0).to_socket_addrs().ok()?;
                all.next().map(|address| address.ip())
            });
            let Some(address) = reply else {
                return warn(TIMED_OUT);
            };
            let Some(address) = address else {
                return warn(format!(
                    "Unable to resolve {host} (run: hack global install)"
                ));
            };
            let known = ["172.30.0.2", "127.0.0.1", "::1"]
                .iter()
                .any(|ip| ip.parse::<IpAddr>().is_ok_and(|ip| ip == address));
            let text = format!("{host} → {address}");
            let proxied = || {
                let file = machine.docker.as_deref()?;
                proxy::address(file, machine.signal, until)
            };
            if known || (dynamic && proxied() == Some(address)) {
                ok(text)
            } else {
                warn(text)
            }
        });
    }

    fn names(&mut self) {
        self.within("linux dns route", Duration::from_secs(13), |machine| {
            let route = default_dns(machine.signal);
            let mut message = route["message"].as_str().unwrap_or_default().to_owned();
            if let Some(code) = route["code"].as_str() {
                message.push_str(&format!(" (code={code})"));
            }
            for line in route["fix"].as_array().into_iter().flatten() {
                message.push_str(&format!("\nfix: {}", line.as_str().unwrap_or_default()));
            }
            if route["state"] == "configured" {
                ok(message)
            } else {
                warn(message)
            }
        });
        self.lookup("dns:hack.local", "doctor.hack.local", 3000, true);
        self.lookup("dns:hack", "logs.hack", 1500, false);
        self.lookup("dns:hack.gy", "logs.hack.gy", 1500, false);
    }

    fn proxy(&mut self) {
        let home = self.home;
        self.check("grafana", |_| {
            ok("Logging stack off (opt-in); turn it on with: hack global up --logging")
        });
        // Another Hack home can own a running proxy on this engine.
        self.within("proxy ports", Duration::from_secs(8), |machine| {
            let (healthy, message) = proxy::diagnose(
                machine.docker.as_deref(),
                "schemas.hack.local",
                machine.signal,
            );
            (if healthy { "ok" } else { "warn" }, message)
        });
        self.check("proxy network", |_| {
            warn(format!(
                "Missing {} (run: hack global install)",
                home.dir.join("caddy/docker-compose.yml").display()
            ))
        });
        self.check("coredns forwarding", |_| {
            warn("CoreDNS not running (run: hack global up)")
        });
        self.within("caddy local ca", Duration::from_secs(16), |machine| {
            let budget = Duration::from_secs(5);
            let found = match &machine.docker {
                Some(file) => proxy::identity(file, machine.signal, budget),
                None => Err(proxy::Unverified::Unavailable),
            };
            match found {
                Ok(_) => warn("Caddy CA export is missing; the running Caddy CA was verified"),
                Err(reason) => warn(reason.message()),
            }
        });
        const DETAIL: &str = "No exported Caddy Local CA to compare (run: hack global trust)";
        let trust = self.check("local ca trust", |_| {
            warn(format!(
                "Could not tell whether the local CA is trusted: {DETAIL}"
            ))
        });
        trust["caTrust"] = json!({
            "platform":"linux",
            "ca":{"path":home.dir.join("caddy/pki/caddy-local-authority.crt"),"state":"missing","fingerprint256":null},
            "system":{"store":null,"state":"unknown","detail":DETAIL},
            "nss":[],"state":"unknown"
        });
        if let Some(hint) = home.ca_hint() {
            self.audit.installation("host ca bundle", false, &hint);
        }
    }

    fn sessions(&self) -> Finding {
        const INSTALL: &str = "(run: install tmux with your package manager)";
        let tmux = Program::on_path("tmux");
        let tmux = tmux.as_deref().map(shown);
        match (self.home.mux, tmux) {
            ((Mode::Disabled, _), _) => ok("sessions.mux=none (session management disabled)"),
            ((Mode::Tmux, true), Some(path)) => ok(format!("sessions.mux=tmux ({path})")),
            ((Mode::Tmux, true), None) => {
                warn(format!("sessions.mux=tmux, but tmux is missing {INSTALL}"))
            }
            ((Mode::Tmux, false), Some(path)) => {
                ok(format!("sessions.mux=auto (using tmux: {path})"))
            }
            ((Mode::Tmux, false), None) => {
                warn(format!("sessions.mux=auto, but tmux is unavailable {INSTALL}"))
            }
            _ => (
                "error",
                "sessions.mux=zellij was removed in v5. Install tmux, then unset sessions.mux (and HACK_SESSIONS_MUX) or set it to tmux.".into(),
            ),
        }
    }

    fn project(&mut self) {
        self.check("project", |_| {
            warn("No .hack/ found in current path (run 'hack init' in a repo)")
        });
        self.check("sessions mux", Self::sessions);
        for id in ["DEV_HOST", "env mode"] {
            self.audit
                .installation(id, true, "Skipped (no .hack/ found)");
        }
        hygiene::observe(&mut self.audit, &self.home.config, self.signal);
        self.audit.machine_scope();
    }
}

/// None leaves the whole audit to the previous owner. Nothing has been
/// printed, and no program has run, before that decision.
pub(in crate::doctor) fn run(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    let home = Home::unused(exe)?;
    let signals = QuitSignals::listen().ok()?;
    let mut audit = Audit::default();
    install::machine(&mut audit, cmd, exe, signals.status.clone())?;
    if let Some(code) = interrupted_exit(&signals.status) {
        return Some(Ok(code));
    }
    Some(report(cmd.flag("json"), exe, &home, audit, &signals.status))
}

fn report(
    json: bool,
    exe: &Path,
    home: &Home,
    audit: Audit,
    signal: &AtomicUsize,
) -> io::Result<ExitCode> {
    if !json {
        let source = match home.source {
            "environment" => "HACK_RUNTIME_BACKEND",
            source => source,
        };
        output::text(&format!("Engine: Compose ({source})"))?;
    }
    let progress = Progress::start("Running doctor checks", json);
    let mut machine = Machine {
        audit,
        home,
        docker: Program::on_path("docker"),
        signal,
    };
    machine.check("browser local network", |_| {
        ok("Not applicable: this diagnostic concerns macOS browser Local Network privacy.")
    });
    binaries::observe(&mut machine.audit, exe, &home.user, &home.dir, signal, None);
    for part in [
        Machine::tools,
        Machine::engine,
        Machine::installation,
        Machine::names,
        Machine::proxy,
        Machine::project,
    ] {
        if let Some(code) = interrupted_exit(signal) {
            return Ok(code);
        }
        part(&mut machine);
    }
    if let Some(code) = interrupted_exit(signal) {
        return Ok(code);
    }
    machine
        .audit
        .outside(home.source, home.reason, json, progress)
}
