//! mkcert owns certificate/key generation. Caddy exports only a validated
//! public root to the path that can be mounted by project containers.
use super::*;
use crate::{inputs::Prior, saved::Directory};
use std::fs;

fn file_base(hosts: &[&str]) -> String {
    let mut name = hosts[0].to_lowercase().replace('*', "wildcard");
    name = name
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if name.is_empty() {
        name = "cert".into();
    }
    if hosts.len() > 1 {
        name.push_str(&format!("+{}", hosts.len() - 1));
    }
    name
}

fn installed(program: &str, signal: &AtomicUsize) -> bool {
    let Some(root) = probe(process::tool(program).arg("-CAROOT"), signal) else {
        return false;
    };
    let dir = Path::new(root.trim());
    !dir.as_os_str().is_empty()
        && ["rootCA.pem", "rootCA-key.pem"]
            .iter()
            .all(|name| dir.join(name).exists())
}

pub(super) fn generate(
    cmd: &Invocation,
    home: &Path,
    signal: &AtomicUsize,
) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&["@hosts", "out", "install", "no-interactive"]) {
        return None;
    }
    let Some(program) = Program::on_path("mkcert") else {
        if cfg!(target_os = "macos") {
            return None;
        }
        output::diagnostic(
            "mkcert is not installed. Install it to generate local certs.\nmacOS: brew install mkcert",
        );
        return Some(Ok(ExitCode::FAILURE));
    };
    let program = program.to_str()?;
    let hosts: Vec<_> = cmd
        .values("@hosts")
        .map(settings::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if hosts.is_empty()
        || hosts
            .iter()
            .any(|s| s.starts_with('-') || s.chars().any(char::is_control))
    {
        return Some(output::failure(
            false,
            "E_USAGE",
            "Provide host names to generate a certificate.",
        ));
    }
    let dir = match cmd.value("out") {
        Some(path) => settings::absolute(Path::new(path))?,
        None => home.join("certs"),
    };
    Some(issue(cmd, program, &hosts, &dir, signal))
}

fn issue(
    cmd: &Invocation,
    program: &str,
    hosts: &[&str],
    dir: &Path,
    signal: &AtomicUsize,
) -> io::Result<ExitCode> {
    let base = file_base(hosts);
    let cert = dir.join(format!("{base}.pem"));
    let key = dir.join(format!("{base}-key.pem"));
    if let Some(exit) = interrupted_exit(signal) {
        return Ok(exit);
    }
    fs::create_dir_all(dir)?;
    let safe = || {
        [cert.as_path(), key.as_path()].into_iter().all(|path| {
            use std::os::unix::fs::MetadataExt;
            match path.symlink_metadata() {
                Ok(m) => m.is_file() && m.nlink() == 1 && m.uid() == unsafe { libc::getuid() },
                Err(e) => e.kind() == io::ErrorKind::NotFound,
            }
        })
    };
    let refused = || {
        output::failure(
            false,
            "E_CONFIG_INVALID",
            "Cannot safely write local certificate files.",
        )
    };
    if !safe() {
        return refused();
    }
    if cmd.flag("install") {
        output::diagnostic("Installing mkcert local CA…");
        let status = inherited(process::tool(program).arg("-install"), signal)?;
        if status != 0 {
            return Ok(ExitCode::from(status));
        }
    } else if !installed(program, signal) {
        output::diagnostic(
            "mkcert local CA is not installed. Run `hack global cert --install` (or `mkcert -install`) to trust generated certs.",
        );
    }
    if let Some(exit) = interrupted_exit(signal) {
        return Ok(exit);
    }
    if !safe() {
        return refused();
    }
    output::diagnostic("Generating cert with mkcert…");
    let status = inherited(
        process::tool(program)
            .arg("-cert-file")
            .arg(&cert)
            .arg("-key-file")
            .arg(&key)
            .args(hosts),
        signal,
    )?;
    if status == 0 {
        output::text(&format!(
            "mkcert\nCert: {}\nKey: {}",
            cert.display(),
            key.display()
        ))?;
    }
    Ok(ExitCode::from(status))
}

pub(super) const ROOT: &str = "caddy-local-authority.crt";

fn caddy(stack: &Stack, signal: &AtomicUsize) -> Option<String> {
    let result = probe(stack.compose("caddy").args(["ps", "-q", "caddy"]), signal)?;
    let id = result.trim();
    ((12..=64).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_hexdigit()))
        .then(|| id.to_owned())
}

fn invalid() -> io::Error {
    io::Error::other("Unable to verify Caddy public root export.")
}

fn copy_root(
    dir: &Directory,
    stack: &Stack,
    id: &str,
    signal: &AtomicUsize,
) -> io::Result<Vec<u8>> {
    let stage = dir
        .claim_child(&format!(".export-{}", process::uuid()?))
        .flatten()
        .ok_or_else(invalid)?;
    let path = stage.path().join("root.crt");
    let result = (|| {
        let source = format!("{id}:/data/caddy/pki/authorities/local/root.crt");
        let mut command = stack.command();
        command
            .args(["cp", &source])
            .arg(&path)
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        if inherited(&mut command, signal)? != 0 || stage.check().is_none() {
            return Err(invalid());
        }
        settings::read_regular(&path, 128 * 1024)
    })();
    stage.unlink(c"root.crt");
    dir.retire_child(&stage).ok_or_else(invalid)?;
    result
}

pub(super) fn export(stack: &Stack, print: bool, signal: &AtomicUsize) -> io::Result<ExitCode> {
    let Some(id) = caddy(stack, signal) else {
        output::diagnostic(
            "Unable to locate Caddy container to export CA cert (is global infra up?)",
        );
        return Ok(ExitCode::FAILURE);
    };
    let caddy_dir = stack.home.join("caddy");
    let pki = caddy_dir.join("pki");
    let target = pki.join(ROOT);
    let save = || {
        let parent = Directory::hold(&caddy_dir, false).ok_or_else(invalid)?;
        if crate::inputs::absent(&pki) {
            fs::create_dir(&pki)?;
        }
        let dir = Directory::hold(&pki, false).ok_or_else(invalid)?;
        let prior = Prior::read(&target)
            .filter(|file| !file.readonly())
            .ok_or_else(invalid)?;
        let pem = copy_root(&dir, stack, &id, signal)?;
        dir.publish_caddy_root(&pem, prior.text.is_none(), || {
            if caddy(stack, signal).as_deref() != Some(id.as_str())
                || parent.check().is_none()
                || Prior::read(&target).as_ref() != Some(&prior)
                || interrupted_exit(signal).is_some()
            {
                return Err(invalid());
            }
            Ok(())
        })?;
        Ok::<_, io::Error>(pem)
    };
    let Ok(pem) = save() else {
        return output::failure(false, "E_UNEXPECTED", "Failed to export Caddy Local CA.");
    };
    if print {
        output::text(std::str::from_utf8(&pem).map_err(|_| invalid())?)?;
    } else {
        output::text(&target.to_string_lossy())?;
    }
    Ok(ExitCode::SUCCESS)
}
