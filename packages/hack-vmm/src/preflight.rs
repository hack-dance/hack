//! Read-only host checks and dynamic library discovery for live VMM launches.

use crate::VmmError;
use std::path::{Path, PathBuf};

/// Resolve an explicit library, `HACK_LIBKRUN_PATH`, loader search directories,
/// then conventional installation directories. Explicit selections are never
/// replaced with another library, even when they do not exist.
/// Discovery does not interpret the system ld.so cache or custom ld.so.conf files;
/// use an explicit path or loader directory for nonstandard installations.
pub fn discover_libkrun(explicit: Option<PathBuf>) -> Option<PathBuf> {
    if explicit.is_some() {
        return explicit;
    }
    if let Some(path) = std::env::var_os("HACK_LIBKRUN_PATH").filter(|value| !value.is_empty()) {
        return Some(path.into());
    }
    let variable = if cfg!(target_os = "macos") {
        "DYLD_LIBRARY_PATH"
    } else {
        "LD_LIBRARY_PATH"
    };
    let mut directories: Vec<PathBuf> = std::env::var_os(variable)
        .map(|value| {
            std::env::split_paths(&value)
                .filter(|path| path.is_absolute())
                .collect()
        })
        .unwrap_or_default();
    directories.extend(
        [
            "/usr/local/lib",
            "/usr/local/lib64",
            "/usr/lib",
            "/usr/lib64",
            "/usr/lib/x86_64-linux-gnu",
            "/usr/lib/aarch64-linux-gnu",
            "/opt/homebrew/lib",
        ]
        .into_iter()
        .map(PathBuf::from),
    );
    find_library(&directories)
}

fn find_library(directories: &[PathBuf]) -> Option<PathBuf> {
    let names = if cfg!(target_os = "macos") {
        ["libkrun.dylib", "libkrun.2.dylib", "libkrun.1.dylib"]
    } else {
        ["libkrun.so", "libkrun.so.2", "libkrun.so.1"]
    };
    directories
        .iter()
        .flat_map(|directory| names.map(|name| directory.join(name)))
        .find(|path| path.is_file())
}

/// Open KVM read/write and verify its stable API before invoking libkrun.
/// This does not change device permissions or create a VM.
#[cfg(target_os = "linux")]
pub fn check_kvm(path: &Path) -> Result<(), VmmError> {
    use std::os::fd::AsRawFd;
    let device = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|source| VmmError::Io {
            context: "opening /dev/kvm read/write (KVM access is required)",
            source,
        })?;
    const KVM_GET_API_VERSION: libc::Ioctl = 0xae00;
    // SAFETY: `KVM_GET_API_VERSION` (0xae00) ignores its third argument in the
    // kernel, while Linux libc variadic `ioctl` wrappers (including musl) may
    // still read it via `va_arg`. Passing an explicit typed null pointer
    // satisfies the variadic ABI, and `device` remains alive across the call.
    let version = unsafe {
        libc::ioctl(
            device.as_raw_fd(),
            KVM_GET_API_VERSION,
            std::ptr::null_mut::<libc::c_void>(),
        )
    };
    let ioctl_err = if version < 0 {
        Some(std::io::Error::last_os_error())
    } else {
        None
    };
    drop(device);
    if let Some(source) = ioctl_err {
        return Err(VmmError::Io {
            context: "querying KVM API version",
            source,
        });
    }
    if version != 12 {
        return Err(VmmError::invalid_input(
            "kvm",
            format!("expected KVM API 12 at {}; got {version}", path.display()),
        ));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub fn check_kvm(_path: &Path) -> Result<(), VmmError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_library_is_not_silently_replaced() {
        let path = PathBuf::from("/nonexistent/selected/libkrun.so");
        assert_eq!(discover_libkrun(Some(path.clone())), Some(path));
    }

    #[test]
    fn discovery_requires_a_library_file() {
        assert_eq!(
            find_library(&[PathBuf::from("/nonexistent/hack-vmm")]),
            None
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn missing_and_non_kvm_devices_are_rejected() {
        assert!(check_kvm(Path::new("/nonexistent/hack-vmm-kvm")).is_err());
        assert!(check_kvm(Path::new("/dev/null")).is_err());
    }
}
