//! Safe `libkrun` C ABI trait, dynamic loader (`dlopen`/`dlsym`/`dlclose`), and
//! deterministic mock implementation for host tests.
//!
//! # Safety invariants
//!
//! - Every string passed across the C ABI is validated NUL-free via [`CString`]
//!   before invoking any `krun_*` symbol.
//! - Pointer arrays (`argv`, `envp`, `port_map`, `rlimits`) are backed by owned
//!   [`CString`] buffers that outlive the FFI call and are terminated with a
//!   trailing `NULL` pointer.
//! - The `dlopen` handle is owned by an internal RAII `DlHandle` guard so it is
//!   always released with `dlclose` on drop, including when symbol validation fails.
//! - Resolved function pointers are stored inside [`DlopenKrunApi`] alongside
//!   the owning `DlHandle`, so they remain valid for the entire lifetime of
//!   the loader instance.

use crate::VmmError;
use libc::{c_char, c_void};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{CStr, CString},
    os::fd::{AsRawFd, BorrowedFd, OwnedFd},
    path::{Path, PathBuf},
    ptr::{self, NonNull},
    sync::Mutex,
};

/// Kernel binary format values matching `KRUN_KERNEL_FORMAT_*` in `libkrun.h`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u32)]
pub enum KernelFormat {
    /// Raw kernel image (`KRUN_KERNEL_FORMAT_RAW = 0`, standard for arm64 `Image`).
    Raw = 0,
    /// ELF kernel image (`KRUN_KERNEL_FORMAT_ELF = 1`).
    Elf = 1,
    /// Gzip-compressed PE image (`KRUN_KERNEL_FORMAT_PE_GZ = 2`).
    PeGz = 2,
    /// Bzip2-compressed Image (`KRUN_KERNEL_FORMAT_IMAGE_BZ2 = 3`).
    ImageBz2 = 3,
    /// Gzip-compressed Image (`KRUN_KERNEL_FORMAT_IMAGE_GZ = 4`).
    ImageGz = 4,
}

impl KernelFormat {
    /// Return the raw `uint32_t` constant expected by `krun_set_kernel`.
    pub const fn as_raw(self) -> u32 {
        self as u32
    }
}

/// Disk image format values matching `KRUN_DISK_FORMAT_*` in `libkrun.h`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u32)]
pub enum DiskFormat {
    /// Raw block image (`KRUN_DISK_FORMAT_RAW = 0`, used for EROFS / ext4 raw images).
    #[default]
    Raw = 0,
    /// QCOW2 copy-on-write disk image (`KRUN_DISK_FORMAT_QCOW2 = 1`).
    Qcow2 = 1,
    /// VMDK disk image (`KRUN_DISK_FORMAT_VMDK = 2`).
    Vmdk = 2,
}

impl DiskFormat {
    /// Return the raw `uint32_t` constant expected by `krun_add_disk2`.
    pub const fn as_raw(self) -> u32 {
        self as u32
    }
}

/// Flag bit for `krun_add_vsock`: enable TSI (Transparent Socket Impersonation)
/// hijacking for `AF_INET` TCP/UDP sockets so the guest has outbound networking.
pub const KRUN_TSI_HIJACK_INET: u32 = 1 << 0;

/// Flag bit for `krun_set_live_resize`: enable live vCPU hotplug growth (up to 16 vCPUs).
///
/// Exported by Hack's patched `smol-machines/libkrun` (`int32_t krun_set_live_resize(uint32_t ctx_id, uint32_t flags)`).
/// Supported on non-TEE macOS aarch64 and Linux x86_64.
pub const KRUN_LIVE_RESIZE_CPU: u32 = 1 << 0;

/// Flag bit for `krun_set_live_resize`: enable live guest RAM growth via `virtio-mem`.
///
/// Exported by Hack's patched `smol-machines/libkrun`. Supported on non-TEE
/// macOS and Linux (aarch64 and x86_64).
pub const KRUN_LIVE_RESIZE_MEMORY: u32 = 1 << 1;

/// Upper bound on guest RAM regions accepted from `krun_get_guest_ram` to keep
/// host allocations strictly bounded.
const MAX_GUEST_RAM_REGIONS: usize = 256;

/// Default `krun_set_live_resize` flag bitmask supported by the current target.
///
/// On macOS aarch64 and Linux x86_64, both CPU and memory growth are enabled
/// (`KRUN_LIVE_RESIZE_CPU | KRUN_LIVE_RESIZE_MEMORY`). On other targets (such
/// as Linux aarch64, where CPU growth returns `-ENOTSUP`), only memory growth
/// (`KRUN_LIVE_RESIZE_MEMORY`) is requested.
pub const fn default_live_resize_flags() -> u32 {
    #[cfg(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "linux", target_arch = "x86_64")
    ))]
    {
        KRUN_LIVE_RESIZE_CPU | KRUN_LIVE_RESIZE_MEMORY
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "linux", target_arch = "x86_64")
    )))]
    {
        KRUN_LIVE_RESIZE_MEMORY
    }
}

/// Core `libkrun` symbols required to configure and enter a Hack-managed microVM.
///
/// Every symbol here is exported by both upstream `libkrun` and Hack's patched
/// `smolvm` `libkrun.dylib`.
pub const REQUIRED_SYMBOLS: &[&str] = &[
    "krun_create_ctx",
    "krun_free_ctx",
    "krun_set_vm_config",
    "krun_add_disk",
    "krun_add_virtiofs",
    "krun_add_vsock_port2",
    "krun_set_exec",
    "krun_set_kernel",
    "krun_set_workdir",
    "krun_set_port_map",
    "krun_set_rlimits",
    "krun_start_enter",
    "krun_set_log_level",
];

/// Optional or variant-specific `libkrun` symbols probed during ABI inspection.
///
/// Note that `krun_set_root` and `krun_set_root_disk` are legacy/upstream
/// entrypoints omitted in Hack's block-root `libkrun.dylib` build, while
/// `krun_set_live_resize`, `krun_set_control_socket`, and `krun_get_guest_ram`
/// are extensions present in Hack's patched `libkrun.dylib`.
pub const OPTIONAL_SYMBOLS: &[&str] = &[
    "krun_set_root",
    "krun_set_root_disk",
    "krun_set_root_disk_remount",
    "krun_add_disk2",
    "krun_add_virtiofs2",
    "krun_add_virtiofs3",
    "krun_add_vsock",
    "krun_add_vsock_port",
    "krun_set_egress_policy",
    "krun_set_env",
    "krun_get_max_vcpus",
    "krun_get_shutdown_eventfd",
    "krun_set_live_resize",
    "krun_set_control_socket",
    "krun_get_guest_ram",
    "krun_disable_implicit_init",
    "krun_set_kernel_console",
    "krun_add_serial_console_default",
    "krun_add_virtio_console_default",
    "krun_set_snapshot",
    "krun_has_feature",
    "krun_get_last_error",
    "krun_init_log",
];

/// Presence status of a single `krun_*` symbol in a `libkrun` shared library.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbiSymbolStatus {
    /// Exact C symbol name (without platform leading underscore).
    pub name: String,
    /// Whether [`DlopenKrunApi::load`] requires this symbol to be present.
    pub required: bool,
    /// Whether `dlsym` resolved this symbol to a non-null address.
    pub present: bool,
}

/// Summary of `krun_*` ABI symbols discovered in a `libkrun` shared library.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbiInspection {
    /// Path to the inspected shared library.
    pub library_path: String,
    /// Number of required symbols found.
    pub required_present: usize,
    /// Total number of required symbols checked.
    pub required_total: usize,
    /// Number of optional symbols found.
    pub optional_present: usize,
    /// Total number of optional symbols checked.
    pub optional_total: usize,
    /// True when every required symbol is exported.
    pub all_required_present: bool,
    /// True when bare `dlopen("libkrunfw.5.dylib")` / `dlopen("libkrunfw.so.5")`
    /// (the exact lookup `libkrun` performs at VM boot) succeeds and exports
    /// `krunfw_get_kernel` without relying on `DYLD_LIBRARY_PATH`.
    #[serde(default)]
    pub krunfw_loadable: bool,
    /// Ordered per-symbol discovery table.
    pub symbols: Vec<AbiSymbolStatus>,
}

impl AbiInspection {
    /// Return whether a specific symbol name was discovered as present.
    pub fn has_symbol(&self, name: &str) -> bool {
        self.symbols
            .iter()
            .any(|entry| entry.name == name && entry.present)
    }

    /// Return all missing required symbol names.
    pub fn missing_required(&self) -> Vec<&str> {
        self.symbols
            .iter()
            .filter(|entry| entry.required && !entry.present)
            .map(|entry| entry.name.as_str())
            .collect()
    }
}

/// Safe Rust wrapper trait for the core `libkrun` C ABI.
pub trait KrunApi: Send + Sync {
    /// Allocate a new `libkrun` configuration context and return its `ctx_id`.
    fn krun_create_ctx(&self) -> Result<u32, VmmError>;

    /// Free an existing `libkrun` configuration context.
    fn krun_free_ctx(&self, ctx_id: u32) -> Result<(), VmmError>;

    /// Configure initial vCPU count and RAM size in MiB for `ctx_id`.
    fn krun_set_vm_config(&self, ctx_id: u32, num_vcpus: u8, ram_mib: u32) -> Result<(), VmmError>;

    /// Configure a host directory as the microVM root filesystem.
    fn krun_set_root(&self, ctx_id: u32, root_path: &str) -> Result<(), VmmError>;

    /// Configure a deprecated single root disk image path.
    fn krun_set_root_disk(&self, ctx_id: u32, disk_path: &str) -> Result<(), VmmError>;

    /// Attach a raw virtio-blk disk image with an explicit block ID.
    fn krun_add_disk(
        &self,
        ctx_id: u32,
        block_id: &str,
        disk_path: &str,
        read_only: bool,
    ) -> Result<(), VmmError>;

    /// Attach a virtio-fs host directory share under `tag`.
    fn krun_add_virtiofs(&self, ctx_id: u32, tag: &str, path: &str) -> Result<(), VmmError>;

    /// Bridge guest vsock `port` to host Unix socket `filepath`.
    fn krun_add_vsock_port2(
        &self,
        ctx_id: u32,
        port: u32,
        filepath: &str,
        listen: bool,
    ) -> Result<(), VmmError>;

    /// Configure the guest executable, `argv`, and `envp` launched inside the VM.
    fn krun_set_exec(
        &self,
        ctx_id: u32,
        exec_path: &str,
        argv: &[String],
        envp: &[String],
    ) -> Result<(), VmmError>;

    /// Configure an external kernel image, format, optional initramfs, and cmdline.
    fn krun_set_kernel(
        &self,
        ctx_id: u32,
        kernel_path: &str,
        kernel_format: KernelFormat,
        initramfs: Option<&str>,
        cmdline: Option<&str>,
    ) -> Result<(), VmmError>;

    /// Configure the guest working directory for the initial executable.
    fn krun_set_workdir(&self, ctx_id: u32, workdir_path: &str) -> Result<(), VmmError>;

    /// Configure host-to-guest TCP port forwarding pairs (`"host:guest"`).
    fn krun_set_port_map(&self, ctx_id: u32, port_map: &[String]) -> Result<(), VmmError>;

    /// Configure guest resource limits (`"RESOURCE=SOFT:HARD"`).
    fn krun_set_rlimits(&self, ctx_id: u32, rlimits: &[String]) -> Result<(), VmmError>;

    /// Start and enter the configured microVM.
    fn krun_start_enter(&self, ctx_id: u32) -> Result<(), VmmError>;

    /// Set the global `libkrun` logging verbosity level (`0..=5`).
    fn krun_set_log_level(&self, level: u32) -> Result<(), VmmError>;

    /// Return true when the loaded `libkrun` library exports `krun_set_control_socket`.
    fn supports_control_socket(&self) -> bool {
        false
    }

    /// Return true when the loaded `libkrun` library exports `krun_set_live_resize`.
    fn supports_live_resize(&self) -> bool {
        false
    }

    /// Return true when the loaded `libkrun` library exports `krun_get_guest_ram`.
    fn supports_guest_ram(&self) -> bool {
        false
    }

    /// Return true when the loaded `libkrun` library exports `krun_set_snapshot`.
    fn supports_snapshot(&self) -> bool {
        false
    }

    /// Configure a Unix stream control socket for a running microVM
    /// (`krun_set_control_socket`, supporting `PAUSE`/`RESUME`/`STATUS`).
    ///
    /// Returns [`VmmError::UnsupportedSymbol`] when the loaded library does not
    /// export `krun_set_control_socket`.
    fn set_control_socket(&self, _ctx_id: u32, _socket_path: &Path) -> Result<(), VmmError> {
        Err(VmmError::UnsupportedSymbol {
            symbol: "krun_set_control_socket",
        })
    }

    /// Enable or disable fresh-boot live CPU/RAM resize (`krun_set_live_resize`).
    ///
    /// Hack's patched `smol-machines/libkrun` exports:
    /// `int32_t krun_set_live_resize(uint32_t ctx_id, uint32_t flags);`
    /// where `flags = 0` disables resize and `flags = default_live_resize_flags()`
    /// enables target-supported CPU (`1 << 0`) and memory (`1 << 1`) live growth.
    ///
    /// Returns [`VmmError::UnsupportedSymbol`] when the loaded library does not
    /// export `krun_set_live_resize`.
    fn set_live_resize(&self, _ctx_id: u32, _enabled: bool) -> Result<(), VmmError> {
        Err(VmmError::UnsupportedSymbol {
            symbol: "krun_set_live_resize",
        })
    }

    /// Query the total published guest RAM size in MiB (`krun_get_guest_ram`).
    ///
    /// Hack's patched `smol-machines/libkrun` exports:
    /// `int32_t krun_get_guest_ram(uint32_t ctx_id, uint64_t *regions, uint32_t max_regions, uint64_t *count);`
    /// where each region is a `(gpa_start, host_va, len_bytes)` triple.
    ///
    /// Returns `Ok(None)` when `krun_get_guest_ram` reports `-ENOENT` (no guest
    /// RAM mapping has been published for `ctx_id` yet, e.g. before
    /// `krun_start_enter`), `Ok(Some(ram_mib))` once published, and
    /// [`VmmError::UnsupportedSymbol`] when the symbol is absent.
    fn get_guest_ram_mib(&self, _ctx_id: u32) -> Result<Option<u64>, VmmError> {
        Err(VmmError::UnsupportedSymbol {
            symbol: "krun_get_guest_ram",
        })
    }

    /// Return true when the loaded `libkrun` library exports `krun_set_root`.
    fn supports_set_root(&self) -> bool {
        false
    }

    /// Return true when the loaded `libkrun` library exports `krun_add_disk2`.
    fn supports_add_disk2(&self) -> bool {
        false
    }

    /// Return true when the loaded `libkrun` library exports `krun_set_root_disk_remount`.
    fn supports_root_disk_remount(&self) -> bool {
        false
    }

    /// Return true when the loaded `libkrun` library exports `krun_disable_implicit_init`.
    fn supports_disable_implicit_init(&self) -> bool {
        false
    }

    /// Return true when the loaded `libkrun` library exports `krun_set_kernel_console`.
    fn supports_kernel_console(&self) -> bool {
        false
    }

    /// Return true when the loaded `libkrun` library exports `krun_add_serial_console_default`.
    fn supports_serial_console_default(&self) -> bool {
        false
    }

    /// Return true when the loaded `libkrun` library exports `krun_add_virtio_console_default`.
    fn supports_virtio_console_default(&self) -> bool {
        false
    }

    /// Return true when the loaded `libkrun` library exports `krun_add_virtiofs3`.
    fn supports_add_virtiofs3(&self) -> bool {
        false
    }

    /// Attach a virtio-fs host directory share with explicit DAX window size
    /// (`shm_size`, pass `0` on arm64) and hypervisor-enforced `read_only`
    /// (`krun_add_virtiofs3`).
    ///
    /// Exact C ABI in `libkrun.h`:
    /// `int32_t krun_add_virtiofs3(uint32_t ctx_id, const char *c_tag, const char *c_path, uint64_t shm_size, bool read_only);`
    fn add_virtiofs3(
        &self,
        _ctx_id: u32,
        _tag: &str,
        _path: &str,
        _shm_size: u64,
        _read_only: bool,
    ) -> Result<(), VmmError> {
        Err(VmmError::UnsupportedSymbol {
            symbol: "krun_add_virtiofs3",
        })
    }

    /// Return true when the loaded `libkrun` library exports `krun_add_vsock`.
    fn supports_add_vsock(&self) -> bool {
        false
    }

    /// Attach a virtio-vsock device with optional TSI feature flags (`krun_add_vsock`).
    ///
    /// Required by newer `libkrun` builds before calling `krun_add_vsock_port2`.
    fn add_vsock(&self, _ctx_id: u32, _tsi_features: u32) -> Result<(), VmmError> {
        Err(VmmError::UnsupportedSymbol {
            symbol: "krun_add_vsock",
        })
    }

    /// Return true when the loaded `libkrun` library exports `krun_set_egress_policy`.
    fn supports_egress_policy(&self) -> bool {
        false
    }

    /// Configure TSI outbound egress filtering (`krun_set_egress_policy`).
    fn set_egress_policy(
        &self,
        _ctx_id: u32,
        _cidrs: Option<&[String]>,
        _egress_hosts: Option<&[String]>,
        _dns_resolvers: Option<&[String]>,
    ) -> Result<(), VmmError> {
        Err(VmmError::UnsupportedSymbol {
            symbol: "krun_set_egress_policy",
        })
    }

    /// Configure a snapshot directory for fork/restore boot (`krun_set_snapshot`).
    ///
    /// Returns [`VmmError::UnsupportedSymbol`] when the loaded library does not
    /// export `krun_set_snapshot`.
    fn set_snapshot(&self, _ctx_id: u32, _snapshot_dir: &Path) -> Result<(), VmmError> {
        Err(VmmError::UnsupportedSymbol {
            symbol: "krun_set_snapshot",
        })
    }

    /// Attach a virtio-blk disk image with an explicit [`DiskFormat`] (`krun_add_disk2`).
    fn add_disk2(
        &self,
        _ctx_id: u32,
        _block_id: &str,
        _disk_path: &str,
        _format: DiskFormat,
        _read_only: bool,
    ) -> Result<(), VmmError> {
        Err(VmmError::UnsupportedSymbol {
            symbol: "krun_add_disk2",
        })
    }

    /// Configure root block device remount parameters (`krun_set_root_disk_remount`).
    fn set_root_disk_remount(
        &self,
        _ctx_id: u32,
        _device: &str,
        _fstype: Option<&str>,
        _options: Option<&str>,
    ) -> Result<(), VmmError> {
        Err(VmmError::UnsupportedSymbol {
            symbol: "krun_set_root_disk_remount",
        })
    }

    /// Disable `libkrun`'s implicit `/init.krun` wrapper so the kernel executes
    /// the configured binary directly as PID 1 (`krun_disable_implicit_init`).
    fn disable_implicit_init(&self, _ctx_id: u32) -> Result<(), VmmError> {
        Err(VmmError::UnsupportedSymbol {
            symbol: "krun_disable_implicit_init",
        })
    }

    /// Override the guest kernel console device (`krun_set_kernel_console`, e.g. `"hvc0"`).
    fn set_kernel_console(&self, _ctx_id: u32, _console: &str) -> Result<(), VmmError> {
        Err(VmmError::UnsupportedSymbol {
            symbol: "krun_set_kernel_console",
        })
    }

    /// Attach a default serial console backed by host file descriptors
    /// (`krun_add_serial_console_default`).
    ///
    /// Implementations duplicate any supplied [`BorrowedFd`] into an owned
    /// descriptor retained for the lifetime of `ctx_id` (until `krun_free_ctx`
    /// or drop) so callers may safely close their original descriptors. Passing
    /// `None` forwards `-1` to `libkrun`.
    fn add_serial_console_default(
        &self,
        _ctx_id: u32,
        _input_fd: Option<BorrowedFd<'_>>,
        _output_fd: Option<BorrowedFd<'_>>,
    ) -> Result<(), VmmError> {
        Err(VmmError::UnsupportedSymbol {
            symbol: "krun_add_serial_console_default",
        })
    }

    /// Attach a default virtio-console backed by host file descriptors
    /// (`krun_add_virtio_console_default`).
    ///
    /// Implementations duplicate any supplied [`BorrowedFd`] into an owned
    /// descriptor retained for the lifetime of `ctx_id` (until `krun_free_ctx`
    /// or drop) so callers may safely close their original descriptors. Passing
    /// `None` forwards `-1` to `libkrun`.
    fn add_virtio_console_default(
        &self,
        _ctx_id: u32,
        _input_fd: Option<BorrowedFd<'_>>,
        _output_fd: Option<BorrowedFd<'_>>,
        _err_fd: Option<BorrowedFd<'_>>,
    ) -> Result<(), VmmError> {
        Err(VmmError::UnsupportedSymbol {
            symbol: "krun_add_virtio_console_default",
        })
    }

    /// Return the thread-local diagnostic string from `krun_get_last_error`, if exported
    /// and populated.
    fn get_last_error(&self) -> Option<String> {
        None
    }
}

/// Convert a Rust string slice into a NUL-free [`CString`] with contextual error.
pub(crate) fn to_c_string(field: &'static str, value: &str) -> Result<CString, VmmError> {
    CString::new(value).map_err(|_| VmmError::InteriorNul { field })
}

fn dup_optional_fd(
    context: &'static str,
    fd: Option<BorrowedFd<'_>>,
) -> Result<Option<OwnedFd>, VmmError> {
    let Some(borrowed) = fd else {
        return Ok(None);
    };
    borrowed
        .try_clone_to_owned()
        .map(Some)
        .map_err(|source| VmmError::Io { context, source })
}

/// Owned array of NUL-terminated strings paired with a `NULL`-terminated pointer table.
struct CStringArray {
    _owned: Vec<CString>,
    ptrs: Vec<*const c_char>,
}

impl CStringArray {
    fn from_slices(field: &'static str, items: &[String]) -> Result<Self, VmmError> {
        let mut owned = Vec::with_capacity(items.len());
        let mut ptrs = Vec::with_capacity(items.len().saturating_add(1));
        for item in items {
            let cstr = to_c_string(field, item)?;
            ptrs.push(cstr.as_ptr());
            owned.push(cstr);
        }
        ptrs.push(ptr::null());
        Ok(Self {
            _owned: owned,
            ptrs,
        })
    }

    fn as_ptr(&self) -> *const *const c_char {
        self.ptrs.as_ptr()
    }
}

fn check_krun_rc(symbol: &'static str, rc: i32) -> Result<(), VmmError> {
    if rc < 0 {
        Err(VmmError::KrunCall { symbol, code: rc })
    } else {
        Ok(())
    }
}

// Serializes dlopen/dlerror calls so dlerror() never races across threads on
// POSIX platforms where its buffer is shared.
static DLOPEN_LOCK: Mutex<()> = Mutex::new(());

/// RAII wrapper owning a `dlopen` handle and closing it with `dlclose` on drop.
struct DlHandle {
    raw: NonNull<c_void>,
}

// SAFETY: A `dlopen` handle is an opaque process-level dynamic loader token.
// Concurrent `dlsym` reads against an immutable loaded library are thread-safe
// on macOS and Linux, and `dlclose` runs only once in `Drop` when exclusive
// ownership ends.
unsafe impl Send for DlHandle {}
// SAFETY: Shared references only inspect symbols or call loaded functions;
// the handle itself is never mutated or closed while shared references exist.
unsafe impl Sync for DlHandle {}

/// Sibling firmware kernel library loaded dynamically by `libkrun` at VM boot.
#[cfg(target_os = "macos")]
const KRUNFW_LIB_NAME: &str = "libkrunfw.5.dylib";
#[cfg(not(target_os = "macos"))]
const KRUNFW_LIB_NAME: &str = "libkrunfw.so.5";

impl DlHandle {
    fn open(path: &Path) -> Result<Self, VmmError> {
        Self::open_with_flags(path, libc::RTLD_NOW | libc::RTLD_LOCAL)
    }

    fn open_with_flags(path: &Path, flags: libc::c_int) -> Result<Self, VmmError> {
        let path_str = path
            .to_str()
            .ok_or_else(|| VmmError::invalid_input("libkrun_path", "path must be valid UTF-8"))?;
        if path_str.is_empty() {
            return Err(VmmError::invalid_input(
                "libkrun_path",
                "library path must not be empty",
            ));
        }
        let c_path = to_c_string("libkrun_path", path_str)?;
        let _guard = DLOPEN_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // SAFETY: `dlerror` clears any stale error string and `c_path` is a valid
        // NUL-terminated string.
        let handle = unsafe {
            let _ = libc::dlerror();
            libc::dlopen(c_path.as_ptr(), flags)
        };
        if let Some(raw) = NonNull::new(handle) {
            return Ok(Self { raw });
        }

        // SAFETY: `dlerror` returns either NULL or a valid NUL-terminated C string
        // owned by the dynamic loader while we still hold `DLOPEN_LOCK`.
        let reason = unsafe {
            let err_ptr = libc::dlerror();
            if err_ptr.is_null() {
                "unknown dlopen failure".to_owned()
            } else {
                CStr::from_ptr(err_ptr).to_string_lossy().into_owned()
            }
        };
        Err(VmmError::LibraryLoad {
            path: path.to_path_buf(),
            reason,
        })
    }

    /// Pre-load a sibling `libkrunfw` by absolute path with `RTLD_NOW | RTLD_GLOBAL`
    /// before loading `libkrun`.
    ///
    /// On macOS hardened-runtime builds (`--options runtime`), `dyld` ignores
    /// `DYLD_LIBRARY_PATH` and refuses bare relative `dlopen("libkrunfw.5.dylib")`
    /// unless the image is already loaded in the process or reachable via an rpath.
    /// Pre-loading the exact sibling `libkrunfw.5.dylib` beside `libkrun.dylib` by
    /// absolute path satisfies `libkrun`'s bare `dlopen("libkrunfw.5.dylib")` even
    /// when `libkrun.dylib` lives outside `hack-vmm`'s directory (e.g., an upgraded
    /// home or `HACK_VMM_LIBKRUN`).
    fn preload_sibling_krunfw(libkrun_path: &Path) -> Result<Option<Self>, VmmError> {
        let Some(parent) = libkrun_path.parent() else {
            return Ok(None);
        };
        let sibling = parent.join(KRUNFW_LIB_NAME);
        if !std::fs::metadata(&sibling).is_ok_and(|meta| meta.is_file()) {
            return Ok(None);
        }
        Self::open_with_flags(&sibling, libc::RTLD_NOW | libc::RTLD_GLOBAL).map(Some)
    }

    /// Verify that bare `dlopen(KRUNFW_LIB_NAME, RTLD_LAZY)` — the exact call
    /// `libkrun` makes during `krun_start_enter` — succeeds and exports
    /// `krunfw_get_kernel`.
    fn probe_krunfw_bare_name() -> bool {
        let Ok(c_name) = CString::new(KRUNFW_LIB_NAME) else {
            return false;
        };
        let _guard = DLOPEN_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // SAFETY: `c_name` is a valid NUL-terminated library name; any non-null
        // handle is inspected for `krunfw_get_kernel` and closed before returning.
        unsafe {
            let _ = libc::dlerror();
            let raw = libc::dlopen(c_name.as_ptr(), libc::RTLD_LAZY);
            let Some(handle) = NonNull::new(raw) else {
                return false;
            };
            let sym = libc::dlsym(handle.as_ptr(), c"krunfw_get_kernel".as_ptr());
            let _ = libc::dlclose(handle.as_ptr());
            !sym.is_null()
        }
    }

    fn symbol_raw(&self, name: &str) -> Result<Option<NonNull<c_void>>, VmmError> {
        let c_name = to_c_string("symbol", name)?;
        // SAFETY: `self.raw` is a live `dlopen` handle owned by `self`, and
        // `c_name` is a valid NUL-terminated C string.
        let ptr = unsafe { libc::dlsym(self.raw.as_ptr(), c_name.as_ptr()) };
        Ok(NonNull::new(ptr))
    }

    fn inspect(&self, path: &Path) -> Result<AbiInspection, VmmError> {
        let mut symbols = Vec::with_capacity(REQUIRED_SYMBOLS.len() + OPTIONAL_SYMBOLS.len());
        let mut required_present = 0usize;
        let mut optional_present = 0usize;

        for &name in REQUIRED_SYMBOLS {
            let present = self.symbol_raw(name)?.is_some();
            if present {
                required_present += 1;
            }
            symbols.push(AbiSymbolStatus {
                name: name.to_owned(),
                required: true,
                present,
            });
        }

        for &name in OPTIONAL_SYMBOLS {
            let present = self.symbol_raw(name)?.is_some();
            if present {
                optional_present += 1;
            }
            symbols.push(AbiSymbolStatus {
                name: name.to_owned(),
                required: false,
                present,
            });
        }

        let required_total = REQUIRED_SYMBOLS.len();
        let optional_total = OPTIONAL_SYMBOLS.len();
        Ok(AbiInspection {
            library_path: path.display().to_string(),
            required_present,
            required_total,
            optional_present,
            optional_total,
            all_required_present: required_present == required_total,
            krunfw_loadable: DlHandle::probe_krunfw_bare_name(),
            symbols,
        })
    }
}

impl Drop for DlHandle {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was obtained from `libc::dlopen` and has not been
        // closed yet; exclusive ownership guarantees no outstanding references
        // to resolved symbols remain.
        unsafe {
            let _ = libc::dlclose(self.raw.as_ptr());
        }
    }
}

type KrunCreateCtxFn = unsafe extern "C" fn() -> i32;
type KrunFreeCtxFn = unsafe extern "C" fn(u32) -> i32;
type KrunSetVmConfigFn = unsafe extern "C" fn(u32, u8, u32) -> i32;
type KrunSetRootFn = unsafe extern "C" fn(u32, *const c_char) -> i32;
type KrunSetRootDiskFn = unsafe extern "C" fn(u32, *const c_char) -> i32;
type KrunAddDiskFn = unsafe extern "C" fn(u32, *const c_char, *const c_char, bool) -> i32;
type KrunAddVirtiofsFn = unsafe extern "C" fn(u32, *const c_char, *const c_char) -> i32;
type KrunAddVirtiofs3Fn = unsafe extern "C" fn(u32, *const c_char, *const c_char, u64, bool) -> i32;
type KrunAddVsockPort2Fn = unsafe extern "C" fn(u32, u32, *const c_char, bool) -> i32;
type KrunSetExecFn =
    unsafe extern "C" fn(u32, *const c_char, *const *const c_char, *const *const c_char) -> i32;
type KrunSetKernelFn =
    unsafe extern "C" fn(u32, *const c_char, u32, *const c_char, *const c_char) -> i32;
type KrunSetWorkdirFn = unsafe extern "C" fn(u32, *const c_char) -> i32;
type KrunSetPortMapFn = unsafe extern "C" fn(u32, *const *const c_char) -> i32;
type KrunSetRlimitsFn = unsafe extern "C" fn(u32, *const *const c_char) -> i32;
type KrunStartEnterFn = unsafe extern "C" fn(u32) -> i32;
type KrunSetLogLevelFn = unsafe extern "C" fn(u32) -> i32;
type KrunSetControlSocketFn = unsafe extern "C" fn(u32, *const c_char) -> i32;
type KrunSetLiveResizeFn = unsafe extern "C" fn(u32, u32) -> i32;
type KrunGetGuestRamFn = unsafe extern "C" fn(u32, *mut u64, u32, *mut u64) -> i32;
type KrunSetSnapshotFn = unsafe extern "C" fn(u32, *const c_char) -> i32;
type KrunAddDisk2Fn = unsafe extern "C" fn(u32, *const c_char, *const c_char, u32, bool) -> i32;
type KrunSetRootDiskRemountFn =
    unsafe extern "C" fn(u32, *const c_char, *const c_char, *const c_char) -> i32;
type KrunDisableImplicitInitFn = unsafe extern "C" fn(u32) -> i32;
type KrunSetKernelConsoleFn = unsafe extern "C" fn(u32, *const c_char) -> i32;
type KrunAddSerialConsoleDefaultFn = unsafe extern "C" fn(u32, libc::c_int, libc::c_int) -> i32;
type KrunAddVirtioConsoleDefaultFn =
    unsafe extern "C" fn(u32, libc::c_int, libc::c_int, libc::c_int) -> i32;
type KrunGetLastErrorFn = unsafe extern "C" fn() -> *const c_char;
type KrunAddVsockFn = unsafe extern "C" fn(u32, u32) -> i32;
type KrunSetEgressPolicyFn = unsafe extern "C" fn(
    u32,
    *const *const c_char,
    *const *const c_char,
    *const *const c_char,
) -> i32;

fn path_to_c_string(field: &'static str, path: &Path) -> Result<CString, VmmError> {
    let path_str = path
        .to_str()
        .ok_or_else(|| VmmError::invalid_input(field, "path must be valid UTF-8"))?;
    if path_str.trim().is_empty() {
        return Err(VmmError::invalid_input(field, "path must not be empty"));
    }
    to_c_string(field, path_str)
}

/// Resolve a typed C function pointer from `handle` using `dlsym`.
///
/// # Safety
/// The caller must ensure `F` has the exact C ABI signature exported by
/// `libkrun` for `symbol`.
unsafe fn resolve_required<F: Copy>(
    handle: &DlHandle,
    symbol: &'static str,
) -> Result<F, VmmError> {
    let raw = handle
        .symbol_raw(symbol)?
        .ok_or(VmmError::MissingSymbol { symbol })?;
    // SAFETY: POSIX guarantees a `dlsym` pointer may be converted to a function
    // pointer of the matching C ABI signature; caller guarantees `F` matches
    // `libkrun.h`, and `raw` is non-null.
    Ok(unsafe { std::mem::transmute_copy::<*mut c_void, F>(&raw.as_ptr()) })
}

/// Resolve an optional typed C function pointer from `handle` using `dlsym`.
///
/// # Safety
/// The caller must ensure `F` has the exact C ABI signature exported by
/// `libkrun` for `symbol`.
unsafe fn resolve_optional<F: Copy>(
    handle: &DlHandle,
    symbol: &'static str,
) -> Result<Option<F>, VmmError> {
    let Some(raw) = handle.symbol_raw(symbol)? else {
        return Ok(None);
    };
    // SAFETY: Same preconditions as `resolve_required`.
    Ok(Some(unsafe {
        std::mem::transmute_copy::<*mut c_void, F>(&raw.as_ptr())
    }))
}

/// Dynamically loaded `libkrun` C ABI implementation backed by `libc::dlopen`.
///
/// All required symbols are validated at [`Self::load`] time. Optional
/// elastic/control/snapshot/console symbols are resolved via `dlsym` when
/// present. The underlying library handle is closed automatically when this
/// struct is dropped.
pub struct DlopenKrunApi {
    _handle: DlHandle,
    _krunfw_handle: Option<DlHandle>,
    library_path: PathBuf,
    inspection: AbiInspection,
    f_create_ctx: KrunCreateCtxFn,
    f_free_ctx: KrunFreeCtxFn,
    f_set_vm_config: KrunSetVmConfigFn,
    f_set_root: Option<KrunSetRootFn>,
    f_set_root_disk: Option<KrunSetRootDiskFn>,
    f_add_disk: KrunAddDiskFn,
    f_add_disk2: Option<KrunAddDisk2Fn>,
    f_set_root_disk_remount: Option<KrunSetRootDiskRemountFn>,
    f_add_virtiofs: KrunAddVirtiofsFn,
    f_add_virtiofs3: Option<KrunAddVirtiofs3Fn>,
    f_add_vsock: Option<KrunAddVsockFn>,
    f_set_egress_policy: Option<KrunSetEgressPolicyFn>,
    f_add_vsock_port2: KrunAddVsockPort2Fn,
    f_set_exec: KrunSetExecFn,
    f_set_kernel: KrunSetKernelFn,
    f_set_workdir: KrunSetWorkdirFn,
    f_set_port_map: KrunSetPortMapFn,
    f_set_rlimits: KrunSetRlimitsFn,
    f_start_enter: KrunStartEnterFn,
    f_set_log_level: KrunSetLogLevelFn,
    f_set_control_socket: Option<KrunSetControlSocketFn>,
    f_set_live_resize: Option<KrunSetLiveResizeFn>,
    f_get_guest_ram: Option<KrunGetGuestRamFn>,
    f_set_snapshot: Option<KrunSetSnapshotFn>,
    f_disable_implicit_init: Option<KrunDisableImplicitInitFn>,
    f_set_kernel_console: Option<KrunSetKernelConsoleFn>,
    f_add_serial_console_default: Option<KrunAddSerialConsoleDefaultFn>,
    f_add_virtio_console_default: Option<KrunAddVirtioConsoleDefaultFn>,
    f_get_last_error: Option<KrunGetLastErrorFn>,
    /// Duplicated console descriptors owned for the lifetime of each live
    /// `ctx_id` until `krun_free_ctx` (or drop of `DlopenKrunApi`).
    retained_console_fds: Mutex<BTreeMap<u32, Vec<OwnedFd>>>,
}

impl DlopenKrunApi {
    /// Load `libkrun` from `path`, validating that all required `krun_*`
    /// symbols are exported before returning.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, VmmError> {
        let path = path.as_ref();
        let krunfw_handle = DlHandle::preload_sibling_krunfw(path)?;
        let handle = DlHandle::open(path)?;
        let inspection = handle.inspect(path)?;

        // SAFETY: Every signature below matches the exact C prototype in
        // upstream `libkrun.h` and Hack's patched `smol-machines/libkrun`.
        let (
            f_create_ctx,
            f_free_ctx,
            f_set_vm_config,
            f_set_root,
            f_set_root_disk,
            f_add_disk,
            f_add_disk2,
            f_set_root_disk_remount,
            f_add_virtiofs,
            f_add_virtiofs3,
            f_add_vsock,
            f_set_egress_policy,
            f_add_vsock_port2,
            f_set_exec,
            f_set_kernel,
            f_set_workdir,
            f_set_port_map,
            f_set_rlimits,
            f_start_enter,
            f_set_log_level,
        ) = unsafe {
            (
                resolve_required::<KrunCreateCtxFn>(&handle, "krun_create_ctx")?,
                resolve_required::<KrunFreeCtxFn>(&handle, "krun_free_ctx")?,
                resolve_required::<KrunSetVmConfigFn>(&handle, "krun_set_vm_config")?,
                resolve_optional::<KrunSetRootFn>(&handle, "krun_set_root")?,
                resolve_optional::<KrunSetRootDiskFn>(&handle, "krun_set_root_disk")?,
                resolve_required::<KrunAddDiskFn>(&handle, "krun_add_disk")?,
                resolve_optional::<KrunAddDisk2Fn>(&handle, "krun_add_disk2")?,
                resolve_optional::<KrunSetRootDiskRemountFn>(
                    &handle,
                    "krun_set_root_disk_remount",
                )?,
                resolve_required::<KrunAddVirtiofsFn>(&handle, "krun_add_virtiofs")?,
                resolve_optional::<KrunAddVirtiofs3Fn>(&handle, "krun_add_virtiofs3")?,
                resolve_optional::<KrunAddVsockFn>(&handle, "krun_add_vsock")?,
                resolve_optional::<KrunSetEgressPolicyFn>(&handle, "krun_set_egress_policy")?,
                resolve_required::<KrunAddVsockPort2Fn>(&handle, "krun_add_vsock_port2")?,
                resolve_required::<KrunSetExecFn>(&handle, "krun_set_exec")?,
                resolve_required::<KrunSetKernelFn>(&handle, "krun_set_kernel")?,
                resolve_required::<KrunSetWorkdirFn>(&handle, "krun_set_workdir")?,
                resolve_required::<KrunSetPortMapFn>(&handle, "krun_set_port_map")?,
                resolve_required::<KrunSetRlimitsFn>(&handle, "krun_set_rlimits")?,
                resolve_required::<KrunStartEnterFn>(&handle, "krun_start_enter")?,
                resolve_required::<KrunSetLogLevelFn>(&handle, "krun_set_log_level")?,
            )
        };

        // SAFETY: Optional extension signatures match Hack's patched `libkrun`.
        let (
            f_set_control_socket,
            f_set_live_resize,
            f_get_guest_ram,
            f_set_snapshot,
            f_disable_implicit_init,
            f_set_kernel_console,
            f_add_serial_console_default,
            f_add_virtio_console_default,
            f_get_last_error,
        ) = unsafe {
            (
                resolve_optional::<KrunSetControlSocketFn>(&handle, "krun_set_control_socket")?,
                resolve_optional::<KrunSetLiveResizeFn>(&handle, "krun_set_live_resize")?,
                resolve_optional::<KrunGetGuestRamFn>(&handle, "krun_get_guest_ram")?,
                resolve_optional::<KrunSetSnapshotFn>(&handle, "krun_set_snapshot")?,
                resolve_optional::<KrunDisableImplicitInitFn>(
                    &handle,
                    "krun_disable_implicit_init",
                )?,
                resolve_optional::<KrunSetKernelConsoleFn>(&handle, "krun_set_kernel_console")?,
                resolve_optional::<KrunAddSerialConsoleDefaultFn>(
                    &handle,
                    "krun_add_serial_console_default",
                )?,
                resolve_optional::<KrunAddVirtioConsoleDefaultFn>(
                    &handle,
                    "krun_add_virtio_console_default",
                )?,
                resolve_optional::<KrunGetLastErrorFn>(&handle, "krun_get_last_error")?,
            )
        };

        Ok(Self {
            _handle: handle,
            _krunfw_handle: krunfw_handle,
            library_path: path.to_path_buf(),
            inspection,
            f_create_ctx,
            f_free_ctx,
            f_set_vm_config,
            f_set_root,
            f_set_root_disk,
            f_add_disk,
            f_add_disk2,
            f_set_root_disk_remount,
            f_add_virtiofs,
            f_add_virtiofs3,
            f_add_vsock,
            f_set_egress_policy,
            f_add_vsock_port2,
            f_set_exec,
            f_set_kernel,
            f_set_workdir,
            f_set_port_map,
            f_set_rlimits,
            f_start_enter,
            f_set_log_level,
            f_set_control_socket,
            f_set_live_resize,
            f_get_guest_ram,
            f_set_snapshot,
            f_disable_implicit_init,
            f_set_kernel_console,
            f_add_serial_console_default,
            f_add_virtio_console_default,
            f_get_last_error,
            retained_console_fds: Mutex::new(BTreeMap::new()),
        })
    }

    /// Inspect a `libkrun` shared library's exported symbols without creating a
    /// VM context or failing early when required symbols are missing.
    pub fn inspect_library(path: impl AsRef<Path>) -> Result<AbiInspection, VmmError> {
        let path = path.as_ref();
        let _krunfw_handle = DlHandle::preload_sibling_krunfw(path)?;
        let handle = DlHandle::open(path)?;
        handle.inspect(path)
    }

    /// Return the path from which this `libkrun` library was loaded.
    pub fn library_path(&self) -> &Path {
        &self.library_path
    }

    /// Return the symbol discovery report captured when this library was loaded.
    pub fn inspect_symbols(&self) -> &AbiInspection {
        &self.inspection
    }
}

impl std::fmt::Debug for DlopenKrunApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DlopenKrunApi")
            .field("library_path", &self.library_path)
            .field("required_present", &self.inspection.required_present)
            .field("required_total", &self.inspection.required_total)
            .field("optional_present", &self.inspection.optional_present)
            .finish_non_exhaustive()
    }
}

impl KrunApi for DlopenKrunApi {
    fn krun_create_ctx(&self) -> Result<u32, VmmError> {
        // SAFETY: `f_create_ctx` is a valid `krun_create_ctx` pointer owned by
        // `self._handle`; takes no arguments and returns `ctx_id >= 0` or `-errno`.
        let rc = unsafe { (self.f_create_ctx)() };
        if rc < 0 {
            return Err(VmmError::KrunCall {
                symbol: "krun_create_ctx",
                code: rc,
            });
        }
        u32::try_from(rc).map_err(|_| VmmError::KrunCall {
            symbol: "krun_create_ctx",
            code: rc,
        })
    }

    fn krun_free_ctx(&self, ctx_id: u32) -> Result<(), VmmError> {
        // SAFETY: `f_free_ctx` is a valid `krun_free_ctx` pointer; `libkrun`
        // validates `ctx_id` internally and returns `-errno` if invalid.
        let rc = unsafe { (self.f_free_ctx)(ctx_id) };
        let res = check_krun_rc("krun_free_ctx", rc);
        if res.is_ok() {
            let mut retained = self
                .retained_console_fds
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            retained.remove(&ctx_id);
        }
        res
    }

    fn krun_set_vm_config(&self, ctx_id: u32, num_vcpus: u8, ram_mib: u32) -> Result<(), VmmError> {
        // SAFETY: `f_set_vm_config` matches `int32_t krun_set_vm_config(uint32_t, uint8_t, uint32_t)`.
        let rc = unsafe { (self.f_set_vm_config)(ctx_id, num_vcpus, ram_mib) };
        check_krun_rc("krun_set_vm_config", rc)
    }

    fn krun_set_root(&self, ctx_id: u32, root_path: &str) -> Result<(), VmmError> {
        let f = self.f_set_root.ok_or(VmmError::MissingSymbol {
            symbol: "krun_set_root",
        })?;
        let c_root = to_c_string("root_path", root_path)?;
        // SAFETY: `c_root` is a valid NUL-terminated string living across the call.
        let rc = unsafe { f(ctx_id, c_root.as_ptr()) };
        check_krun_rc("krun_set_root", rc)
    }

    fn krun_set_root_disk(&self, ctx_id: u32, disk_path: &str) -> Result<(), VmmError> {
        let f = self.f_set_root_disk.ok_or(VmmError::MissingSymbol {
            symbol: "krun_set_root_disk",
        })?;
        let c_disk = to_c_string("disk_path", disk_path)?;
        // SAFETY: `c_disk` is a valid NUL-terminated string living across the call.
        let rc = unsafe { f(ctx_id, c_disk.as_ptr()) };
        check_krun_rc("krun_set_root_disk", rc)
    }

    fn krun_add_disk(
        &self,
        ctx_id: u32,
        block_id: &str,
        disk_path: &str,
        read_only: bool,
    ) -> Result<(), VmmError> {
        let c_id = to_c_string("block_id", block_id)?;
        let c_path = to_c_string("disk_path", disk_path)?;
        // SAFETY: `c_id` and `c_path` are valid NUL-terminated strings living across the call.
        let rc = unsafe { (self.f_add_disk)(ctx_id, c_id.as_ptr(), c_path.as_ptr(), read_only) };
        check_krun_rc("krun_add_disk", rc)
    }

    fn krun_add_virtiofs(&self, ctx_id: u32, tag: &str, path: &str) -> Result<(), VmmError> {
        let c_tag = to_c_string("tag", tag)?;
        let c_path = to_c_string("path", path)?;
        // SAFETY: `c_tag` and `c_path` are valid NUL-terminated strings living across the call.
        let rc = unsafe { (self.f_add_virtiofs)(ctx_id, c_tag.as_ptr(), c_path.as_ptr()) };
        check_krun_rc("krun_add_virtiofs", rc)
    }

    fn krun_add_vsock_port2(
        &self,
        ctx_id: u32,
        port: u32,
        filepath: &str,
        listen: bool,
    ) -> Result<(), VmmError> {
        let c_path = to_c_string("filepath", filepath)?;
        // SAFETY: `c_path` is a valid NUL-terminated string living across the call.
        let rc = unsafe { (self.f_add_vsock_port2)(ctx_id, port, c_path.as_ptr(), listen) };
        check_krun_rc("krun_add_vsock_port2", rc)
    }

    fn krun_set_exec(
        &self,
        ctx_id: u32,
        exec_path: &str,
        argv: &[String],
        envp: &[String],
    ) -> Result<(), VmmError> {
        let c_exec = to_c_string("exec_path", exec_path)?;
        let c_argv = CStringArray::from_slices("argv", argv)?;
        let c_envp = CStringArray::from_slices("envp", envp)?;
        // SAFETY: `c_exec`, `c_argv`, and `c_envp` remain alive and
        // NULL-terminated for the duration of the FFI call.
        let rc =
            unsafe { (self.f_set_exec)(ctx_id, c_exec.as_ptr(), c_argv.as_ptr(), c_envp.as_ptr()) };
        check_krun_rc("krun_set_exec", rc)
    }

    fn krun_set_kernel(
        &self,
        ctx_id: u32,
        kernel_path: &str,
        kernel_format: KernelFormat,
        initramfs: Option<&str>,
        cmdline: Option<&str>,
    ) -> Result<(), VmmError> {
        let c_kernel = to_c_string("kernel_path", kernel_path)?;
        let c_initramfs = initramfs
            .map(|value| to_c_string("initramfs", value))
            .transpose()?;
        let c_cmdline = cmdline
            .map(|value| to_c_string("cmdline", value))
            .transpose()?;
        let initramfs_ptr = c_initramfs.as_ref().map_or(ptr::null(), |s| s.as_ptr());
        let cmdline_ptr = c_cmdline.as_ref().map_or(ptr::null(), |s| s.as_ptr());
        // SAFETY: All non-null string pointers remain alive and NUL-terminated
        // across the call; NULL is explicitly accepted by `krun_set_kernel` for
        // optional `initramfs` and `cmdline`.
        let rc = unsafe {
            (self.f_set_kernel)(
                ctx_id,
                c_kernel.as_ptr(),
                kernel_format.as_raw(),
                initramfs_ptr,
                cmdline_ptr,
            )
        };
        check_krun_rc("krun_set_kernel", rc)
    }

    fn krun_set_workdir(&self, ctx_id: u32, workdir_path: &str) -> Result<(), VmmError> {
        let c_workdir = to_c_string("workdir_path", workdir_path)?;
        // SAFETY: `c_workdir` is a valid NUL-terminated string living across the call.
        let rc = unsafe { (self.f_set_workdir)(ctx_id, c_workdir.as_ptr()) };
        check_krun_rc("krun_set_workdir", rc)
    }

    fn krun_set_port_map(&self, ctx_id: u32, port_map: &[String]) -> Result<(), VmmError> {
        let c_map = CStringArray::from_slices("port_map", port_map)?;
        // SAFETY: `c_map` is alive and NULL-terminated for the duration of the call.
        let rc = unsafe { (self.f_set_port_map)(ctx_id, c_map.as_ptr()) };
        check_krun_rc("krun_set_port_map", rc)
    }

    fn krun_set_rlimits(&self, ctx_id: u32, rlimits: &[String]) -> Result<(), VmmError> {
        let c_limits = CStringArray::from_slices("rlimits", rlimits)?;
        // SAFETY: `c_limits` is alive and NULL-terminated for the duration of the call.
        let rc = unsafe { (self.f_set_rlimits)(ctx_id, c_limits.as_ptr()) };
        check_krun_rc("krun_set_rlimits", rc)
    }

    fn krun_start_enter(&self, ctx_id: u32) -> Result<(), VmmError> {
        // SAFETY: `f_start_enter` matches `int32_t krun_start_enter(uint32_t)`.
        let rc = unsafe { (self.f_start_enter)(ctx_id) };
        check_krun_rc("krun_start_enter", rc)
    }

    fn krun_set_log_level(&self, level: u32) -> Result<(), VmmError> {
        // SAFETY: `f_set_log_level` matches `int32_t krun_set_log_level(uint32_t)`.
        let rc = unsafe { (self.f_set_log_level)(level) };
        check_krun_rc("krun_set_log_level", rc)
    }

    fn supports_control_socket(&self) -> bool {
        self.f_set_control_socket.is_some()
    }

    fn supports_live_resize(&self) -> bool {
        self.f_set_live_resize.is_some()
    }

    fn supports_guest_ram(&self) -> bool {
        self.f_get_guest_ram.is_some()
    }

    fn supports_snapshot(&self) -> bool {
        self.f_set_snapshot.is_some()
    }

    fn supports_set_root(&self) -> bool {
        self.f_set_root.is_some()
    }

    fn supports_add_disk2(&self) -> bool {
        self.f_add_disk2.is_some()
    }

    fn supports_root_disk_remount(&self) -> bool {
        self.f_set_root_disk_remount.is_some()
    }

    fn supports_disable_implicit_init(&self) -> bool {
        self.f_disable_implicit_init.is_some()
    }

    fn supports_kernel_console(&self) -> bool {
        self.f_set_kernel_console.is_some()
    }

    fn supports_serial_console_default(&self) -> bool {
        self.f_add_serial_console_default.is_some()
    }

    fn supports_virtio_console_default(&self) -> bool {
        self.f_add_virtio_console_default.is_some()
    }

    fn set_control_socket(&self, ctx_id: u32, socket_path: &Path) -> Result<(), VmmError> {
        let f = self
            .f_set_control_socket
            .ok_or(VmmError::UnsupportedSymbol {
                symbol: "krun_set_control_socket",
            })?;
        let c_path = path_to_c_string("control_socket", socket_path)?;
        // SAFETY: `f` matches `int32_t krun_set_control_socket(uint32_t, const char *)`
        // and `c_path` is a valid NUL-terminated string living across the call.
        let rc = unsafe { f(ctx_id, c_path.as_ptr()) };
        check_krun_rc("krun_set_control_socket", rc)
    }

    fn set_live_resize(&self, ctx_id: u32, enabled: bool) -> Result<(), VmmError> {
        let f = self.f_set_live_resize.ok_or(VmmError::UnsupportedSymbol {
            symbol: "krun_set_live_resize",
        })?;
        let flags = if enabled {
            default_live_resize_flags()
        } else {
            0
        };
        // SAFETY: `f` matches `int32_t krun_set_live_resize(uint32_t, uint32_t)`.
        let rc = unsafe { f(ctx_id, flags) };
        check_krun_rc("krun_set_live_resize", rc)
    }

    fn get_guest_ram_mib(&self, ctx_id: u32) -> Result<Option<u64>, VmmError> {
        let f = self.f_get_guest_ram.ok_or(VmmError::UnsupportedSymbol {
            symbol: "krun_get_guest_ram",
        })?;
        const INLINE_REGIONS: usize = 16;
        let mut inline_buf = [0u64; INLINE_REGIONS * 3];
        let mut count: u64 = 0;

        // SAFETY: `f` matches `int32_t krun_get_guest_ram(uint32_t, uint64_t *, uint32_t, uint64_t *)`.
        // `inline_buf` provides writable storage for `INLINE_REGIONS * 3` `u64` elements and
        // `count` is a valid writable `u64`.
        let rc = unsafe {
            f(
                ctx_id,
                inline_buf.as_mut_ptr(),
                INLINE_REGIONS as u32,
                &mut count,
            )
        };
        if rc == -libc::ENOENT {
            return Ok(None);
        }
        check_krun_rc("krun_get_guest_ram", rc)?;

        let total_regions = usize::try_from(count).map_err(|_| {
            VmmError::invalid_input(
                "krun_get_guest_ram",
                format!("guest RAM region count {count} exceeds host addressable range"),
            )
        })?;
        if total_regions > MAX_GUEST_RAM_REGIONS {
            return Err(VmmError::invalid_input(
                "krun_get_guest_ram",
                format!(
                    "guest RAM region count {total_regions} exceeds maximum of {MAX_GUEST_RAM_REGIONS}"
                ),
            ));
        }

        let total_bytes = if total_regions <= INLINE_REGIONS {
            sum_guest_ram_region_lengths(&inline_buf, total_regions)
        } else {
            let mut heap_buf = vec![0u64; total_regions * 3];
            let mut retry_count: u64 = 0;
            // SAFETY: `heap_buf` has `total_regions * 3` writable `u64` elements and
            // `retry_count` is a valid writable `u64`.
            let retry_rc = unsafe {
                f(
                    ctx_id,
                    heap_buf.as_mut_ptr(),
                    total_regions as u32,
                    &mut retry_count,
                )
            };
            if retry_rc == -libc::ENOENT {
                return Ok(None);
            }
            check_krun_rc("krun_get_guest_ram", retry_rc)?;
            let filled = usize::try_from(retry_count)
                .unwrap_or(total_regions)
                .min(total_regions);
            sum_guest_ram_region_lengths(&heap_buf, filled)
        };

        Ok(Some(total_bytes / (1024 * 1024)))
    }

    fn set_snapshot(&self, ctx_id: u32, snapshot_dir: &Path) -> Result<(), VmmError> {
        let f = self.f_set_snapshot.ok_or(VmmError::UnsupportedSymbol {
            symbol: "krun_set_snapshot",
        })?;
        let c_dir = path_to_c_string("snapshot_dir", snapshot_dir)?;
        // SAFETY: `f` matches `int32_t krun_set_snapshot(uint32_t, const char *)`
        // and `c_dir` is a valid NUL-terminated string living across the call.
        let rc = unsafe { f(ctx_id, c_dir.as_ptr()) };
        check_krun_rc("krun_set_snapshot", rc)
    }

    fn add_disk2(
        &self,
        ctx_id: u32,
        block_id: &str,
        disk_path: &str,
        format: DiskFormat,
        read_only: bool,
    ) -> Result<(), VmmError> {
        let f = self.f_add_disk2.ok_or(VmmError::UnsupportedSymbol {
            symbol: "krun_add_disk2",
        })?;
        let c_id = to_c_string("block_id", block_id)?;
        let c_path = to_c_string("disk_path", disk_path)?;
        // SAFETY: `f` matches `int32_t krun_add_disk2(uint32_t, const char *, const char *, uint32_t, bool)`
        // and both C strings live across the call.
        let rc = unsafe {
            f(
                ctx_id,
                c_id.as_ptr(),
                c_path.as_ptr(),
                format.as_raw(),
                read_only,
            )
        };
        check_krun_rc("krun_add_disk2", rc)
    }

    fn set_root_disk_remount(
        &self,
        ctx_id: u32,
        device: &str,
        fstype: Option<&str>,
        options: Option<&str>,
    ) -> Result<(), VmmError> {
        let f = self
            .f_set_root_disk_remount
            .ok_or(VmmError::UnsupportedSymbol {
                symbol: "krun_set_root_disk_remount",
            })?;
        let c_device = to_c_string("device", device)?;
        let c_fstype = fstype.map(|v| to_c_string("fstype", v)).transpose()?;
        let c_options = options.map(|v| to_c_string("options", v)).transpose()?;
        let fstype_ptr = c_fstype.as_ref().map_or(ptr::null(), |s| s.as_ptr());
        let options_ptr = c_options.as_ref().map_or(ptr::null(), |s| s.as_ptr());
        // SAFETY: `f` matches `int32_t krun_set_root_disk_remount(uint32_t, const char *, const char *, const char *)`;
        // non-null strings live across the call and NULL is accepted for optional fstype/options.
        let rc = unsafe { f(ctx_id, c_device.as_ptr(), fstype_ptr, options_ptr) };
        check_krun_rc("krun_set_root_disk_remount", rc)
    }

    fn disable_implicit_init(&self, ctx_id: u32) -> Result<(), VmmError> {
        let f = self
            .f_disable_implicit_init
            .ok_or(VmmError::UnsupportedSymbol {
                symbol: "krun_disable_implicit_init",
            })?;
        // SAFETY: `f` matches `int32_t krun_disable_implicit_init(uint32_t)`.
        let rc = unsafe { f(ctx_id) };
        check_krun_rc("krun_disable_implicit_init", rc)
    }

    fn set_kernel_console(&self, ctx_id: u32, console: &str) -> Result<(), VmmError> {
        let f = self
            .f_set_kernel_console
            .ok_or(VmmError::UnsupportedSymbol {
                symbol: "krun_set_kernel_console",
            })?;
        let c_console = to_c_string("console", console)?;
        // SAFETY: `f` matches `int32_t krun_set_kernel_console(uint32_t, const char *)`
        // and `c_console` lives across the call.
        let rc = unsafe { f(ctx_id, c_console.as_ptr()) };
        check_krun_rc("krun_set_kernel_console", rc)
    }

    fn add_serial_console_default(
        &self,
        ctx_id: u32,
        input_fd: Option<BorrowedFd<'_>>,
        output_fd: Option<BorrowedFd<'_>>,
    ) -> Result<(), VmmError> {
        let f = self
            .f_add_serial_console_default
            .ok_or(VmmError::UnsupportedSymbol {
                symbol: "krun_add_serial_console_default",
            })?;
        let owned_in = dup_optional_fd("duplicating serial console input fd", input_fd)?;
        let owned_out = dup_optional_fd("duplicating serial console output fd", output_fd)?;
        let raw_in = owned_in.as_ref().map_or(-1, AsRawFd::as_raw_fd);
        let raw_out = owned_out.as_ref().map_or(-1, AsRawFd::as_raw_fd);
        // SAFETY: `f` matches `int32_t krun_add_serial_console_default(uint32_t, int, int)`.
        // Non-negative descriptors are freshly duplicated `OwnedFd`s whose ownership
        // is retained in `self.retained_console_fds[ctx_id]` until `krun_free_ctx`.
        let rc = unsafe { f(ctx_id, raw_in, raw_out) };
        check_krun_rc("krun_add_serial_console_default", rc)?;
        let mut retained = self
            .retained_console_fds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = retained.entry(ctx_id).or_default();
        if let Some(fd) = owned_in {
            entry.push(fd);
        }
        if let Some(fd) = owned_out {
            entry.push(fd);
        }
        Ok(())
    }

    fn add_virtio_console_default(
        &self,
        ctx_id: u32,
        input_fd: Option<BorrowedFd<'_>>,
        output_fd: Option<BorrowedFd<'_>>,
        err_fd: Option<BorrowedFd<'_>>,
    ) -> Result<(), VmmError> {
        let f = self
            .f_add_virtio_console_default
            .ok_or(VmmError::UnsupportedSymbol {
                symbol: "krun_add_virtio_console_default",
            })?;
        let owned_in = dup_optional_fd("duplicating virtio console input fd", input_fd)?;
        let owned_out = dup_optional_fd("duplicating virtio console output fd", output_fd)?;
        let owned_err = dup_optional_fd("duplicating virtio console error fd", err_fd)?;
        let raw_in = owned_in.as_ref().map_or(-1, AsRawFd::as_raw_fd);
        let raw_out = owned_out.as_ref().map_or(-1, AsRawFd::as_raw_fd);
        let raw_err = owned_err.as_ref().map_or(-1, AsRawFd::as_raw_fd);
        // SAFETY: `f` matches `int32_t krun_add_virtio_console_default(uint32_t, int, int, int)`.
        // Non-negative descriptors are freshly duplicated `OwnedFd`s whose ownership
        // is retained in `self.retained_console_fds[ctx_id]` until `krun_free_ctx`.
        let rc = unsafe { f(ctx_id, raw_in, raw_out, raw_err) };
        check_krun_rc("krun_add_virtio_console_default", rc)?;
        let mut retained = self
            .retained_console_fds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = retained.entry(ctx_id).or_default();
        if let Some(fd) = owned_in {
            entry.push(fd);
        }
        if let Some(fd) = owned_out {
            entry.push(fd);
        }
        if let Some(fd) = owned_err {
            entry.push(fd);
        }
        Ok(())
    }

    fn supports_add_virtiofs3(&self) -> bool {
        self.f_add_virtiofs3.is_some()
    }

    fn add_virtiofs3(
        &self,
        ctx_id: u32,
        tag: &str,
        path: &str,
        shm_size: u64,
        read_only: bool,
    ) -> Result<(), VmmError> {
        let f = self.f_add_virtiofs3.ok_or(VmmError::UnsupportedSymbol {
            symbol: "krun_add_virtiofs3",
        })?;
        let c_tag = to_c_string("tag", tag)?;
        let c_path = to_c_string("path", path)?;
        // SAFETY: `f` matches `int32_t krun_add_virtiofs3(uint32_t, const char *, const char *, uint64_t, bool)`
        // and `c_tag`/`c_path` are valid NUL-terminated strings living across the call.
        let rc = unsafe { f(ctx_id, c_tag.as_ptr(), c_path.as_ptr(), shm_size, read_only) };
        check_krun_rc("krun_add_virtiofs3", rc)
    }

    fn supports_add_vsock(&self) -> bool {
        self.f_add_vsock.is_some()
    }

    fn add_vsock(&self, ctx_id: u32, tsi_features: u32) -> Result<(), VmmError> {
        let f = self.f_add_vsock.ok_or(VmmError::UnsupportedSymbol {
            symbol: "krun_add_vsock",
        })?;
        // SAFETY: `f` matches `int32_t krun_add_vsock(uint32_t, uint32_t)`.
        let rc = unsafe { f(ctx_id, tsi_features) };
        check_krun_rc("krun_add_vsock", rc)
    }

    fn supports_egress_policy(&self) -> bool {
        self.f_set_egress_policy.is_some()
    }

    fn set_egress_policy(
        &self,
        ctx_id: u32,
        cidrs: Option<&[String]>,
        egress_hosts: Option<&[String]>,
        dns_resolvers: Option<&[String]>,
    ) -> Result<(), VmmError> {
        let f = self
            .f_set_egress_policy
            .ok_or(VmmError::UnsupportedSymbol {
                symbol: "krun_set_egress_policy",
            })?;
        let c_cidrs = cidrs
            .map(|items| CStringArray::from_slices("egress_policy.cidrs", items))
            .transpose()?;
        let c_hosts = egress_hosts
            .map(|items| CStringArray::from_slices("egress_policy.egress_hosts", items))
            .transpose()?;
        let c_resolvers = dns_resolvers
            .map(|items| CStringArray::from_slices("egress_policy.dns_resolvers", items))
            .transpose()?;
        let cidrs_ptr = c_cidrs.as_ref().map_or(ptr::null(), CStringArray::as_ptr);
        let hosts_ptr = c_hosts.as_ref().map_or(ptr::null(), CStringArray::as_ptr);
        let resolvers_ptr = c_resolvers
            .as_ref()
            .map_or(ptr::null(), CStringArray::as_ptr);
        // SAFETY: All non-null string pointer tables remain alive and NULL-terminated
        // for the duration of the FFI call; NULL is accepted for omitted arrays.
        let rc = unsafe { f(ctx_id, cidrs_ptr, hosts_ptr, resolvers_ptr) };
        check_krun_rc("krun_set_egress_policy", rc)
    }

    fn get_last_error(&self) -> Option<String> {
        let f = self.f_get_last_error?;
        // SAFETY: `f` matches `const char *krun_get_last_error(void)` returning
        // either NULL or a valid NUL-terminated thread-local diagnostic string.
        let ptr = unsafe { f() };
        if ptr.is_null() {
            return None;
        }
        // SAFETY: `ptr` is non-null and NUL-terminated per libkrun contract.
        let text = unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .trim()
            .to_owned();
        if text.is_empty() { None } else { Some(text) }
    }
}

fn sum_guest_ram_region_lengths(regions: &[u64], count: usize) -> u64 {
    let mut total_bytes = 0u64;
    for i in 0..count {
        if let Some(&len) = regions.get(i * 3 + 2) {
            total_bytes = total_bytes.saturating_add(len);
        }
    }
    total_bytes
}

/// Recorded invocation made against [`MockKrunApi`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KrunCallRecord {
    CreateCtx {
        ctx_id: u32,
    },
    FreeCtx {
        ctx_id: u32,
    },
    SetVmConfig {
        ctx_id: u32,
        num_vcpus: u8,
        ram_mib: u32,
    },
    SetRoot {
        ctx_id: u32,
        root_path: String,
    },
    SetRootDisk {
        ctx_id: u32,
        disk_path: String,
    },
    AddDisk {
        ctx_id: u32,
        block_id: String,
        disk_path: String,
        read_only: bool,
    },
    AddVirtiofs {
        ctx_id: u32,
        tag: String,
        path: String,
    },
    AddVirtiofs3 {
        ctx_id: u32,
        tag: String,
        path: String,
        shm_size: u64,
        read_only: bool,
    },
    AddVsock {
        ctx_id: u32,
        tsi_features: u32,
    },
    SetEgressPolicy {
        ctx_id: u32,
        cidrs: Option<Vec<String>>,
        egress_hosts: Option<Vec<String>>,
        dns_resolvers: Option<Vec<String>>,
    },
    AddVsockPort2 {
        ctx_id: u32,
        port: u32,
        filepath: String,
        listen: bool,
    },
    SetExec {
        ctx_id: u32,
        exec_path: String,
        argv: Vec<String>,
        envp: Vec<String>,
    },
    SetKernel {
        ctx_id: u32,
        kernel_path: String,
        kernel_format: KernelFormat,
        initramfs: Option<String>,
        cmdline: Option<String>,
    },
    SetWorkdir {
        ctx_id: u32,
        workdir_path: String,
    },
    SetPortMap {
        ctx_id: u32,
        port_map: Vec<String>,
    },
    SetRlimits {
        ctx_id: u32,
        rlimits: Vec<String>,
    },
    StartEnter {
        ctx_id: u32,
    },
    SetLogLevel {
        level: u32,
    },
    SetControlSocket {
        ctx_id: u32,
        socket_path: PathBuf,
    },
    SetLiveResize {
        ctx_id: u32,
        enabled: bool,
        flags: u32,
    },
    GetGuestRam {
        ctx_id: u32,
    },
    SetSnapshot {
        ctx_id: u32,
        snapshot_dir: PathBuf,
    },
    AddDisk2 {
        ctx_id: u32,
        block_id: String,
        disk_path: String,
        format: DiskFormat,
        read_only: bool,
    },
    SetRootDiskRemount {
        ctx_id: u32,
        device: String,
        fstype: Option<String>,
        options: Option<String>,
    },
    DisableImplicitInit {
        ctx_id: u32,
    },
    SetKernelConsole {
        ctx_id: u32,
        console: String,
    },
    AddSerialConsoleDefault {
        ctx_id: u32,
        input_fd: Option<i32>,
        output_fd: Option<i32>,
    },
    AddVirtioConsoleDefault {
        ctx_id: u32,
        input_fd: Option<i32>,
        output_fd: Option<i32>,
        err_fd: Option<i32>,
    },
}

#[derive(Debug, Default)]
struct MockState {
    next_ctx_id: u32,
    live_contexts: BTreeSet<u32>,
    calls: Vec<KrunCallRecord>,
    injected_errors: BTreeMap<&'static str, i32>,
    unsupported_symbols: BTreeSet<&'static str>,
    configured_ram_mib: BTreeMap<u32, u32>,
    guest_ram_mib: BTreeMap<u32, u64>,
    retained_console_fds: BTreeMap<u32, Vec<OwnedFd>>,
    last_error: Option<String>,
    stopped: Option<std::sync::mpsc::Receiver<()>>,
}

/// Deterministic in-memory mock implementing [`KrunApi`] for host unit tests.
///
/// Records every call, tracks live context IDs to verify zero context leaks,
/// enforces the same NUL-free string boundary as [`DlopenKrunApi`], and allows
/// injecting negative `libkrun` return codes or absent optional symbols.
#[derive(Debug, Default)]
pub struct MockKrunApi {
    state: Mutex<MockState>,
}

impl MockKrunApi {
    /// Create a fresh mock with no calls, no injected errors, and all optional
    /// extension symbols enabled.
    pub fn new() -> Self {
        Self::default()
    }

    /// Configure a `krun_*` symbol to fail with negative status `code`.
    pub fn inject_error(&self, symbol: &'static str, code: i32) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.injected_errors.insert(symbol, code);
    }

    /// Keep the next `krun_start_enter` call running until `stopped`'s sender is dropped,
    /// as a real VM does.
    pub fn run_until_disconnected(&self, stopped: std::sync::mpsc::Receiver<()>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.stopped = Some(stopped);
    }

    /// Remove any injected error for `symbol`.
    pub fn clear_error(&self, symbol: &'static str) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.injected_errors.remove(symbol);
    }

    /// Mark an optional `krun_*` symbol as absent so capability probes return
    /// `false` and direct invocations return [`VmmError::UnsupportedSymbol`].
    pub fn disable_optional_symbol(&self, symbol: &'static str) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.unsupported_symbols.insert(symbol);
    }

    /// Re-enable a previously disabled optional `krun_*` symbol.
    pub fn enable_optional_symbol(&self, symbol: &'static str) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.unsupported_symbols.remove(symbol);
    }

    /// Override the published guest RAM in MiB returned by
    /// [`KrunApi::get_guest_ram_mib`] for `ctx_id`.
    pub fn set_mock_guest_ram_mib(&self, ctx_id: u32, ram_mib: Option<u64>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match ram_mib {
            Some(mib) => {
                state.guest_ram_mib.insert(ctx_id, mib);
            }
            None => {
                state.guest_ram_mib.remove(&ctx_id);
            }
        }
    }

    /// Override the diagnostic string returned by [`KrunApi::get_last_error`].
    pub fn set_mock_last_error(&self, message: Option<String>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.last_error = message;
    }

    /// Return a snapshot of every recorded call in invocation order.
    pub fn calls(&self) -> Vec<KrunCallRecord> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.calls.clone()
    }

    /// Return the set of currently allocated (unfreed) context IDs.
    pub fn live_contexts(&self) -> Vec<u32> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.live_contexts.iter().copied().collect()
    }

    /// Return the number of duplicated console descriptors currently retained
    /// for `ctx_id`.
    pub fn retained_console_fd_count(&self, ctx_id: u32) -> usize {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.retained_console_fds.get(&ctx_id).map_or(0, Vec::len)
    }

    fn is_symbol_supported(&self, symbol: &'static str) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        !state.unsupported_symbols.contains(symbol)
    }

    fn check_supported(state: &MockState, symbol: &'static str) -> Result<(), VmmError> {
        if state.unsupported_symbols.contains(symbol) {
            return Err(VmmError::UnsupportedSymbol { symbol });
        }
        Ok(())
    }

    fn check_injected(state: &MockState, symbol: &'static str) -> Result<(), VmmError> {
        if let Some(&code) = state.injected_errors.get(symbol) {
            return Err(VmmError::KrunCall { symbol, code });
        }
        Ok(())
    }

    fn require_live_ctx(
        state: &MockState,
        symbol: &'static str,
        ctx_id: u32,
    ) -> Result<(), VmmError> {
        if !state.live_contexts.contains(&ctx_id) {
            return Err(VmmError::KrunCall {
                symbol,
                code: -libc::ENOENT,
            });
        }
        Ok(())
    }
}

impl KrunApi for MockKrunApi {
    fn krun_create_ctx(&self) -> Result<u32, VmmError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_injected(&state, "krun_create_ctx")?;
        state.next_ctx_id = state.next_ctx_id.saturating_add(1);
        let ctx_id = state.next_ctx_id;
        state.live_contexts.insert(ctx_id);
        state.calls.push(KrunCallRecord::CreateCtx { ctx_id });
        Ok(ctx_id)
    }

    fn krun_free_ctx(&self, ctx_id: u32) -> Result<(), VmmError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_injected(&state, "krun_free_ctx")?;
        Self::require_live_ctx(&state, "krun_free_ctx", ctx_id)?;
        state.live_contexts.remove(&ctx_id);
        state.configured_ram_mib.remove(&ctx_id);
        state.guest_ram_mib.remove(&ctx_id);
        state.retained_console_fds.remove(&ctx_id);
        state.calls.push(KrunCallRecord::FreeCtx { ctx_id });
        Ok(())
    }

    fn krun_set_vm_config(&self, ctx_id: u32, num_vcpus: u8, ram_mib: u32) -> Result<(), VmmError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_injected(&state, "krun_set_vm_config")?;
        Self::require_live_ctx(&state, "krun_set_vm_config", ctx_id)?;
        state.configured_ram_mib.insert(ctx_id, ram_mib);
        state.calls.push(KrunCallRecord::SetVmConfig {
            ctx_id,
            num_vcpus,
            ram_mib,
        });
        Ok(())
    }

    fn krun_set_root(&self, ctx_id: u32, root_path: &str) -> Result<(), VmmError> {
        let _ = to_c_string("root_path", root_path)?;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_supported(&state, "krun_set_root")?;
        Self::check_injected(&state, "krun_set_root")?;
        Self::require_live_ctx(&state, "krun_set_root", ctx_id)?;
        state.calls.push(KrunCallRecord::SetRoot {
            ctx_id,
            root_path: root_path.to_owned(),
        });
        Ok(())
    }

    fn krun_set_root_disk(&self, ctx_id: u32, disk_path: &str) -> Result<(), VmmError> {
        let _ = to_c_string("disk_path", disk_path)?;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_supported(&state, "krun_set_root_disk")?;
        Self::check_injected(&state, "krun_set_root_disk")?;
        Self::require_live_ctx(&state, "krun_set_root_disk", ctx_id)?;
        state.calls.push(KrunCallRecord::SetRootDisk {
            ctx_id,
            disk_path: disk_path.to_owned(),
        });
        Ok(())
    }

    fn krun_add_disk(
        &self,
        ctx_id: u32,
        block_id: &str,
        disk_path: &str,
        read_only: bool,
    ) -> Result<(), VmmError> {
        let _ = to_c_string("block_id", block_id)?;
        let _ = to_c_string("disk_path", disk_path)?;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_injected(&state, "krun_add_disk")?;
        Self::require_live_ctx(&state, "krun_add_disk", ctx_id)?;
        state.calls.push(KrunCallRecord::AddDisk {
            ctx_id,
            block_id: block_id.to_owned(),
            disk_path: disk_path.to_owned(),
            read_only,
        });
        Ok(())
    }

    fn krun_add_virtiofs(&self, ctx_id: u32, tag: &str, path: &str) -> Result<(), VmmError> {
        let _ = to_c_string("tag", tag)?;
        let _ = to_c_string("path", path)?;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_injected(&state, "krun_add_virtiofs")?;
        Self::require_live_ctx(&state, "krun_add_virtiofs", ctx_id)?;
        state.calls.push(KrunCallRecord::AddVirtiofs {
            ctx_id,
            tag: tag.to_owned(),
            path: path.to_owned(),
        });
        Ok(())
    }

    fn krun_add_vsock_port2(
        &self,
        ctx_id: u32,
        port: u32,
        filepath: &str,
        listen: bool,
    ) -> Result<(), VmmError> {
        let _ = to_c_string("filepath", filepath)?;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_injected(&state, "krun_add_vsock_port2")?;
        Self::require_live_ctx(&state, "krun_add_vsock_port2", ctx_id)?;
        state.calls.push(KrunCallRecord::AddVsockPort2 {
            ctx_id,
            port,
            filepath: filepath.to_owned(),
            listen,
        });
        Ok(())
    }

    fn krun_set_exec(
        &self,
        ctx_id: u32,
        exec_path: &str,
        argv: &[String],
        envp: &[String],
    ) -> Result<(), VmmError> {
        let _ = to_c_string("exec_path", exec_path)?;
        let _ = CStringArray::from_slices("argv", argv)?;
        let _ = CStringArray::from_slices("envp", envp)?;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_injected(&state, "krun_set_exec")?;
        Self::require_live_ctx(&state, "krun_set_exec", ctx_id)?;
        state.calls.push(KrunCallRecord::SetExec {
            ctx_id,
            exec_path: exec_path.to_owned(),
            argv: argv.to_vec(),
            envp: envp.to_vec(),
        });
        Ok(())
    }

    fn krun_set_kernel(
        &self,
        ctx_id: u32,
        kernel_path: &str,
        kernel_format: KernelFormat,
        initramfs: Option<&str>,
        cmdline: Option<&str>,
    ) -> Result<(), VmmError> {
        let _ = to_c_string("kernel_path", kernel_path)?;
        if let Some(value) = initramfs {
            let _ = to_c_string("initramfs", value)?;
        }
        if let Some(value) = cmdline {
            let _ = to_c_string("cmdline", value)?;
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_injected(&state, "krun_set_kernel")?;
        Self::require_live_ctx(&state, "krun_set_kernel", ctx_id)?;
        state.calls.push(KrunCallRecord::SetKernel {
            ctx_id,
            kernel_path: kernel_path.to_owned(),
            kernel_format,
            initramfs: initramfs.map(ToOwned::to_owned),
            cmdline: cmdline.map(ToOwned::to_owned),
        });
        Ok(())
    }

    fn krun_set_workdir(&self, ctx_id: u32, workdir_path: &str) -> Result<(), VmmError> {
        let _ = to_c_string("workdir_path", workdir_path)?;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_injected(&state, "krun_set_workdir")?;
        Self::require_live_ctx(&state, "krun_set_workdir", ctx_id)?;
        state.calls.push(KrunCallRecord::SetWorkdir {
            ctx_id,
            workdir_path: workdir_path.to_owned(),
        });
        Ok(())
    }

    fn krun_set_port_map(&self, ctx_id: u32, port_map: &[String]) -> Result<(), VmmError> {
        let _ = CStringArray::from_slices("port_map", port_map)?;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_injected(&state, "krun_set_port_map")?;
        Self::require_live_ctx(&state, "krun_set_port_map", ctx_id)?;
        state.calls.push(KrunCallRecord::SetPortMap {
            ctx_id,
            port_map: port_map.to_vec(),
        });
        Ok(())
    }

    fn krun_set_rlimits(&self, ctx_id: u32, rlimits: &[String]) -> Result<(), VmmError> {
        let _ = CStringArray::from_slices("rlimits", rlimits)?;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_injected(&state, "krun_set_rlimits")?;
        Self::require_live_ctx(&state, "krun_set_rlimits", ctx_id)?;
        state.calls.push(KrunCallRecord::SetRlimits {
            ctx_id,
            rlimits: rlimits.to_vec(),
        });
        Ok(())
    }

    fn krun_start_enter(&self, ctx_id: u32) -> Result<(), VmmError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_injected(&state, "krun_start_enter")?;
        Self::require_live_ctx(&state, "krun_start_enter", ctx_id)?;
        if let Some(&ram_mib) = state.configured_ram_mib.get(&ctx_id) {
            state
                .guest_ram_mib
                .entry(ctx_id)
                .or_insert_with(|| u64::from(ram_mib));
        }
        state.calls.push(KrunCallRecord::StartEnter { ctx_id });
        let stopped = state.stopped.take();
        drop(state);
        if let Some(stopped) = stopped {
            let _ = stopped.recv();
        }
        Ok(())
    }

    fn krun_set_log_level(&self, level: u32) -> Result<(), VmmError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_injected(&state, "krun_set_log_level")?;
        state.calls.push(KrunCallRecord::SetLogLevel { level });
        Ok(())
    }

    fn supports_control_socket(&self) -> bool {
        self.is_symbol_supported("krun_set_control_socket")
    }

    fn supports_live_resize(&self) -> bool {
        self.is_symbol_supported("krun_set_live_resize")
    }

    fn supports_guest_ram(&self) -> bool {
        self.is_symbol_supported("krun_get_guest_ram")
    }

    fn supports_snapshot(&self) -> bool {
        self.is_symbol_supported("krun_set_snapshot")
    }

    fn supports_set_root(&self) -> bool {
        self.is_symbol_supported("krun_set_root")
    }

    fn supports_add_disk2(&self) -> bool {
        self.is_symbol_supported("krun_add_disk2")
    }

    fn supports_root_disk_remount(&self) -> bool {
        self.is_symbol_supported("krun_set_root_disk_remount")
    }

    fn supports_disable_implicit_init(&self) -> bool {
        self.is_symbol_supported("krun_disable_implicit_init")
    }

    fn supports_kernel_console(&self) -> bool {
        self.is_symbol_supported("krun_set_kernel_console")
    }

    fn supports_serial_console_default(&self) -> bool {
        self.is_symbol_supported("krun_add_serial_console_default")
    }

    fn supports_virtio_console_default(&self) -> bool {
        self.is_symbol_supported("krun_add_virtio_console_default")
    }

    fn set_control_socket(&self, ctx_id: u32, socket_path: &Path) -> Result<(), VmmError> {
        let _ = path_to_c_string("control_socket", socket_path)?;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_supported(&state, "krun_set_control_socket")?;
        Self::check_injected(&state, "krun_set_control_socket")?;
        Self::require_live_ctx(&state, "krun_set_control_socket", ctx_id)?;
        state.calls.push(KrunCallRecord::SetControlSocket {
            ctx_id,
            socket_path: socket_path.to_path_buf(),
        });
        Ok(())
    }

    fn set_live_resize(&self, ctx_id: u32, enabled: bool) -> Result<(), VmmError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_supported(&state, "krun_set_live_resize")?;
        Self::check_injected(&state, "krun_set_live_resize")?;
        Self::require_live_ctx(&state, "krun_set_live_resize", ctx_id)?;
        let flags = if enabled {
            default_live_resize_flags()
        } else {
            0
        };
        state.calls.push(KrunCallRecord::SetLiveResize {
            ctx_id,
            enabled,
            flags,
        });
        Ok(())
    }

    fn get_guest_ram_mib(&self, ctx_id: u32) -> Result<Option<u64>, VmmError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_supported(&state, "krun_get_guest_ram")?;
        Self::check_injected(&state, "krun_get_guest_ram")?;
        Self::require_live_ctx(&state, "krun_get_guest_ram", ctx_id)?;
        state.calls.push(KrunCallRecord::GetGuestRam { ctx_id });
        Ok(state.guest_ram_mib.get(&ctx_id).copied())
    }

    fn set_snapshot(&self, ctx_id: u32, snapshot_dir: &Path) -> Result<(), VmmError> {
        let _ = path_to_c_string("snapshot_dir", snapshot_dir)?;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_supported(&state, "krun_set_snapshot")?;
        Self::check_injected(&state, "krun_set_snapshot")?;
        Self::require_live_ctx(&state, "krun_set_snapshot", ctx_id)?;
        state.calls.push(KrunCallRecord::SetSnapshot {
            ctx_id,
            snapshot_dir: snapshot_dir.to_path_buf(),
        });
        Ok(())
    }

    fn add_disk2(
        &self,
        ctx_id: u32,
        block_id: &str,
        disk_path: &str,
        format: DiskFormat,
        read_only: bool,
    ) -> Result<(), VmmError> {
        let _ = to_c_string("block_id", block_id)?;
        let _ = to_c_string("disk_path", disk_path)?;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_supported(&state, "krun_add_disk2")?;
        Self::check_injected(&state, "krun_add_disk2")?;
        Self::require_live_ctx(&state, "krun_add_disk2", ctx_id)?;
        state.calls.push(KrunCallRecord::AddDisk2 {
            ctx_id,
            block_id: block_id.to_owned(),
            disk_path: disk_path.to_owned(),
            format,
            read_only,
        });
        Ok(())
    }

    fn set_root_disk_remount(
        &self,
        ctx_id: u32,
        device: &str,
        fstype: Option<&str>,
        options: Option<&str>,
    ) -> Result<(), VmmError> {
        let _ = to_c_string("device", device)?;
        if let Some(v) = fstype {
            let _ = to_c_string("fstype", v)?;
        }
        if let Some(v) = options {
            let _ = to_c_string("options", v)?;
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_supported(&state, "krun_set_root_disk_remount")?;
        Self::check_injected(&state, "krun_set_root_disk_remount")?;
        Self::require_live_ctx(&state, "krun_set_root_disk_remount", ctx_id)?;
        state.calls.push(KrunCallRecord::SetRootDiskRemount {
            ctx_id,
            device: device.to_owned(),
            fstype: fstype.map(ToOwned::to_owned),
            options: options.map(ToOwned::to_owned),
        });
        Ok(())
    }

    fn disable_implicit_init(&self, ctx_id: u32) -> Result<(), VmmError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_supported(&state, "krun_disable_implicit_init")?;
        Self::check_injected(&state, "krun_disable_implicit_init")?;
        Self::require_live_ctx(&state, "krun_disable_implicit_init", ctx_id)?;
        state
            .calls
            .push(KrunCallRecord::DisableImplicitInit { ctx_id });
        Ok(())
    }

    fn set_kernel_console(&self, ctx_id: u32, console: &str) -> Result<(), VmmError> {
        let _ = to_c_string("console", console)?;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_supported(&state, "krun_set_kernel_console")?;
        Self::check_injected(&state, "krun_set_kernel_console")?;
        Self::require_live_ctx(&state, "krun_set_kernel_console", ctx_id)?;
        state.calls.push(KrunCallRecord::SetKernelConsole {
            ctx_id,
            console: console.to_owned(),
        });
        Ok(())
    }

    fn add_serial_console_default(
        &self,
        ctx_id: u32,
        input_fd: Option<BorrowedFd<'_>>,
        output_fd: Option<BorrowedFd<'_>>,
    ) -> Result<(), VmmError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_supported(&state, "krun_add_serial_console_default")?;
        Self::check_injected(&state, "krun_add_serial_console_default")?;
        Self::require_live_ctx(&state, "krun_add_serial_console_default", ctx_id)?;
        let owned_in = dup_optional_fd("duplicating serial console input fd", input_fd)?;
        let owned_out = dup_optional_fd("duplicating serial console output fd", output_fd)?;
        let raw_in = owned_in.as_ref().map(AsRawFd::as_raw_fd);
        let raw_out = owned_out.as_ref().map(AsRawFd::as_raw_fd);
        let entry = state.retained_console_fds.entry(ctx_id).or_default();
        if let Some(fd) = owned_in {
            entry.push(fd);
        }
        if let Some(fd) = owned_out {
            entry.push(fd);
        }
        state.calls.push(KrunCallRecord::AddSerialConsoleDefault {
            ctx_id,
            input_fd: raw_in,
            output_fd: raw_out,
        });
        Ok(())
    }

    fn add_virtio_console_default(
        &self,
        ctx_id: u32,
        input_fd: Option<BorrowedFd<'_>>,
        output_fd: Option<BorrowedFd<'_>>,
        err_fd: Option<BorrowedFd<'_>>,
    ) -> Result<(), VmmError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_supported(&state, "krun_add_virtio_console_default")?;
        Self::check_injected(&state, "krun_add_virtio_console_default")?;
        Self::require_live_ctx(&state, "krun_add_virtio_console_default", ctx_id)?;
        let owned_in = dup_optional_fd("duplicating virtio console input fd", input_fd)?;
        let owned_out = dup_optional_fd("duplicating virtio console output fd", output_fd)?;
        let owned_err = dup_optional_fd("duplicating virtio console error fd", err_fd)?;
        let raw_in = owned_in.as_ref().map(AsRawFd::as_raw_fd);
        let raw_out = owned_out.as_ref().map(AsRawFd::as_raw_fd);
        let raw_err = owned_err.as_ref().map(AsRawFd::as_raw_fd);
        let entry = state.retained_console_fds.entry(ctx_id).or_default();
        if let Some(fd) = owned_in {
            entry.push(fd);
        }
        if let Some(fd) = owned_out {
            entry.push(fd);
        }
        if let Some(fd) = owned_err {
            entry.push(fd);
        }
        state.calls.push(KrunCallRecord::AddVirtioConsoleDefault {
            ctx_id,
            input_fd: raw_in,
            output_fd: raw_out,
            err_fd: raw_err,
        });
        Ok(())
    }

    fn supports_add_virtiofs3(&self) -> bool {
        self.is_symbol_supported("krun_add_virtiofs3")
    }

    fn add_virtiofs3(
        &self,
        ctx_id: u32,
        tag: &str,
        path: &str,
        shm_size: u64,
        read_only: bool,
    ) -> Result<(), VmmError> {
        let _ = to_c_string("tag", tag)?;
        let _ = to_c_string("path", path)?;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_supported(&state, "krun_add_virtiofs3")?;
        Self::check_injected(&state, "krun_add_virtiofs3")?;
        Self::require_live_ctx(&state, "krun_add_virtiofs3", ctx_id)?;
        state.calls.push(KrunCallRecord::AddVirtiofs3 {
            ctx_id,
            tag: tag.to_owned(),
            path: path.to_owned(),
            shm_size,
            read_only,
        });
        Ok(())
    }

    fn supports_add_vsock(&self) -> bool {
        self.is_symbol_supported("krun_add_vsock")
    }

    fn add_vsock(&self, ctx_id: u32, tsi_features: u32) -> Result<(), VmmError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_supported(&state, "krun_add_vsock")?;
        Self::check_injected(&state, "krun_add_vsock")?;
        Self::require_live_ctx(&state, "krun_add_vsock", ctx_id)?;
        state.calls.push(KrunCallRecord::AddVsock {
            ctx_id,
            tsi_features,
        });
        Ok(())
    }

    fn supports_egress_policy(&self) -> bool {
        self.is_symbol_supported("krun_set_egress_policy")
    }

    fn set_egress_policy(
        &self,
        ctx_id: u32,
        cidrs: Option<&[String]>,
        egress_hosts: Option<&[String]>,
        dns_resolvers: Option<&[String]>,
    ) -> Result<(), VmmError> {
        if let Some(items) = cidrs {
            let _ = CStringArray::from_slices("egress_policy.cidrs", items)?;
        }
        if let Some(items) = egress_hosts {
            let _ = CStringArray::from_slices("egress_policy.egress_hosts", items)?;
        }
        if let Some(items) = dns_resolvers {
            let _ = CStringArray::from_slices("egress_policy.dns_resolvers", items)?;
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::check_supported(&state, "krun_set_egress_policy")?;
        Self::check_injected(&state, "krun_set_egress_policy")?;
        Self::require_live_ctx(&state, "krun_set_egress_policy", ctx_id)?;
        state.calls.push(KrunCallRecord::SetEgressPolicy {
            ctx_id,
            cidrs: cidrs.map(<[String]>::to_vec),
            egress_hosts: egress_hosts.map(<[String]>::to_vec),
            dns_resolvers: dns_resolvers.map(<[String]>::to_vec),
        });
        Ok(())
    }

    fn get_last_error(&self) -> Option<String> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.unsupported_symbols.contains("krun_get_last_error") {
            return None;
        }
        state.last_error.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_krun_records_calls_and_tracks_live_contexts() {
        let mock = MockKrunApi::new();
        mock.krun_set_log_level(2).unwrap();
        let ctx = mock.krun_create_ctx().unwrap();
        assert_eq!(ctx, 1);
        assert_eq!(mock.live_contexts(), vec![1]);

        mock.krun_set_vm_config(ctx, 2, 2048).unwrap();
        mock.krun_add_disk(ctx, "root", "/tmp/root.img", false)
            .unwrap();
        mock.krun_add_virtiofs(ctx, "workspace", "/tmp/work")
            .unwrap();
        mock.krun_add_vsock_port2(ctx, 5000, "/tmp/agent.sock", true)
            .unwrap();
        mock.krun_set_workdir(ctx, "/").unwrap();
        mock.krun_set_exec(
            ctx,
            "/sbin/hack-vm-agent",
            &["--vsock-port".to_owned(), "5000".to_owned()],
            &["RUST_LOG=info".to_owned()],
        )
        .unwrap();
        mock.krun_free_ctx(ctx).unwrap();

        assert!(mock.live_contexts().is_empty());
        assert_eq!(mock.calls().len(), 9);
    }

    #[test]
    fn mock_krun_optional_elastic_control_and_snapshot_symbols() {
        let mock = MockKrunApi::new();
        assert!(mock.supports_control_socket());
        assert!(mock.supports_live_resize());
        assert!(mock.supports_guest_ram());
        assert!(mock.supports_snapshot());

        let ctx = mock.krun_create_ctx().unwrap();
        mock.krun_set_vm_config(ctx, 2, 2048).unwrap();
        mock.set_control_socket(ctx, Path::new("/tmp/hack-ctrl.sock"))
            .unwrap();
        mock.set_live_resize(ctx, true).unwrap();
        mock.set_snapshot(ctx, Path::new("/tmp/hack-snap")).unwrap();

        // Before krun_start_enter, guest RAM mapping is not yet published.
        assert_eq!(mock.get_guest_ram_mib(ctx).unwrap(), None);

        // Once entered, guest RAM mapping publishes configured RAM size.
        mock.krun_start_enter(ctx).unwrap();
        assert_eq!(mock.get_guest_ram_mib(ctx).unwrap(), Some(2048));

        // Disabling an optional symbol surfaces UnsupportedSymbol cleanly.
        mock.disable_optional_symbol("krun_set_live_resize");
        assert!(!mock.supports_live_resize());
        let err = mock.set_live_resize(ctx, false).unwrap_err();
        assert!(matches!(
            err,
            VmmError::UnsupportedSymbol {
                symbol: "krun_set_live_resize"
            }
        ));

        mock.disable_optional_symbol("krun_set_control_socket");
        assert!(!mock.supports_control_socket());
        let err = mock
            .set_control_socket(ctx, Path::new("/tmp/ctrl2.sock"))
            .unwrap_err();
        assert!(matches!(
            err,
            VmmError::UnsupportedSymbol {
                symbol: "krun_set_control_socket"
            }
        ));

        mock.disable_optional_symbol("krun_get_guest_ram");
        assert!(!mock.supports_guest_ram());
        let err = mock.get_guest_ram_mib(ctx).unwrap_err();
        assert!(matches!(
            err,
            VmmError::UnsupportedSymbol {
                symbol: "krun_get_guest_ram"
            }
        ));

        mock.disable_optional_symbol("krun_set_snapshot");
        assert!(!mock.supports_snapshot());
        let err = mock.set_snapshot(ctx, Path::new("/tmp/snap2")).unwrap_err();
        assert!(matches!(
            err,
            VmmError::UnsupportedSymbol {
                symbol: "krun_set_snapshot"
            }
        ));

        let calls = mock.calls();
        assert!(calls.contains(&KrunCallRecord::SetControlSocket {
            ctx_id: ctx,
            socket_path: PathBuf::from("/tmp/hack-ctrl.sock"),
        }));
        assert!(calls.contains(&KrunCallRecord::SetLiveResize {
            ctx_id: ctx,
            enabled: true,
            flags: default_live_resize_flags(),
        }));
        assert!(calls.contains(&KrunCallRecord::SetSnapshot {
            ctx_id: ctx,
            snapshot_dir: PathBuf::from("/tmp/hack-snap"),
        }));
        assert!(calls.contains(&KrunCallRecord::GetGuestRam { ctx_id: ctx }));

        mock.krun_free_ctx(ctx).unwrap();
    }

    #[test]
    fn guest_ram_region_summation_handles_split_regions() {
        let two_gib = 2u64 * 1024 * 1024 * 1024;
        let one_gib = 1024u64 * 1024 * 1024;
        // Two triples: (gpa_start, host_va, len)
        let regions = [
            0x8000_0000,
            0x1_0000_0000,
            two_gib,
            0x1_0000_0000,
            0x2_0000_0000,
            one_gib,
        ];
        let total = sum_guest_ram_region_lengths(&regions, 2);
        assert_eq!(total / (1024 * 1024), 3072);
    }

    #[test]
    fn mock_krun_rejects_interior_nul_bytes() {
        let mock = MockKrunApi::new();
        let ctx = mock.krun_create_ctx().unwrap();
        let err = mock
            .krun_add_virtiofs(ctx, "bad\0tag", "/tmp/work")
            .unwrap_err();
        assert!(matches!(err, VmmError::InteriorNul { field: "tag" }));
        let err = mock
            .krun_set_exec(ctx, "/sbin/init", &["a\0b".to_owned()], &[])
            .unwrap_err();
        assert!(matches!(err, VmmError::InteriorNul { field: "argv" }));
        let err = mock
            .set_control_socket(ctx, Path::new("/tmp/bad\0ctrl.sock"))
            .unwrap_err();
        assert!(matches!(
            err,
            VmmError::InteriorNul {
                field: "control_socket"
            }
        ));
    }

    #[test]
    fn mock_krun_error_injection_returns_krun_call_error() {
        let mock = MockKrunApi::new();
        let ctx = mock.krun_create_ctx().unwrap();
        mock.inject_error("krun_add_disk", -libc::EINVAL);

        let err = mock
            .krun_add_disk(ctx, "data", "/tmp/data.img", false)
            .unwrap_err();
        assert!(matches!(
            err,
            VmmError::KrunCall {
                symbol: "krun_add_disk",
                code
            } if code == -libc::EINVAL
        ));

        mock.clear_error("krun_add_disk");
        mock.krun_add_disk(ctx, "data", "/tmp/data.img", false)
            .unwrap();
    }

    #[test]
    fn dlopen_missing_library_returns_library_load_error() {
        let err = DlopenKrunApi::load("/nonexistent/hack-vmm/libkrun.dylib")
            .expect_err("missing library must fail");
        assert!(matches!(err, VmmError::LibraryLoad { .. }));

        let empty_err = DlopenKrunApi::inspect_library("").expect_err("empty path must fail");
        assert!(matches!(
            empty_err,
            VmmError::InvalidInput {
                field: "libkrun_path",
                ..
            }
        ));
    }

    #[test]
    fn c_string_array_is_null_terminated() {
        let arr = CStringArray::from_slices("argv", &["one".to_owned(), "two".to_owned()]).unwrap();
        assert_eq!(arr.ptrs.len(), 3);
        assert!(!arr.ptrs[0].is_null());
        assert!(!arr.ptrs[1].is_null());
        assert!(arr.ptrs[2].is_null());
    }

    #[test]
    fn mock_krun_optional_disk2_init_console_and_last_error() {
        use std::os::fd::AsFd;

        let mock = MockKrunApi::new();
        assert!(mock.supports_set_root());
        assert!(mock.supports_add_disk2());
        assert!(mock.supports_root_disk_remount());
        assert!(mock.supports_disable_implicit_init());
        assert!(mock.supports_kernel_console());
        assert!(mock.supports_serial_console_default());
        assert!(mock.supports_virtio_console_default());

        let ctx = mock.krun_create_ctx().unwrap();
        let devnull_in = std::fs::File::open("/dev/null").expect("open /dev/null");
        let devnull_out = std::fs::File::open("/dev/null").expect("open /dev/null");
        let devnull_err = std::fs::File::open("/dev/null").expect("open /dev/null");
        mock.add_disk2(ctx, "erofs0", "/tmp/layer.erofs", DiskFormat::Raw, true)
            .unwrap();
        mock.set_root_disk_remount(ctx, "/dev/vda", Some("erofs"), Some("ro"))
            .unwrap();
        mock.disable_implicit_init(ctx).unwrap();
        mock.set_kernel_console(ctx, "hvc0").unwrap();
        mock.add_serial_console_default(ctx, Some(devnull_in.as_fd()), Some(devnull_out.as_fd()))
            .unwrap();
        mock.add_virtio_console_default(
            ctx,
            Some(devnull_in.as_fd()),
            Some(devnull_out.as_fd()),
            Some(devnull_err.as_fd()),
        )
        .unwrap();
        assert_eq!(mock.retained_console_fd_count(ctx), 5);

        mock.set_mock_last_error(Some("hvf entitlement missing".to_owned()));
        assert_eq!(
            mock.get_last_error().as_deref(),
            Some("hvf entitlement missing")
        );

        mock.disable_optional_symbol("krun_disable_implicit_init");
        assert!(!mock.supports_disable_implicit_init());
        let err = mock.disable_implicit_init(ctx).unwrap_err();
        assert!(matches!(
            err,
            VmmError::UnsupportedSymbol {
                symbol: "krun_disable_implicit_init"
            }
        ));

        mock.disable_optional_symbol("krun_add_disk2");
        assert!(!mock.supports_add_disk2());
        assert!(matches!(
            mock.add_disk2(ctx, "d", "/tmp/d", DiskFormat::Qcow2, false),
            Err(VmmError::UnsupportedSymbol {
                symbol: "krun_add_disk2"
            })
        ));

        mock.disable_optional_symbol("krun_get_last_error");
        assert_eq!(mock.get_last_error(), None);

        let calls = mock.calls();
        assert!(calls.contains(&KrunCallRecord::AddDisk2 {
            ctx_id: ctx,
            block_id: "erofs0".to_owned(),
            disk_path: "/tmp/layer.erofs".to_owned(),
            format: DiskFormat::Raw,
            read_only: true,
        }));
        assert!(calls.contains(&KrunCallRecord::DisableImplicitInit { ctx_id: ctx }));
        assert!(calls.iter().any(|c| matches!(
            c,
            KrunCallRecord::AddVirtioConsoleDefault {
                ctx_id: c_id,
                input_fd: Some(_),
                output_fd: Some(_),
                err_fd: Some(_),
            } if *c_id == ctx
        )));

        mock.krun_free_ctx(ctx).unwrap();
        assert_eq!(mock.retained_console_fd_count(ctx), 0);
    }

    #[test]
    fn console_registration_retains_duplicated_fds_until_context_freed() {
        use std::{
            io::Read,
            os::{fd::AsFd, unix::net::UnixStream},
        };

        let mock = MockKrunApi::new();
        let ctx = mock.krun_create_ctx().unwrap();

        // A parallel test can reuse a descriptor number the moment it closes.
        // Observe each original socket's lifetime through its own peer instead.
        let (mut input_peer, mut output_peer);
        let caller_in_raw: i32;
        let caller_out_raw: i32;
        {
            let (in_file, input) = UnixStream::pair().unwrap();
            let (out_file, output) = UnixStream::pair().unwrap();
            (input_peer, output_peer) = (input, output);
            caller_in_raw = in_file.as_raw_fd();
            caller_out_raw = out_file.as_raw_fd();
            mock.add_virtio_console_default(
                ctx,
                Some(in_file.as_fd()),
                Some(out_file.as_fd()),
                None,
            )
            .unwrap();
        }
        // Caller files are now dropped and closed; verify retained duplicates stay open.
        assert_eq!(mock.retained_console_fd_count(ctx), 2);
        let (dup_in, dup_out) = mock
            .calls()
            .into_iter()
            .find_map(|c| match c {
                KrunCallRecord::AddVirtioConsoleDefault {
                    ctx_id,
                    input_fd: Some(in_fd),
                    output_fd: Some(out_fd),
                    err_fd: None,
                } if ctx_id == ctx => Some((in_fd, out_fd)),
                _ => None,
            })
            .expect("recorded virtio console registration");
        assert_ne!(dup_in, caller_in_raw);
        assert_ne!(dup_out, caller_out_raw);

        // SAFETY: `fcntl(F_GETFD)` queries descriptor validity without mutating state.
        assert!(
            unsafe { libc::fcntl(dup_in, libc::F_GETFD) } >= 0,
            "retained duplicated input fd must remain open after caller drops File"
        );
        // SAFETY: `fcntl(F_GETFD)` queries descriptor validity without mutating state.
        assert!(
            unsafe { libc::fcntl(dup_out, libc::F_GETFD) } >= 0,
            "retained duplicated output fd must remain open after caller drops File"
        );

        // Failed console registration must not retain any additional fds.
        mock.inject_error("krun_add_serial_console_default", -libc::EINVAL);
        let extra = std::fs::File::open("/dev/null").expect("open /dev/null");
        assert!(
            mock.add_serial_console_default(ctx, Some(extra.as_fd()), None)
                .is_err()
        );
        assert_eq!(mock.retained_console_fd_count(ctx), 2);
        mock.clear_error("krun_add_serial_console_default");

        for peer in [&mut input_peer, &mut output_peer] {
            peer.set_nonblocking(true).unwrap();
            assert_eq!(
                peer.read(&mut [0]).unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
            peer.set_nonblocking(false).unwrap();
            peer.set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
        }
        mock.krun_free_ctx(ctx).unwrap();
        assert_eq!(mock.retained_console_fd_count(ctx), 0);
        assert_eq!(input_peer.read(&mut [0]).unwrap(), 0);
        assert_eq!(output_peer.read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn mock_krun_api_supports_optional_add_virtiofs3() {
        let mock = MockKrunApi::new();
        assert!(OPTIONAL_SYMBOLS.contains(&"krun_add_virtiofs3"));
        assert!(mock.supports_add_virtiofs3());

        let ctx = mock.krun_create_ctx().unwrap();
        mock.add_virtiofs3(ctx, "rosetta", "/mnt/rosetta", 0, true)
            .expect("add_virtiofs3 succeeds when supported");
        assert!(mock.calls().contains(&KrunCallRecord::AddVirtiofs3 {
            ctx_id: ctx,
            tag: "rosetta".to_owned(),
            path: "/mnt/rosetta".to_owned(),
            shm_size: 0,
            read_only: true,
        }));

        // Interior NUL is rejected before touching FFI.
        assert!(matches!(
            mock.add_virtiofs3(ctx, "bad\0tag", "/mnt/rosetta", 0, true),
            Err(VmmError::InteriorNul { field: "tag" })
        ));

        mock.disable_optional_symbol("krun_add_virtiofs3");
        assert!(!mock.supports_add_virtiofs3());
        assert!(matches!(
            mock.add_virtiofs3(ctx, "rosetta", "/mnt/rosetta", 0, true),
            Err(VmmError::UnsupportedSymbol {
                symbol: "krun_add_virtiofs3"
            })
        ));
        mock.krun_free_ctx(ctx).unwrap();
    }
}
