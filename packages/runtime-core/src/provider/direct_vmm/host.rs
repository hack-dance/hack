//! Host admission for a direct project VM. It is separate from the shared
//! pool, which still requires Apple Silicon. Selecting a guest platform does
//! not grant access to a hypervisor, and `hack-vmm` must agree with both.

use super::DirectVmmRuntime;
use crate::{CandidateError, provider::image_platform::ImagePlatform, provider::process};
use serde::Deserialize;
use std::time::Duration;

const CHECK_TIMEOUT: Duration = Duration::from_secs(10);

fn unsupported() -> CandidateError {
    CandidateError::new(
        "unsupported_host",
        "Direct VM projects need Apple Silicon macOS, or Linux on x86_64 or arm64 with KVM.",
    )
}

/// The only image platform that this host's guest can run. libkrun never
/// emulates another CPU, so there is no fallback platform.
fn platform_for(os: &str, arch: &str) -> Option<ImagePlatform> {
    match (os, arch) {
        ("macos" | "linux", "aarch64") => Some(ImagePlatform::LinuxArm64),
        ("linux", "x86_64") => Some(ImagePlatform::LinuxAmd64),
        _ => None,
    }
}

pub fn guest_platform() -> Result<ImagePlatform, CandidateError> {
    platform_for(std::env::consts::OS, std::env::consts::ARCH).ok_or_else(unsupported)
}

/// arm64 v8 is the baseline of every arm64 guest. Apple Silicon keeps its
/// original literal match, where the pool runs such a project.
pub fn direct_platform(declared: &str) -> bool {
    guest_platform().is_ok_and(|guest| {
        declared == guest.name() || (cfg!(target_os = "linux") && guest.matches_name(declared))
    })
}

/// Features that still depend on one host or guest. A refused feature makes a
/// new project ineligible before enrollment, so no VM or disk is created.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::provider) struct Features {
    /// The pinned BuildKit archive and Dockerfile scan are arm64 only.
    pub builds: bool,
    /// Guest users own shared files through a macOS VirtioFS attribute.
    pub shares: bool,
    /// The shared HTTPS owner identifies its processes through macOS.
    pub https: bool,
    /// Authored host processes need the macOS identity checks.
    pub authored: bool,
}

/// The features that this host's guest has been shown to run. A host without a
/// guest admits no project at all, not even one that needs no listed feature.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::provider) struct Limits(Option<Features>);

impl Limits {
    /// Tests of the shared planner run on every host.
    #[cfg(test)]
    pub const ALL: Self = Self::every(true);

    const fn every(allowed: bool) -> Self {
        Self(Some(Features {
            builds: allowed,
            shares: allowed,
            https: allowed,
            authored: allowed,
        }))
    }

    fn for_target(os: &str, arch: &str) -> Self {
        if platform_for(os, arch).is_none() {
            return Self(None);
        }
        Self::every((os, arch) == ("macos", "aarch64"))
    }

    pub fn current() -> Self {
        Self::for_target(std::env::consts::OS, std::env::consts::ARCH)
    }

    pub fn builds(self) -> bool {
        self.0.is_some_and(|allowed| allowed.builds)
    }

    pub fn admits(self, needs: Features) -> bool {
        let Self(Some(allowed)) = self else {
            return false;
        };
        (allowed.builds || !needs.builds)
            && (allowed.shares || !needs.shares)
            && (allowed.https || !needs.https)
            && (allowed.authored || !needs.authored)
    }
}

#[derive(Deserialize)]
struct Report {
    guest_platform: Option<String>,
    ready: bool,
}

fn accept(report: &Report, expected: ImagePlatform) -> Result<(), CandidateError> {
    if report.guest_platform.as_deref() != Some(expected.name()) {
        return Err(CandidateError::new(
            "direct_host_mismatch",
            "The bundled hack-vmm was built for another CPU. Install the bundle that matches this host.",
        ));
    }
    if !report.ready {
        return Err(CandidateError::new(
            "direct_host_unavailable",
            "This host cannot start a Direct VM. On Linux, /dev/kvm must be readable and writable by this user. No VM was started.",
        ));
    }
    Ok(())
}

impl DirectVmmRuntime {
    /// Confirm that the paired VMM selects the same guest and can start it.
    /// Only a new boot needs this. Status, shutdown and image pulls must still
    /// work after this user loses access to the hypervisor.
    pub fn check_host(&self) -> Result<ImagePlatform, CandidateError> {
        let expected = guest_platform()?;
        let mut command = process::clean_command(self.vmm().binary());
        let output = process::capture(command.args(["host-check", "--json"]), CHECK_TIMEOUT)?;
        // An unusable host exits nonzero and still explains itself on stdout.
        let report: Report = serde_json::from_slice(&output.stdout).map_err(|_| {
            CandidateError::new(
                "direct_vmm_protocol",
                "The bundled hack-vmm did not report its host support.",
            )
        })?;
        accept(&report, expected)?;
        if !output.status.success() {
            return Err(CandidateError::new(
                "direct_vmm_protocol",
                "The bundled hack-vmm returned an inconsistent host report.",
            ));
        }
        Ok(expected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{direct_vmm::ImageStoreCli, vm_backend::HackVmmBackend};
    use std::{fs, os::unix::fs::PermissionsExt};

    #[test]
    fn selection_agrees_with_the_vmm_for_every_host() {
        use hack_vmm::host::DirectHost;
        for os in ["macos", "linux", "windows", "freebsd"] {
            for arch in ["aarch64", "x86_64", "riscv64", "arm"] {
                assert_eq!(
                    platform_for(os, arch).map(ImagePlatform::name),
                    DirectHost::for_target(os, arch)
                        .ok()
                        .map(|host| host.guest.platform()),
                    "{os} {arch}"
                );
            }
        }
    }

    #[test]
    fn unproven_features_are_refused_outside_apple_silicon() {
        let needs = |index: usize| Features {
            builds: index == 0,
            shares: index == 1,
            https: index == 2,
            authored: index == 3,
        };
        let mac = Limits::for_target("macos", "aarch64");
        assert_eq!(mac, Limits::ALL);
        assert!((0..4).all(|index| mac.admits(needs(index))));
        for (os, arch) in [("macos", "x86_64"), ("linux", "riscv64")] {
            assert!(!Limits::for_target(os, arch).admits(Features::default()));
        }
        for (os, arch) in [("linux", "x86_64"), ("linux", "aarch64")] {
            let limits = Limits::for_target(os, arch);
            assert!(limits.admits(Features::default()));
            for index in 0..4 {
                assert!(!limits.admits(needs(index)), "{os} {arch} {index}");
            }
        }
    }

    #[test]
    fn a_new_boot_requires_a_ready_report_for_the_same_guest() {
        let Ok(expected) = guest_platform() else {
            return;
        };
        let other = match expected {
            ImagePlatform::LinuxArm64 => ImagePlatform::LinuxAmd64,
            ImagePlatform::LinuxAmd64 => ImagePlatform::LinuxArm64,
        };
        let root =
            crate::private_test_root(&std::env::temp_dir().canonicalize().unwrap(), "direct-host");
        let binary = root.join("hack-vmm");
        let check = |platform: &str, ready: bool, code: u8| {
            fs::write(
                &binary,
                format!(
                    "#!/bin/sh\n[ \"$*\" = 'host-check --json' ] || exit 9\nprintf '%s' '{{\"guest_platform\":{platform},\"ready\":{ready}}}'\nexit {code}\n"
                ),
            )
            .unwrap();
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
            DirectVmmRuntime::from_parts(
                HackVmmBackend::from_paths(binary.clone(), None).unwrap(),
                ImageStoreCli::from_binary(root.join("unused")),
            )
            .check_host()
            .map_err(|error| error.code)
        };
        let own = format!("\"{}\"", expected.name());
        assert_eq!(check(&own, true, 0), Ok(expected));
        assert_eq!(check(&own, false, 3), Err("direct_host_unavailable"));
        assert_eq!(check(&own, true, 3), Err("direct_vmm_protocol"));
        assert_eq!(
            check(&format!("\"{}\"", other.name()), true, 0),
            Err("direct_host_mismatch")
        );
        assert_eq!(check("null", false, 3), Err("direct_host_mismatch"));
        assert_eq!(check("invalid", true, 0), Err("direct_vmm_protocol"));
        fs::remove_dir_all(root).unwrap();
    }
}
