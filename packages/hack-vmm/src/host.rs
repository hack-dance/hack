//! Which hosts can run a direct project VM, and which guest each one runs.
//!
//! libkrun virtualizes the host CPU and never emulates another one. The guest
//! architecture therefore follows from the host, and a bundle built for a
//! different CPU must be refused before a VM starts. A supported family is not
//! yet a usable host: Linux must also grant access to KVM.

use crate::VmmError;
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

/// The KVM device used by libkrun on every Linux host.
pub const KVM_DEVICE: &str = "/dev/kvm";

/// `e_machine` values from the ELF specification.
const EM_X86_64: u16 = 62;
const EM_AARCH64: u16 = 183;

/// A guest CPU that some supported host can virtualize.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GuestArch {
    #[serde(rename = "aarch64")]
    Aarch64,
    #[serde(rename = "x86_64")]
    X86_64,
}

impl GuestArch {
    /// The name the guest agent reports in `Facts.arch`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Aarch64 => "aarch64",
            Self::X86_64 => "x86_64",
        }
    }

    /// The OCI platform for images that run in this guest.
    pub const fn platform(self) -> &'static str {
        match self {
            Self::Aarch64 => "linux/arm64",
            Self::X86_64 => "linux/amd64",
        }
    }

    const fn elf_machine(self) -> u16 {
        match self {
            Self::Aarch64 => EM_AARCH64,
            Self::X86_64 => EM_X86_64,
        }
    }
}

/// The host kernel interface that runs the guest's CPUs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Hypervisor {
    Hvf,
    Kvm,
}

/// Why no guest can run on this host family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsupported {
    /// libkrun's macOS backend covers Apple Silicon only.
    IntelMac,
    Other,
}

impl Unsupported {
    pub const fn reason(self) -> &'static str {
        match self {
            Self::IntelMac => "libkrun has no Hypervisor.framework backend for Intel Macs",
            Self::Other => "libkrun does not run on this operating system and CPU",
        }
    }
}

/// The guest and hypervisor selected by a supported host family.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectHost {
    pub guest: GuestArch,
    pub hypervisor: Hypervisor,
}

impl DirectHost {
    /// Select by Rust's `target_os` and `target_arch` names. Every pair that is
    /// not listed is refused.
    pub fn for_target(os: &str, arch: &str) -> Result<Self, Unsupported> {
        let (guest, hypervisor) = match (os, arch) {
            ("macos", "aarch64") => (GuestArch::Aarch64, Hypervisor::Hvf),
            ("linux", "x86_64") => (GuestArch::X86_64, Hypervisor::Kvm),
            ("linux", "aarch64") => (GuestArch::Aarch64, Hypervisor::Kvm),
            ("macos", "x86_64") => return Err(Unsupported::IntelMac),
            _ => return Err(Unsupported::Other),
        };
        Ok(Self { guest, hypervisor })
    }

    /// The family this binary was built for. Hardware access is not checked.
    pub fn current() -> Result<Self, Unsupported> {
        Self::for_target(std::env::consts::OS, std::env::consts::ARCH)
    }

    /// Check hardware access without changing permissions or creating a VM.
    pub fn check_access(self) -> Result<(), VmmError> {
        match self.hypervisor {
            Hypervisor::Hvf => Ok(()),
            Hypervisor::Kvm => crate::preflight::check_kvm(Path::new(KVM_DEVICE)),
        }
    }
}

/// Select the guest and confirm that this host can start it now.
pub fn require_direct_host() -> Result<DirectHost, VmmError> {
    let host = DirectHost::current()
        .map_err(|unsupported| VmmError::invalid_input("host", unsupported.reason()))?;
    host.check_access()?;
    Ok(host)
}

/// Refuse a guest binary built for another CPU. Without this check the guest
/// kernel cannot execute `/init`, and the caller only sees a boot timeout.
pub fn verify_guest_binary(path: &Path, guest: GuestArch) -> Result<(), VmmError> {
    // e_ident is 16 bytes, then e_type and e_machine are two bytes each.
    let mut header = [0u8; 20];
    File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .map_err(|source| VmmError::Io {
            context: "reading the guest agent's ELF header",
            source,
        })?;
    // ELFCLASS64 and ELFDATA2LSB. Both supported guests use this layout.
    if header[..4] != *b"\x7fELF" || header[4] != 2 || header[5] != 1 {
        return Err(VmmError::invalid_input(
            "agent",
            "the guest agent is not a 64-bit little-endian ELF binary",
        ));
    }
    let machine = u16::from_le_bytes([header[18], header[19]]);
    if machine != guest.elf_machine() {
        return Err(VmmError::invalid_input(
            "agent",
            format!(
                "the guest agent is built for ELF machine {machine}, but this host runs {} guests",
                guest.name()
            ),
        ));
    }
    Ok(())
}

/// Confirm the architecture that the booted agent reported.
pub fn verify_guest_arch(reported: &str, guest: GuestArch) -> Result<(), VmmError> {
    if reported != guest.name() {
        return Err(VmmError::supervisor(
            "guest_architecture",
            format!(
                "the guest reported architecture {reported:?}; expected {}",
                guest.name()
            ),
        ));
    }
    Ok(())
}

/// Machine-readable result of `hack-vmm host-check`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostReport {
    pub os: String,
    pub arch: String,
    /// The image platform to select, absent on an unsupported family.
    pub guest_platform: Option<String>,
    pub hypervisor: Option<Hypervisor>,
    pub ready: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<PathBuf>,
}

impl HostReport {
    /// Observe the current host. An unusable host is a report, not an error.
    pub fn observe() -> Self {
        let selected = DirectHost::current();
        let failure = match selected {
            Ok(host) => host.check_access().err().map(|error| error.to_string()),
            Err(unsupported) => Some(unsupported.reason().to_owned()),
        };
        let host = selected.ok();
        Self {
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            guest_platform: host.map(|h| h.guest.platform().to_owned()),
            hypervisor: host.map(|h| h.hypervisor),
            ready: failure.is_none(),
            reason: failure,
            device: host
                .filter(|h| h.hypervisor == Hypervisor::Kvm)
                .map(|_| KVM_DEVICE.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_guest_always_matches_the_host_cpu() {
        for (os, arch, guest, hypervisor, platform) in [
            (
                "macos",
                "aarch64",
                GuestArch::Aarch64,
                Hypervisor::Hvf,
                "linux/arm64",
            ),
            (
                "linux",
                "aarch64",
                GuestArch::Aarch64,
                Hypervisor::Kvm,
                "linux/arm64",
            ),
            (
                "linux",
                "x86_64",
                GuestArch::X86_64,
                Hypervisor::Kvm,
                "linux/amd64",
            ),
        ] {
            let host = DirectHost::for_target(os, arch).unwrap();
            assert_eq!(host, DirectHost { guest, hypervisor });
            assert_eq!(host.guest.name(), arch);
            assert_eq!(host.guest.platform(), platform);
        }
    }

    #[test]
    fn unlisted_hosts_are_refused() {
        assert_eq!(
            DirectHost::for_target("macos", "x86_64"),
            Err(Unsupported::IntelMac)
        );
        for (os, arch) in [
            ("linux", "riscv64"),
            ("linux", "x86"),
            ("linux", "arm"),
            ("linux", ""),
            ("windows", "x86_64"),
            ("freebsd", "x86_64"),
            ("", "aarch64"),
        ] {
            assert_eq!(
                DirectHost::for_target(os, arch),
                Err(Unsupported::Other),
                "{os} {arch}"
            );
        }
    }

    #[test]
    fn a_guest_binary_must_match_the_selected_cpu() {
        let dir = std::env::temp_dir().join(format!("hack-vmm-elf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("agent");
        let mut header = [0u8; 64];
        header[..6].copy_from_slice(b"\x7fELF\x02\x01");
        for (machine, accepted) in [
            (EM_X86_64, Some(GuestArch::X86_64)),
            (EM_AARCH64, Some(GuestArch::Aarch64)),
            (3, None),
        ] {
            header[18..20].copy_from_slice(&machine.to_le_bytes());
            std::fs::write(&path, header).unwrap();
            for guest in [GuestArch::X86_64, GuestArch::Aarch64] {
                assert_eq!(
                    verify_guest_binary(&path, guest).is_ok(),
                    accepted == Some(guest),
                    "machine {machine} on {}",
                    guest.name()
                );
            }
        }
        header[18..20].copy_from_slice(&EM_X86_64.to_le_bytes());
        for (index, value) in [(0, 0), (4, 1), (5, 2)] {
            let mut invalid = header;
            invalid[index] = value;
            std::fs::write(&path, invalid).unwrap();
            assert!(verify_guest_binary(&path, GuestArch::X86_64).is_err());
        }
        std::fs::write(&path, &header[..19]).unwrap();
        assert!(verify_guest_binary(&path, GuestArch::X86_64).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_booted_guest_must_report_the_selected_cpu() {
        assert!(verify_guest_arch("x86_64", GuestArch::X86_64).is_ok());
        for reported in ["aarch64", "amd64", "X86_64", ""] {
            assert!(verify_guest_arch(reported, GuestArch::X86_64).is_err());
        }
    }

    #[test]
    fn a_report_is_ready_only_with_a_selected_guest() {
        let report = HostReport::observe();
        assert_eq!(report.ready, report.reason.is_none());
        assert_eq!(report.guest_platform.is_some(), report.hypervisor.is_some());
        assert!(!report.ready || report.guest_platform.is_some());
        assert_eq!(report.ready, require_direct_host().is_ok());
    }
}
