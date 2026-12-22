//! Shutdown and log removal use the machine stack, never a selected project.
use super::{Stack, change, inherited, observe};
use crate::{
    compose::resources::Engine, inputs::Prior, output, process::interrupted_exit, prompt,
    saved::Directory,
};
use std::{io, path::Path, process::ExitCode, sync::atomic::AtomicUsize};

fn error(message: &str) -> io::Result<ExitCode> {
    output::diagnostic(&format!("ERROR: {message}"));
    Ok(ExitCode::FAILURE)
}

pub(super) fn supports_down(home: &Path, interactive: bool) -> Option<()> {
    // Leave the unsupported bridge and the privileged DNS workflows with
    // their original owner. Choose once, before issuing either down.
    if !super::local(home) {
        return None;
    }
    if cfg!(target_os = "macos") && interactive {
        return None;
    }
    if cfg!(target_os = "linux") {
        for path in [
            "/etc/systemd/system/hack-dns@.service",
            "/etc/udev/rules.d/90-hack-dns.rules",
            "/etc/NetworkManager/dnsmasq.d/hack.conf",
        ] {
            if Path::new(path).try_exists().ok()? {
                return None;
            }
        }
    }
    Some(())
}

pub(super) fn down(stack: &Stack, signal: &AtomicUsize) -> io::Result<ExitCode> {
    let mut code = 0;
    if stack.home.join("logging/docker-compose.yml").try_exists()? {
        code = inherited(stack.compose("logging").arg("down"), signal)?;
    }
    if let Some(exit) = interrupted_exit(signal) {
        return Ok(exit);
    }
    let proxy = stack.home.join("caddy");
    if proxy.join("docker-compose.yml").try_exists()? {
        let result = change::run(&proxy, signal, |current| {
            if !current() {
                return Err(io::Error::other("Global proxy changed before shutdown."));
            }
            inherited(stack.compose("caddy").arg("down"), signal)
        })?;
        if code == 0 {
            code = result
        }
    }
    // Linux checks the routed suffixes when offering host DNS cleanup,
    // even after both Compose stacks have already stopped.
    if cfg!(target_os = "linux") && code == 0 {
        match crate::inputs::global_domain(None) {
            Some(Some(domain)) if !crate::config::domain(&domain.trim().to_ascii_lowercase()) => {
                return error(
                    "default_domain must be a valid domain suffix, such as hack.local or hack.gy",
                );
            }
            None => return error("default_domain must be a domain string"),
            _ => (),
        }
    }
    if code == 0 {
        output::text("Global infra is down")?
    }
    Ok(ExitCode::from(code))
}

fn leftovers(signal: &AtomicUsize) -> io::Result<ExitCode> {
    let found = Engine::new(signal).and_then(|client| {
        client.read(&[
            "volume",
            "ls",
            "-q",
            "--filter",
            "label=com.docker.compose.project=hack-logging",
        ])
    });
    let Some(found) = found else {
        return error("Could not ask Docker for the logging stack's volumes. Nothing was reset.");
    };
    let volumes = found.split_whitespace().collect::<Vec<_>>();
    if volumes.is_empty() {
        output::text(
            "The logging stack (Loki, Alloy, Grafana) is off, with no files or volumes here, so there are no logs to reset. Turn it on with: hack global up --logging",
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    // The diagnostic contains a shell command. Never interpolate arbitrary
    // subprocess output or suggest removing volumes from an unknown home.
    if volumes.iter().any(|name| {
        !name.as_bytes()[0].is_ascii_alphanumeric()
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    }) {
        return error("Docker returned an invalid volume name. Nothing was reset.");
    }
    let count = volumes.len();
    error(&format!(
        "The logging stack is off and its files are gone, but Docker still has {count} of its volume{}: {}.\nHack cannot tell which Hack home made them, so it did not delete them. If they are this home's, remove them with:\n  docker volume rm {}",
        if count == 1 { "" } else { "s" },
        volumes.join(", "),
        volumes.join(" ")
    ))
}

struct Selection<'a> {
    client: Engine<'a>,
    daemon: String,
    dir: Directory,
    compose: Prior,
    env: Prior,
}

impl<'a> Selection<'a> {
    fn read(path: &Path, signal: &'a AtomicUsize) -> Option<Self> {
        let dir = Directory::hold(path, false)?;
        let compose = Prior::read(&path.join("docker-compose.yml"))?;
        compose.text.as_ref()?;
        let env = Prior::read(&path.join(".env"))?;
        let mut client = Engine::new(signal)?;
        client.pin()?;
        let daemon = client.daemon()?;
        Some(Self {
            client,
            daemon,
            dir,
            compose,
            env,
        })
    }
    fn current(&self) -> bool {
        self.client.daemon().as_ref() == Some(&self.daemon)
            && self.dir.check().is_some()
            && Prior::read(&self.dir.path().join("docker-compose.yml")).as_ref()
                == Some(&self.compose)
            && Prior::read(&self.dir.path().join(".env")).as_ref() == Some(&self.env)
    }
}

pub(super) fn reset(
    stack: &Stack,
    interactive: bool,
    signal: &AtomicUsize,
) -> io::Result<ExitCode> {
    let dir = stack.home.join("logging");
    let file = dir.join("docker-compose.yml");
    if !file.try_exists()? {
        if observe::logging_enabled(&stack.home) == Some(false) {
            return leftovers(signal);
        }
        return error(&format!(
            "Missing {}. Run: hack global install",
            file.display()
        ));
    }
    if !interactive {
        return Ok(ExitCode::SUCCESS);
    }
    let Some(selection) = Selection::read(&dir, signal) else {
        return error("Cannot verify the logging stack and Docker engine. Nothing was reset.");
    };
    let message = "This will stop the logging stack and delete its volumes: ALL Loki logs, Grafana state and Alloy read positions.\r\nContinue?";
    match prompt::ask(signal, |p| p.confirm(message, false)) {
        Ok(true) => (),
        Ok(false) => return Ok(ExitCode::SUCCESS),
        Err(prompt::Error::Canceled) => return Ok(ExitCode::from(130)),
        Err(_) => return error("Cannot confirm log deletion. Nothing was reset."),
    }
    if !selection.current() {
        return error("The logging stack or Docker engine changed. Nothing was reset.");
    }
    let mut command = stack.compose("logging");
    selection.client.apply_transport(&mut command);
    output::diagnostic("Stopping logging stack and removing volumes…");
    let code = inherited(command.args(["down", "-v", "--remove-orphans"]), signal)?;
    if code == 0 {
        output::text("Logs wiped (fresh volumes next time the stack starts)")?
    }
    Ok(ExitCode::from(code))
}
