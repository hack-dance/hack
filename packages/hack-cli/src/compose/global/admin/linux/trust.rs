//! The administrator plan is read-only. Derive each step from a verified
//! running public certificate and from the system's own tool paths.
mod apply;
use super::{
    authority::{self, Root},
    *,
};
pub(in crate::compose::global) use apply::trust as configure;
const CONFIRM: &str = "after you confirm the system-wide trust prompt on an interactive terminal; never with --no-interactive or without a TTY (the command then prints these steps instead)";
const MISSING: &str = "linux_trust_tool_missing";

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum Family {
    Debian,
    Fedora,
    Suse,
    Arch,
}
impl Family {
    fn parse(source: &str) -> Option<Self> {
        let mut id = String::new();
        let mut like = String::new();
        for line in source.lines() {
            if let Some((key, value)) = line.trim().split_once('=') {
                let v = value.trim_matches(['"', '\'']).to_ascii_lowercase();
                match key {
                    "ID" => id = v,
                    "ID_LIKE" => like = v,
                    _ => (),
                }
            }
        }
        std::iter::once(id.as_str())
            .chain(like.split_whitespace())
            .find_map(|key| match key {
                "debian" | "ubuntu" => Some(Self::Debian),
                "fedora" | "rhel" | "rocky" | "centos" | "almalinux" => Some(Self::Fedora),
                "suse" | "sles" => Some(Self::Suse),
                v if v.starts_with("opensuse") => Some(Self::Suse),
                "arch" | "archlinux" => Some(Self::Arch),
                _ => None,
            })
    }
    fn name(self) -> &'static str {
        match self {
            Self::Debian => "debian",
            Self::Fedora => "fedora",
            Self::Suse => "suse",
            Self::Arch => "arch",
        }
    }
    fn anchor(self) -> &'static str {
        match self {
            Self::Debian => "/usr/local/share/ca-certificates/hack-caddy-local-ca.crt",
            Self::Fedora => "/etc/pki/ca-trust/source/anchors/hack-caddy-local-ca.crt",
            Self::Suse => "/etc/pki/trust/anchors/hack-caddy-local-ca.crt",
            Self::Arch => "/var/lib/hack/trust/caddy-local-ca.crt",
        }
    }
    fn bundle(self) -> &'static str {
        match self {
            Self::Debian | Self::Arch => "/etc/ssl/certs/ca-certificates.crt",
            Self::Fedora => "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
            Self::Suse => "/var/lib/ca-certificates/ca-bundle.pem",
        }
    }
    fn commands(self, root: &Root) -> Option<[Operation; 2]> {
        let family = self.name();
        let mut install = Operation::install(self.anchor(), root.pem.clone());
        install.description = format!(
            "Install the CA (SHA-256 {}) into the {family} trust anchors; root accepts only these exact bytes",
            root.fingerprint
        );
        if self == Self::Arch {
            install.argv[2].push_str(r#"; "$5" anchor --store "$dest""#);
            install
                .argv
                .push(authority::system("trust")?.to_str()?.to_owned());
        }
        let mut refresh = match self {
            Self::Debian | Self::Suse => {
                Operation::command(&[authority::system("update-ca-certificates")?.to_str()?])
            }
            Self::Arch | Self::Fedora => {
                Operation::command(&[authority::system("update-ca-trust")?.to_str()?, "extract"])
            }
        };
        refresh.description = format!("Rebuild the {family} system trust bundle");
        Some([install, refresh])
    }
}

fn read(path: &str) -> Option<String> {
    let path = Path::new(path).canonicalize().ok()?;
    String::from_utf8(settings::read_regular(&path, 16 * 1024 * 1024).ok()?).ok()
}

enum System {
    Trusted(Family, String),
    Manual {
        family: Option<Family>,
        sudo: Option<String>,
    },
    Ready {
        family: Family,
        sudo: String,
        steps: [Operation; 2],
    },
}
impl System {
    fn inspect(root: &Root) -> Self {
        let family = read("/etc/os-release").and_then(|s| Family::parse(&s));
        if let Some(f) = family
            && let Some(bundle) = read(f.bundle())
            && root.in_bundle(&bundle)
        {
            return Self::Trusted(f, bundle);
        }
        let sudo = super::sudo().and_then(|p| p.to_str().map(str::to_owned));
        if let (Some(f), Some(prefix)) = (family, &sudo)
            && let Some(steps) = f.commands(root)
        {
            return Self::Ready {
                family: f,
                sudo: prefix.to_owned(),
                steps,
            };
        }
        Self::Manual { family, sudo }
    }
    fn manual_code(family: Option<Family>, sudo: Option<&str>) -> &'static str {
        if family.is_none() && sudo.is_some() {
            "linux_trust_distro_unknown"
        } else {
            MISSING
        }
    }
    fn describe(&self, plan: &mut Plan) {
        match self {
            Self::Trusted(family, _) => plan.user(
                "system-trust",
                &format!(
                    "The system trust store ({}) already trusts this CA; no root step",
                    family.name()
                ),
                "always",
            ),
            Self::Manual { family, sudo } => {
                let code = Self::manual_code(*family, sudo.as_deref());
                plan.user(
                    "system-trust",
                    &format!("System trust is manual ({code}); no root step runs"),
                    "always",
                );
            }
            Self::Ready { sudo, steps, .. } => {
                for (step, id) in steps
                    .iter()
                    .zip(["system-trust-install", "system-trust-refresh"])
                {
                    plan.steps.push(step.planned(
                        sudo,
                        id,
                        CONFIRM,
                        "the verified Caddy Local CA (PEM)",
                    ));
                }
            }
        }
    }
}

pub(in crate::compose::global::admin) fn plan(plan: &mut Plan, signal: &AtomicUsize) -> Option<()> {
    let home = settings::absolute(&settings::home()?)?;
    let path = home.join("caddy/pki/caddy-local-authority.crt");
    let mut root = match Root::runtime(signal) {
        Ok(root) => root,
        Err(reason) => {
            plan.block(
                "system trust",
                &format!("{reason}: the CA to trust is read from the running Caddy"),
                "hack global up",
            );
            return Some(());
        }
    };
    let existing = if inputs::absent(&path) {
        None
    } else {
        match settings::read_regular(&path, 65536)
            .and_then(|buf| String::from_utf8(buf).map_err(|_| io::ErrorKind::InvalidData.into()))
        {
            Ok(text) => Some(text),
            Err(_) => {
                plan.block("system trust","Exported Caddy CA could not be read for identity comparison: the CA to trust is read from the running Caddy","hack global up");
                return Some(());
            }
        }
    };
    if let Some(export) = existing.filter(|s| root.current(s)) {
        root.pem = export;
    } else {
        if path.symlink_metadata().is_ok_and(|m| !m.is_file()) {
            plan.refuse(&format!("{} is not current and is not a regular file; the export refresh refuses to replace it, so no trust store would be changed",path.display()));
            return Some(());
        }
        plan.user(
            "refresh-ca-export",
            &format!("Rewrite {} from the running Caddy's CA", path.display()),
            "always (the export is not current)",
        );
    }
    if !root.validate() {
        plan.refuse(
            "Current Caddy Local CA is not a self-signed root; no trust store would be changed",
        );
        return Some(());
    }
    System::inspect(&root).describe(plan);
    plan.user(
        "nss-trust",
        "Add or update Hack's CA in each browser NSS database you own (certutil, as you)",
        "when the system step did not fail",
    );
    plan.user(
        "host-tls-env",
        "Write Hack's host trust bundle and env script for CLI tools",
        "when the system and NSS steps succeeded",
    );
    Some(())
}

#[cfg(test)]
mod tests {
    use super::Family;
    #[test]
    fn distro_prefers_id_over_id_like_and_handles_family_aliases() {
        for (text, value) in [
            ("ID=ubuntu", Some(Family::Debian)),
            ("ID=opensuse-leap\nID_LIKE=debian", Some(Family::Suse)),
            ("ID=test\nID_LIKE=\"rhel fedora\"", Some(Family::Fedora)),
            ("ID=archlinux", Some(Family::Arch)),
            ("ID=something", None),
        ] {
            assert_eq!(Family::parse(text), value);
        }
    }
}
