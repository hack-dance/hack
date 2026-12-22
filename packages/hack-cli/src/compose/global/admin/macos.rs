//! Read-only macOS trust preview. Inspect the same public export and
//! Compose service as global trust. No files are copied onto the host.
pub(super) mod install;
use super::*;
use crate::mac_trust::{self, Keychain};
use std::time::{SystemTime, UNIX_EPOCH};
use x509_cert::ext::pkix::BasicConstraints;

const CONFIRM: &str = "after the keychain trust prompt; a non-interactive run accepts it";
const INVALID: &str = "Current Caddy Local CA is missing or invalid";
const UNREADABLE: &str = "The System keychain could not be read within the plan's probe deadline";
const TIMEOUT: Duration = Duration::from_secs(3);

enum Source {
    Missing,
    Unknown,
    Export(Vec<u8>),
}

struct Probe<'a> {
    stack: &'a Stack,
    signal: &'a AtomicUsize,
}
impl Probe<'_> {
    fn read(&self, cmd: &mut Command) -> Option<(i32, Vec<u8>)> {
        let output =
            Task::capture_bounded(cmd, &[], self.signal, TIMEOUT, 1024 * 1024, 65536).ok()?;
        Some((output.status.code()?, output.stdout))
    }

    fn current(&self) -> Option<Source> {
        let (code, bytes) = self.read(self.stack.compose("caddy").args(["ps", "-q", "caddy"]))?;
        if code == 124 {
            return None;
        }
        let id = std::str::from_utf8(&bytes).ok()?.trim();
        if code != 0 || id.is_empty() || id.contains('\n') {
            return Some(Source::Missing);
        }
        if !(12..=64).contains(&id.len()) || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let source = format!("{id}:/data/caddy/pki/authorities/local/root.crt");
        let (code, bytes) = self.read(self.stack.command().args(["cp", &source, "-"]))?;
        if code != 0 {
            return None;
        }
        Some(Source::Export(archive::root(&bytes)?.to_vec()))
    }
}

fn eligible(pem: &[u8], now: Duration) -> Result<Vec<u8>, &'static str> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let encoded = std::str::from_utf8(pem)
        .ok()
        .filter(|_| pem.len() <= 65536)
        .map(|s| s.trim_matches([' ', '\t', '\r', '\n']))
        .and_then(|s| s.strip_prefix("-----BEGIN CERTIFICATE-----"))
        .and_then(|s| s.strip_suffix("-----END CERTIFICATE-----"))
        .filter(|s| s.starts_with('\n') || s.starts_with("\r\n"))
        .ok_or(INVALID)?
        .replace(['\r', '\n'], "");
    let (der, cert) = mac_trust::certificates(pem).next().ok_or(INVALID)?;
    if STANDARD.encode(&der) != encoded {
        return Err(INVALID);
    }
    let tbs = cert.tbs_certificate;
    if !tbs
        .get::<BasicConstraints>()
        .ok()
        .flatten()
        .is_some_and(|(_, bc)| bc.ca)
    {
        return Err("Current Caddy Local CA certificate is not a CA");
    }
    if now < tbs.validity.not_before.to_unix_duration() {
        return Err("Current Caddy Local CA is not yet valid at the current time");
    }
    if now > tbs.validity.not_after.to_unix_duration() {
        return Err("Current Caddy Local CA has expired at the current time");
    }
    Ok(der)
}

fn installed(path: &Path, expected: &[u8], signal: &AtomicUsize) -> Option<bool> {
    if settings::var("HACK_HOST_PROBES_DISABLE")? == "1" {
        return None;
    }
    let keychain = Keychain {
        signal,
        deadline: TIMEOUT,
    };
    let list = keychain.listing()?;
    if !list.status.success()
        || !mac_trust::certificates(&list.stdout).any(|(der, _)| der == expected)
    {
        return Some(false);
    }
    keychain.trusted(path)
}

fn actions(plan: &mut Plan, path: &str, trusted: bool, unattended: bool) {
    if trusted {
        plan.user(
            "keychain-trust",
            "The System keychain already trusts this CA; no root step",
            "always",
        );
    } else {
        if unattended {
            let mut probe = root(
                "sudo-probe",
                "Check that sudo needs no password (stdin ignored); otherwise the keychain step is skipped",
                ["sudo", "-n", "true"].map(String::from).to_vec(),
                CONFIRM,
            );
            probe["gates"] = json!("keychain-trust");
            plan.steps.push(probe);
        }
        plan.steps.push(root(
            "keychain-trust",
            "Trust the exported CA for TLS in the macOS System keychain",
            [
                "sudo",
                "security",
                "add-trusted-cert",
                "-d",
                "-r",
                "trustRoot",
                "-k",
                mac_trust::STORE,
                path,
            ]
            .map(String::from)
            .to_vec(),
            CONFIRM,
        ));
    }
}

fn source(
    plan: &mut Plan,
    path: &str,
    exported: Option<&[u8]>,
    docker: Option<bool>,
    current: impl FnOnce() -> Source,
) -> Option<&'static str> {
    match docker {
        None => Some(
            "Docker did not answer in time; whether the run first copies a CA from the running Caddy is unknown",
        ),
        Some(false) if exported.is_none() => {
            plan.user(
                "start-docker",
                "Start the Docker backend, then copy the running Caddy's CA",
                "always (no exported CA and Docker is not running)",
            );
            Some("There is no exported CA yet; the run starts Docker and exports it first")
        }
        Some(false) => None,
        Some(true) => {
            plan.user(
                "export-ca",
                &format!(
                    "Copy the CA of the Caddy in the installed Compose stack to {path} (docker cp)"
                ),
                "always (Docker is running)",
            );
            match current() {
                Source::Unknown => Some("The running Caddy's CA could not be read"),
                Source::Export(pem) if Some(pem.as_slice()) != exported => Some(
                    "The run first replaces the export with a different CA from the running Caddy; the keychain step is decided for that CA during the run",
                ),
                _ => None,
            }
        }
    }
}

// The export directory itself can be missing on a fresh installation.
// Remember the first missing path and its physical parent so a probe cannot
// silently turn an empty preview into a decision about a newly exported CA.
enum Export<'a> {
    File(inputs::Prior),
    Missing(crate::saved::Directory, &'a Path),
}

impl<'a> Export<'a> {
    fn read(path: &'a Path) -> Option<Self> {
        let parent = path.parent()?;
        if !inputs::absent(parent) {
            return Some(Self::File(inputs::Prior::read(path)?));
        }
        let mut missing = parent;
        while inputs::absent(missing.parent()?) {
            missing = missing.parent()?;
        }
        let dir = crate::saved::Directory::hold(missing.parent()?, false)?;
        inputs::absent(missing).then_some(Self::Missing(dir, missing))
    }

    fn contents(&self) -> Option<&[u8]> {
        match self {
            Self::File(prior) => prior.text.as_deref().map(str::as_bytes),
            Self::Missing(..) => None,
        }
    }

    fn unchanged(&self, path: &Path) -> bool {
        match self {
            Self::File(prior) => inputs::Prior::read(path).as_ref() == Some(prior),
            Self::Missing(dir, missing) => dir.check().is_some() && inputs::absent(missing),
        }
    }
}

pub(super) fn trust(
    plan: &mut Plan,
    cmd: &Invocation,
    signal: &AtomicUsize,
    for_install: bool,
) -> Option<()> {
    let home = settings::absolute(&settings::home()?)?;
    let path = home.join("caddy/pki").join(cert::ROOT);
    let name = path.to_str()?;
    let export = Export::read(&path)?;
    let pem = export.contents();
    let stack = Stack {
        home,
        context: None,
        docker: "docker".into(),
    };
    let probe = Probe {
        stack: &stack,
        signal,
    };
    // Installation always exports from the newly started stack. A stale
    // file alone cannot describe the keychain actions that will follow.
    let (docker, selected) = if for_install {
        let current = probe.current().unwrap_or(Source::Unknown);
        if matches!(current, Source::Missing) {
            plan.block("keychain trust", "Install must locate the Caddy container after stack startup before exporting its CA; it does not fall back to an existing export", "A running Compose-selected Caddy container, then plan again");
            return Some(());
        }
        (Some(true), Some(current))
    } else {
        let status = probe.read(
            stack
                .command()
                .args(["info", "--format", "{{.ServerVersion}}"]),
        );
        let docker = match status {
            None | Some((124 | 127, _)) => None,
            Some((status, _)) => Some(status == 0),
        };
        (docker, None)
    };
    if let Some(reason) = source(plan, name, pem, docker, || {
        selected
            .or_else(|| probe.current())
            .unwrap_or(Source::Unknown)
    }) {
        plan.block(
            "keychain trust",
            reason,
            "hack global up (so the running Caddy's CA is exported), then plan again",
        );
    } else if let Some(pem) = pem {
        match eligible(pem, SystemTime::now().duration_since(UNIX_EPOCH).ok()?) {
            Err(issue) => plan.refuse(issue),
            Ok(der) => match installed(&path, &der, signal) {
                None => plan.block(
                    "keychain trust",
                    UNREADABLE,
                    "Readable System keychain state, then plan again",
                ),
                Some(trusted) => actions(
                    plan,
                    name,
                    trusted,
                    cmd.flag("no-interactive") || settings::non_interactive()?,
                ),
            },
        }
    } else {
        plan.refuse("No exported Caddy Local CA and no Caddy container to copy it from");
    }
    if !export.unchanged(&path) {
        plan.refuse("The exported Caddy Local CA changed during inspection. Run the plan again.");
    }
    if plan.refused.is_none() {
        plan.user("host-tls-env","Write Hack's host trust bundle and env script, and set them for launchd (launchctl setenv)","when the CA is eligible");
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_export_tree_must_stay_missing_during_the_probe() {
        use std::os::unix::fs::{DirBuilderExt, symlink};
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("trust-test-{}", std::process::id()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .unwrap();
        let home = root.join("global");
        let path = home.join("caddy/pki").join(cert::ROOT);
        let before = Export::read(&path).unwrap();
        assert!(before.contents().is_none() && before.unchanged(&path));
        symlink("absent", &home).unwrap();
        assert!(!before.unchanged(&path) && Export::read(&path).is_none());
        std::fs::remove_file(&home).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let empty = Export::read(&path).unwrap();
        assert!(empty.contents().is_none() && empty.unchanged(&path));
        std::fs::write(&path, b"public fixture").unwrap();
        assert!(!empty.unchanged(&path));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_different_origin_cannot_authorize_the_old_export() {
        let mut plan = Plan::new("trust");
        let issue = source(&mut plan, "/tmp/ca", Some(b"old"), Some(true), || {
            Source::Export(b"new".to_vec())
        });
        assert!(issue.unwrap().contains("different CA"));
        assert_eq!(plan.steps.len(), 1);
        assert_eq!(plan.steps[0]["id"], "export-ca");
        assert!(
            source(&mut plan, "/tmp/ca", Some(b"old"), Some(false), || panic!(
                "offline"
            ))
            .is_none()
        );
        assert!(
            source(&mut plan, "/tmp/ca", Some(b"old"), None, || panic!(
                "unavailable"
            ))
            .is_some()
        );
    }

    #[test]
    fn root_steps_are_descriptions_and_only_appear_when_needed() {
        for (trusted, unattended) in [(true, true), (true, false), (false, true), (false, false)] {
            let mut plan = Plan::new("trust");
            actions(&mut plan, "/space dir/public.crt", trusted, unattended);
            let steps = plan.steps;
            assert_eq!(steps.len(), if !trusted && unattended { 2 } else { 1 });
            let trust = steps.last().unwrap();
            if trusted {
                assert_eq!(trust["privilege"], "user");
                assert!(trust.get("argv").is_none());
            } else {
                assert_eq!(trust["argv"][8], "/space dir/public.crt");
                assert!(
                    trust["shell"]
                        .as_str()
                        .unwrap()
                        .ends_with("'/space dir/public.crt'")
                );
                if unattended {
                    assert_eq!(steps[0]["argv"], json!(["sudo", "-n", "true"]));
                    assert_eq!(steps[0]["gates"], "keychain-trust");
                }
            }
        }
    }

    #[test]
    fn only_a_single_canonical_export_can_reach_a_keychain_probe() {
        for pem in [
            b"".as_slice(),
            b"not a certificate",
            b"-----BEGIN CERTIFICATE-----\nAQID\n-----END CERTIFICATE-----",
        ] {
            assert_eq!(eligible(pem, Duration::ZERO), Err(INVALID));
        }
    }
}
