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
    "krun_add_vsock_port",
    "krun_set_env",
    "krun_get_max_vcpus",
    "krun_get_shutdown_eventfd",
    "krun_set_live_resize",
    "krun_set_control_socket",
    "krun_get_guest_ram",
    "krun_disable_implicit_init",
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
}

/// Convert a Rust string slice into a NUL-free [`CString`] with contextual error.
pub(crate) fn to_c_string(field: &'static str, value: &str) -> Result<CString, VmmError> {
    CString::new(value).map_err(|_| VmmError::InteriorNul { field })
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

impl DlHandle {
    fn open(path: &Path) -> Result<Self, VmmError> {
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

        // SAFETY: `dlerror` clears any stale error string, `c_path` is a valid
        // NUL-terminated string, and `RTLD_NOW | RTLD_LOCAL` avoids mutating
        // the global symbol namespace.
        let handle = unsafe {
            let _ = libc::dlerror();
            libc::dlopen(c_path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL)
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
/// All required symbols are validated at [`Self::load`] time. The underlying
/// library handle is closed automatically when this struct is dropped.
pub struct DlopenKrunApi {
    _handle: DlHandle,
    library_path: PathBuf,
    inspection: AbiInspection,
    f_create_ctx: KrunCreateCtxFn,
    f_free_ctx: KrunFreeCtxFn,
    f_set_vm_config: KrunSetVmConfigFn,
    f_set_root: Option<KrunSetRootFn>,
    f_set_root_disk: Option<KrunSetRootDiskFn>,
    f_add_disk: KrunAddDiskFn,
    f_add_virtiofs: KrunAddVirtiofsFn,
    f_add_vsock_port2: KrunAddVsockPort2Fn,
    f_set_exec: KrunSetExecFn,
    f_set_kernel: KrunSetKernelFn,
    f_set_workdir: KrunSetWorkdirFn,
    f_set_port_map: KrunSetPortMapFn,
    f_set_rlimits: KrunSetRlimitsFn,
    f_start_enter: KrunStartEnterFn,
    f_set_log_level: KrunSetLogLevelFn,
}

impl DlopenKrunApi {
    /// Load `libkrun` from `path`, validating that all required `krun_*`
    /// symbols are exported before returning.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, VmmError> {
        let path = path.as_ref();
        let handle = DlHandle::open(path)?;
        let inspection = handle.inspect(path)?;

        // SAFETY: Every signature below matches the exact C prototype in
        // upstream `libkrun.h` and Hack's patched `libkrun.dylib`.
        let (
            f_create_ctx,
            f_free_ctx,
            f_set_vm_config,
            f_set_root,
            f_set_root_disk,
            f_add_disk,
            f_add_virtiofs,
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
                resolve_required::<KrunAddVirtiofsFn>(&handle, "krun_add_virtiofs")?,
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

        Ok(Self {
            _handle: handle,
            library_path: path.to_path_buf(),
            inspection,
            f_create_ctx,
            f_free_ctx,
            f_set_vm_config,
            f_set_root,
            f_set_root_disk,
            f_add_disk,
            f_add_virtiofs,
            f_add_vsock_port2,
            f_set_exec,
            f_set_kernel,
            f_set_workdir,
            f_set_port_map,
            f_set_rlimits,
            f_start_enter,
            f_set_log_level,
        })
    }

    /// Inspect a `libkrun` shared library's exported symbols without creating a
    /// VM context or failing early when required symbols are missing.
    pub fn inspect_library(path: impl AsRef<Path>) -> Result<AbiInspection, VmmError> {
        let path = path.as_ref();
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
        check_krun_rc("krun_free_ctx", rc)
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
}

#[derive(Debug, Default)]
struct MockState {
    next_ctx_id: u32,
    live_contexts: BTreeSet<u32>,
    calls: Vec<KrunCallRecord>,
    injected_errors: BTreeMap<&'static str, i32>,
}

/// Deterministic in-memory mock implementing [`KrunApi`] for host unit tests.
///
/// Records every call, tracks live context IDs to verify zero context leaks,
/// enforces the same NUL-free string boundary as [`DlopenKrunApi`], and allows
/// injecting negative `libkrun` return codes per symbol.
#[derive(Debug, Default)]
pub struct MockKrunApi {
    state: Mutex<MockState>,
}

impl MockKrunApi {
    /// Create a fresh mock with no calls and no injected errors.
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

    /// Remove any injected error for `symbol`.
    pub fn clear_error(&self, symbol: &'static str) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.injected_errors.remove(symbol);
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
        state.calls.push(KrunCallRecord::StartEnter { ctx_id });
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
}
