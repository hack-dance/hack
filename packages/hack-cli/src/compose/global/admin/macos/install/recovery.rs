//! The preview describes the possible recovery offer. It never asks for
//! privileges, creates a temporary file or invokes a validation command.
use super::*;
use std::os::unix::fs::MetadataExt;

const RULE: &str = "/etc/sudoers.d/dance.hack-dns-recovery";
const NO_USER: &str =
    "Recovery authorization cannot run without Homebrew and a readable current username";
const INSECURE: &str = "Recovery authorization refuses insecure helper parent directories";

pub(super) enum Recovery {
    Configured,
    Unknown,
    Skip(&'static str),
    Offer,
}

pub(super) fn observe(brew: Option<&str>, signal: &AtomicUsize) -> Recovery {
    if Path::new(RULE).exists() {
        return Recovery::Configured;
    }
    if brew.is_none() {
        return Recovery::Skip(NO_USER);
    }
    match inspect("id", &["-un"], signal) {
        None | Some((124 | 127, _)) => return Recovery::Unknown,
        Some((0, user)) if !user.trim_ascii().is_empty() => (),
        _ => return Recovery::Skip(NO_USER),
    }
    for path in ["/usr/local", "/usr/local/libexec"] {
        match std::fs::symlink_metadata(path) {
            Ok(m) if m.is_dir() && m.uid() == 0 && m.gid() == 0 && m.mode() & 0o022 == 0 => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound && path == "/usr/local/libexec" => (),
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Recovery::Unknown,
            _ => return Recovery::Skip(INSECURE),
        }
    }
    Recovery::Offer
}

impl Recovery {
    pub(super) fn append(self, plan: &mut Plan) -> Option<()> {
        match self {
            Self::Configured => plan.user(
                "recovery-configured",
                "Recovery sudoers rule already exists; no authorization offer",
                "after host trust",
            ),
            Self::Unknown => plan.block(
                "recovery authorization",
                "Helper parent ownership could not be read within the probe deadline",
                "Readable helper parent ownership, then plan again",
            ),
            Self::Skip(reason) => plan.user(
                "recovery-unavailable",
                reason,
                "after host trust; recovery authorization is skipped",
            ),
            Self::Offer => {
                let tmp = settings::absolute(&settings::home()?)?.join("tmp");
                let visudo =
                    Program::on_path("visudo").unwrap_or_else(|| PathBuf::from("/usr/sbin/visudo"));
                describe(plan, &tmp, visudo.to_str()?)?;
            }
        }
        Some(())
    }
}

fn describe(plan: &mut Plan, tmp: &Path, visudo: &str) -> Option<()> {
    plan.user("recovery-files","Render the recovery helper and sudoers files and validate sudoers with visudo as the current user","after confirming recovery authorization on an interactive terminal");
    let mut step = |id: &str, args: &[&str]| {
        let argv = std::iter::once("sudo")
            .chain(args.iter().copied())
            .map(str::to_owned)
            .collect();
        plan.steps.push(root(&format!("recovery-{id}"),&format!("Recovery authorization: {id}"),argv,
        "after confirming recovery authorization, successful user visudo validation and root-controlled parent checks; later steps require prior success and the installed helper ownership check; sudo -k failure only warns"));
    };
    for (id, dir, mode, filename, dest) in [
        (
            "helper",
            "/usr/local/libexec",
            "0755",
            "hack-dns-recovery",
            HELPER,
        ),
        (
            "sudoers",
            "/etc/sudoers.d",
            "0440",
            "dance.hack-dns-recovery.sudoers",
            RULE,
        ),
    ] {
        step(
            &format!("{id}Directory"),
            &[
                "install", "-d", "-o", "root", "-g", "wheel", "-m", "0755", dir,
            ],
        );
        step(
            id,
            &[
                "install",
                "-o",
                "root",
                "-g",
                "wheel",
                "-m",
                mode,
                tmp.join(filename).to_str()?,
                dest,
            ],
        );
    }
    step("validate", &[visudo, "-cf", RULE]);
    step("invalidate", &["-k"]);
    step("check", &["-n", HELPER, "check"]);
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recovery_is_an_ordered_description_with_literal_paths() {
        let mut plan = Plan::new("install");
        describe(&mut plan, Path::new("/preview only"), "/visudo").unwrap();
        assert_eq!(plan.steps.len(), 8);
        assert_eq!(plan.steps[2]["argv"][8], "/preview only/hack-dns-recovery");
        assert_eq!(plan.steps[4]["argv"][7], "0440");
        assert_eq!(
            plan.steps[5]["argv"],
            json!(["sudo", "/visudo", "-cf", RULE])
        );
        assert_eq!(
            plan.steps[7]["argv"],
            json!(["sudo", "-n", HELPER, "check"])
        );
    }
}
