//! Narrow preflight for documented Unix Docker CLI plugin discovery.
//! Keep the selected endpoint and project only plugin paths and the context name
//! into private discovery when a vendor image is pinned or a plugin refused.

use std::io::Read;
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::path::{Path, PathBuf};

use crate::{runner::CliRunner, source::trusted_tool_path};

pub(crate) struct Discovery {
    pub config_dir: Option<PathBuf>,
    pub unsupported_extra_selector: bool,
    pub system_dirs: Vec<PathBuf>,
    /// `DOCKER_HOST` and `DOCKER_CONTEXT` as the runner passes them on.
    pub docker_host: Option<String>,
    pub context: Option<String>,
}

impl Discovery {
    pub fn from_runner(runner: &CliRunner) -> Self {
        let config_dir = runner
            .env_value("DOCKER_CONFIG")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                runner
                    .env_value("HOME")
                    .filter(|p| !p.is_empty())
                    .map(|p| PathBuf::from(p).join(".docker"))
            });
        let text = |key| {
            runner
                .env_value(key)
                .and_then(|v| v.into_string().ok())
                .filter(|v| !v.is_empty())
        };
        Self {
            docker_host: text("DOCKER_HOST"),
            context: text("DOCKER_CONTEXT"),
            config_dir,
            // This selector's encoding/precedence is not part of the Unix
            // configfile contract below. Do not guess or silently ignore it.
            unsupported_extra_selector: runner
                .env_value("DOCKER_CLI_PLUGIN_EXTRA_DIRS")
                .is_some_and(|v| !v.is_empty()),
            // docker/cli cli-plugins/manager/manager_unix.go (standard Unix
            // builds). Custom discovery requires a separate qualified adapter.
            system_dirs: [
                "/usr/local/lib/docker/cli-plugins",
                "/usr/local/libexec/docker/cli-plugins",
                "/usr/lib/docker/cli-plugins",
                "/usr/libexec/docker/cli-plugins",
            ]
            .map(PathBuf::from)
            .to_vec(),
        }
    }
}

#[derive(Default, serde::Deserialize)]
struct PluginConfig {
    #[serde(default, rename = "cliPluginsExtraDirs")]
    extra_dirs: Option<Vec<PathBuf>>,
    #[serde(default, rename = "currentContext")]
    current_context: Option<String>,
}

/// Doctor's automatic `docker info` must reach only a local Unix socket: an
/// SSH or TCP endpoint makes Docker start other programs (for example `ssh`
/// and its configured helpers) that these checks do not inspect.
fn local_endpoint(
    discovery: &Discovery,
    config: &Path,
    configured: Option<&str>,
) -> Result<(), &'static str> {
    const REMOTE: &str =
        "Docker is set to a remote endpoint; Doctor's automatic checks only use a local socket";
    if let Some(host) = &discovery.docker_host
        && !host.starts_with("unix://")
    {
        return Err(REMOTE);
    }
    let Some(name) = discovery
        .context
        .as_deref()
        .or(configured)
        .filter(|name| *name != "default")
    else {
        return Ok(());
    };
    #[derive(serde::Deserialize)]
    struct Meta {
        #[serde(rename = "Name")]
        name: String,
        #[serde(rename = "Endpoints", default)]
        endpoints: std::collections::BTreeMap<String, Endpoint>,
    }
    #[derive(serde::Deserialize)]
    struct Endpoint {
        #[serde(rename = "Host", default)]
        host: Option<String>,
    }
    const UNKNOWN: &str =
        "The selected Docker context's endpoint is unknown; Docker was not invoked";
    // Docker loads exactly contexts/meta/<sha256(name)>/meta.json.
    let digest = <sha2::Sha256 as sha2::Digest>::digest(name.as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let dir = config.join("contexts/meta").join(hex);
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    if trusted_tool_path(&dir, uid, true).is_none() {
        return Err(UNKNOWN);
    }
    // No symlink and no blocking open: a FIFO or device must not hang Doctor.
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(dir.join("meta.json"))
            .map_err(|_| UNKNOWN)?
    };
    let meta = file.metadata().map_err(|_| UNKNOWN)?;
    // The ACL check is by path; the opened descriptor must still be that path's
    // file (same device and inode), so a swap in between is refused.
    let same_file = std::fs::symlink_metadata(dir.join("meta.json"))
        .is_ok_and(|path| path.dev() == meta.dev() && path.ino() == meta.ino());
    if !meta.is_file()
        || (meta.uid() != uid && meta.uid() != 0)
        || meta.mode() & 0o022 != 0
        || meta.len() > 64 * 1024
        || !same_file
        || !crate::doctor_acl::controlled(&dir.join("meta.json"))
    {
        return Err(UNKNOWN);
    }
    let meta: Meta = serde_json::from_reader(std::io::BufReader::new(file).take(64 * 1024))
        .map_err(|_| UNKNOWN)?;
    if meta.name != name {
        return Err(UNKNOWN);
    }
    match meta.endpoints.get("docker").and_then(|e| e.host.as_deref()) {
        Some(host) if host.starts_with("unix://") => Ok(()),
        Some(_) => Err(REMOTE),
        None => Err(UNKNOWN),
    }
}

// Unlike private PATH wrappers, Docker later resolves the original names.
// Check original prefixes AND every lexical link target, not only realpath:
// an attacker must not be able to replace an intermediate alias afterward.
pub(crate) fn guarded_names(
    path: &Path,
    uid: u32,
    links_left: &mut usize,
    as_ancestor: bool,
) -> bool {
    guarded_names_with(path, uid, links_left, as_ancestor, |_, _| false)
}

pub(crate) fn guarded_names_with(
    path: &Path,
    uid: u32,
    links_left: &mut usize,
    as_ancestor: bool,
    writable_dir: impl Fn(&Path, &std::fs::Metadata) -> bool + Copy,
) -> bool {
    if !path.is_absolute() {
        return false;
    }
    for (index, component) in path.ancestors().enumerate() {
        let Ok(meta) = std::fs::symlink_metadata(component) else {
            return false;
        };
        if (meta.uid() != uid && meta.uid() != 0) || !crate::doctor_acl::controlled(component) {
            return false;
        }
        if meta.file_type().is_symlink() {
            if *links_left == 0 {
                return false;
            }
            *links_left -= 1;
            let Ok(target) = std::fs::read_link(component) else {
                return false;
            };
            let target = if target.is_absolute() {
                target
            } else {
                let Some(parent) = component.parent() else {
                    return false;
                };
                parent.join(target)
            };
            if !guarded_names_with(
                &target,
                uid,
                links_left,
                as_ancestor || index > 0,
                writable_dir,
            ) {
                return false;
            }
        } else {
            let sticky_root = (index > 0 || as_ancestor)
                && meta.is_dir()
                && meta.uid() == 0
                && meta.mode() & 0o1000 != 0;
            let allowed_dir = ((index > 0 || as_ancestor) && writable_dir(component, &meta))
                || crate::source::admin_group_dir(&meta);
            if (index > 0 && !meta.is_dir())
                || (meta.mode() & 0o022 != 0 && !sticky_root && !allowed_dir)
            {
                return false;
            }
        }
    }
    true
}

/// The `PATH` entries that are directories no other user can change.
pub(crate) fn controlled_path_entries(path: &str) -> Vec<&str> {
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    path.split(':')
        .filter(|entry| guarded_dir(Path::new(entry), uid).is_some_and(|real| real.is_dir()))
        .collect()
}

fn guarded_dir(path: &Path, uid: u32) -> Option<PathBuf> {
    if !guarded_names(path, uid, &mut 64, false) {
        return None;
    }
    trusted_tool_path(path, uid, true)
}

/// Missing candidates are proven absent only below a protected existing
/// ancestor. A dangling link, unreadable path or writable ancestor is unknown.
fn present(path: &Path, uid: u32) -> Result<bool, &'static str> {
    if !path.is_absolute() {
        return Err("relative Docker plugin discovery is unsupported");
    }
    let mut current = path;
    loop {
        match std::fs::symlink_metadata(current) {
            Ok(_) if current == path => return Ok(true),
            Ok(_) => {
                return guarded_dir(current, uid)
                    .map(|_| false)
                    .ok_or("Docker plugin absence cannot be proven below an untrusted ancestor");
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                current = current
                    .parent()
                    .ok_or("Docker plugin ancestry is unknown")?;
            }
            Err(_) => return Err("Docker plugin discovery is unreadable"),
        }
    }
}

fn config_file(path: &Path, uid: u32) -> Result<PluginConfig, &'static str> {
    if !present(path, uid)? {
        return Ok(PluginConfig::default());
    }
    let real = std::fs::canonicalize(path).map_err(|_| "Docker plugin config target is unknown")?;
    let meta =
        std::fs::metadata(&real).map_err(|_| "Docker plugin config metadata is unreadable")?;
    if !guarded_names(path, uid, &mut 64, false)
        || !meta.is_file()
        || (meta.uid() != uid && meta.uid() != 0)
        || meta.mode() & 0o022 != 0
        || real
            .parent()
            .and_then(|p| trusted_tool_path(p, uid, true))
            .is_none()
    {
        return Err("Docker plugin config is not owner-controlled");
    }
    const MAX_CONFIG: u64 = 1024 * 1024;
    if meta.len() > MAX_CONFIG {
        return Err("Docker plugin config exceeds the validation bound");
    }
    let file = std::fs::File::open(real).map_err(|_| "Docker plugin config is unreadable")?;
    // Streaming serde ignores all fields other than this public path list;
    // never retain/log/copy auths, credential helper values or context contents.
    serde_json::from_reader(std::io::BufReader::new(file).take(MAX_CONFIG + 1))
        .map_err(|_| "Docker plugin config is invalid or unsupported")
}

/// Compose Doctor resolves Mutagen before PATH. Validate that fixed override
/// or managed candidate without changing its selection or reading its contents.
fn helper_selector(runner: &CliRunner, key: &str) -> Result<Option<String>, &'static str> {
    runner
        .env_value(key)
        .map(|v| {
            v.into_string()
                .map(|v| v.trim().to_owned())
                .map_err(|_| "Doctor helper selector is not UTF-8")
        })
        .transpose()
        .map(|v| v.filter(|v| !v.is_empty()))
}

pub(crate) fn validate_mutagen(runner: &CliRunner) -> Result<(), &'static str> {
    let candidate = if let Some(path) = helper_selector(runner, "HACK_MUTAGEN_PATH")? {
        PathBuf::from(path)
    } else {
        let home = if let Some(path) = helper_selector(runner, "HACK_HOME")? {
            PathBuf::from(path)
        } else {
            PathBuf::from(helper_selector(runner, "HOME")?.ok_or("Doctor helper home is unknown")?)
                .join(".hack")
        };
        home.join("bin/mutagen")
    };
    if !candidate.is_absolute() {
        return Err("relative Doctor Mutagen helper selection is unsupported");
    }
    let uid = unsafe { libc::getuid() };
    // The CLI executes this helper directly, so its #! interpreter must pass
    // the same rule as PATH tools.
    if present(&candidate, uid)?
        && trusted_tool_path(&candidate, uid, false)
            // The CLI runs the helper under Doctor's private wrapper PATH.
            .is_none_or(|real| !crate::source::trusted_interpreter(&real, uid, 4, true))
    {
        return Err("Doctor absolute helper or its ancestors/ACLs are untrusted");
    }
    Ok(())
}

fn companion_ok(path: &Path, why: &'static str) -> Result<bool, &'static str> {
    let uid = unsafe { libc::getuid() };
    if !present(path, uid)? {
        return Ok(false);
    }
    trusted_tool_path(path, uid, false)
        .filter(|real| crate::source::trusted_interpreter(real, uid, 4, false))
        .map(|_| true)
        .ok_or(why)
}

pub(crate) fn companion_dirs(runner: &CliRunner) -> Vec<PathBuf> {
    // Companions the CLI takes from beside its own executable
    // (`process.execPath`). For a compiled CLI that is the CLI's directory,
    // canonical or as given. A `#!` launcher's eventual executable is not
    // knowable here (see the README's Doctor limits).
    runner
        .program_path()
        .and_then(|program| {
            let real = std::fs::canonicalize(&program).ok()?;
            let mut head = [0_u8; 2];
            let launcher = std::fs::File::open(&real)
                .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut head))
                .map_or(true, |()| head == *b"#!");
            (!launcher).then(|| {
                [real.parent(), program.parent()]
                    .into_iter()
                    .flatten()
                    .map(Path::to_path_buf)
                    .collect()
            })
        })
        .unwrap_or_default()
}

pub(crate) fn validate_supervisor(compiled_dirs: &[PathBuf]) -> Result<(), &'static str> {
    for dir in compiled_dirs {
        companion_ok(
            &dir.join("hack-lifecycle-supervisor"),
            "Lifecycle supervisor binary or its ancestors/ACLs are untrusted",
        )?;
    }
    Ok(())
}

pub(crate) fn validate_native(
    runner: &CliRunner,
    compiled_dirs: &[PathBuf],
) -> Result<NativePin, &'static str> {
    const NATIVE_UNTRUSTED: &str = "Native runtime binary or its ancestors/ACLs are untrusted";
    if let Some(native) = helper_selector(runner, "HACK_NATIVE_BINARY")? {
        let native = PathBuf::from(native);
        if !native.is_absolute() {
            return Err("relative native runtime selection is unsupported");
        }
        companion_ok(&native, NATIVE_UNTRUSTED)?;
        return Ok(NativePin::Selected);
    }
    // Unset: the CLI falls back to `hack-native` beside its own executable.
    // A `#!` launcher or unresolvable program gets an absent private pin
    // instead of letting the CLI search.
    if compiled_dirs.is_empty() {
        return Ok(NativePin::Unavailable);
    }
    let mut found = None;
    for dir in compiled_dirs {
        let candidate = dir.join("hack-native");
        if companion_ok(&candidate, NATIVE_UNTRUSTED)? && found.is_none() {
            found = Some(candidate);
        }
    }
    Ok(found.map_or(NativePin::Absent, NativePin::Adjacent))
}

#[cfg(test)]
pub(crate) fn validate_helpers(runner: &CliRunner) -> Result<NativePin, &'static str> {
    let dirs = companion_dirs(runner);
    validate_mutagen(runner)?;
    validate_supervisor(&dirs)?;
    validate_native(runner, &dirs)
}

/// Relative to the private wrapper directory; see [`NativePin::apply`].
pub(crate) const UNAVAILABLE_NATIVE: &str = "native-unavailable/hack-native";

/// The native runtime selection Doctor's runs use when `HACK_NATIVE_BINARY`
/// is unset. Every variant has been checked; [`NativePin::apply`] keeps the
/// CLI from choosing anything else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NativePin {
    /// `HACK_NATIVE_BINARY` was set and checked; the CLI uses it as is.
    Selected,
    /// A checked `hack-native` beside the CLI executable; pinned by path.
    Adjacent(PathBuf),
    /// No `hack-native` beside the CLI, and its absence is protected by
    /// owner-controlled ancestry; the CLI's own fallback finds nothing.
    Absent,
    /// The CLI's fallback location cannot be known (a `#!` launcher or an
    /// unresolvable program); a path that cannot exist is pinned.
    Unavailable,
}

impl NativePin {
    /// `private_dir` must be Doctor's private wrapper directory, which only
    /// this user can write. The wrapper scan creates only regular files there
    /// (named after PATH tools), so a path one level below any entry name can
    /// never exist: the unavailable pin stays absent even if a PATH tool is
    /// named like its first component.
    pub(crate) fn apply(&self, runner: CliRunner, private_dir: &Path) -> CliRunner {
        match self {
            Self::Selected | Self::Absent => runner,
            Self::Adjacent(path) => match path.to_str() {
                Some(path) => runner.with_env("HACK_NATIVE_BINARY", path),
                None => Self::Unavailable.apply(runner, private_dir),
            },
            Self::Unavailable => match private_dir.join(UNAVAILABLE_NATIVE).to_str() {
                Some(path) => runner.with_env("HACK_NATIVE_BINARY", path),
                // The wrapper PATH is required to be UTF-8 before this runs.
                None => runner,
            },
        }
    }
}

#[derive(Default, Debug)]
pub(crate) struct Plugins {
    pub config: Option<PathBuf>,
    pub refused: std::collections::BTreeMap<String, String>,
}

pub(crate) fn prepare(discovery: &Discovery, private: &Path) -> Result<Plugins, String> {
    prepare_with(
        discovery,
        private,
        crate::signed_docker::plugin_dir,
        crate::signed_docker::plugin_pinner(),
    )
}

pub(crate) fn prepare_with(
    discovery: &Discovery,
    private: &Path,
    vendor_dir: impl Fn(&Path, u32) -> Option<PathBuf>,
    pin_plugin: impl Fn(&Path, u32, &Path) -> Option<Result<(), &'static str>>,
) -> Result<Plugins, String> {
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    if discovery.unsupported_extra_selector {
        return Err(
            "DOCKER_CLI_PLUGIN_EXTRA_DIRS discovery is unsupported; remove this selector and check again".into(),
        );
    }
    let config = discovery
        .config_dir
        .as_ref()
        .ok_or("Docker config selection is unknown")?;
    if present(config, uid)? && guarded_dir(config, uid).is_none() {
        return Err(format!(
            "Docker config {} is not owner-controlled. Correct its ownership and permissions, then check again",
            config.display()
        ));
    }
    let parsed = config_file(&config.join("config.json"), uid)?;
    local_endpoint(discovery, config, parsed.current_context.as_deref())?;
    let mut dirs = parsed.extra_dirs.unwrap_or_default();
    // Docker searches extra dirs in order, then the client dir, then system dirs.
    dirs.push(config.join("cli-plugins"));
    let configured = dirs.len();
    dirs.extend(discovery.system_dirs.iter().cloned());
    if dirs.len() > 64 {
        return Err("Docker plugin discovery exceeds 64 directories".into());
    }
    let overlay = private.join(".docker-client");
    let plugins = overlay.join("cli-plugins");
    std::fs::create_dir(&overlay)
        .and_then(|()| std::fs::create_dir(&plugins))
        .map_err(|e| e.to_string())?;
    let mut result = Plugins::default();
    let mut seen_dirs = std::collections::BTreeSet::new();
    let mut entries = 0;
    let mut names = std::collections::BTreeSet::new();
    for (index, dir) in dirs.into_iter().enumerate() {
        if !present(&dir, uid).map_err(|e| format!("{}: {e}", dir.display()))? {
            continue;
        }
        let real = if let Some(real) = guarded_dir(&dir, uid) {
            real
        } else {
            // Docker still enumerates its system dirs with any config. Only
            // a config-selected vendor directory can be replaced in full.
            let Some(real) = (index < configured)
                .then(|| vendor_dir(&dir, uid))
                .flatten()
            else {
                return Err(format!(
                    "Docker plugin directory {} or its target is not owner-controlled. Select an owner-controlled plugin directory and check again",
                    dir.display()
                ));
            };
            result.config = Some(overlay.clone());
            real
        };
        if !seen_dirs.insert(real) {
            continue;
        }
        for entry in std::fs::read_dir(&dir)
            .map_err(|_| format!("Docker plugin directory {} is unreadable", dir.display()))?
        {
            entries += 1;
            if entries > 8192 {
                return Err("Docker plugin discovery exceeds 8192 entries".into());
            }
            let entry = entry.map_err(|_| "Docker plugin entry is unreadable")?;
            let name = entry.file_name();
            if !name.as_bytes().starts_with(b"docker-") {
                continue;
            }
            let kind = entry
                .file_type()
                .map_err(|e| format!("{}: {e}", entry.path().display()))?;
            if !(kind.is_file() || kind.is_symlink()) || !names.insert(name.clone()) {
                continue;
            }
            let path = entry.path();
            let dest = plugins.join(&name);
            let verdict = if let Some(verdict) = pin_plugin(&path, uid, &dest) {
                result.config = Some(overlay.clone());
                verdict
            } else if trusted_tool_path(&path, uid, false)
                .is_some_and(|real| crate::source::trusted_interpreter(&real, uid, 4, true))
            {
                std::os::unix::fs::symlink(&path, &dest).map_err(|e| e.to_string())?;
                Ok(())
            } else {
                Err("its executable, interpreter or symlink target is untrusted")
            };
            if let Err(why) = verdict {
                // An inert first candidate also shadows any same-named system
                // plugin. Docker can enumerate metadata without running the refused file.
                use std::os::unix::fs::PermissionsExt;
                std::fs::write(&dest, "#!/bin/sh\nexit 1\n")
                    .and_then(|()| {
                        std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o700))
                    })
                    .map_err(|e| e.to_string())?;
                result.refused.insert(name.to_string_lossy().into_owned(), format!("Found Docker plugin at {} but didn’t run it because {why}. Restore the publisher’s signed plugin or use an owner-controlled installation, then check again.", path.display()));
                result.config = Some(overlay.clone());
            }
        }
    }
    if result.config.is_some() {
        // Project only the public context name and link its store. Never copy
        // client credentials. The Docker CLI still receives the original endpoint selectors.
        let json =
            serde_json::json!({"currentContext": parsed.current_context.unwrap_or_default()});
        std::fs::write(overlay.join("config.json"), json.to_string())
            .and_then(|()| {
                std::os::unix::fs::symlink(config.join("contexts"), overlay.join("contexts"))
            })
            .map_err(|e| e.to_string())?;
    }
    Ok(result)
}

/// Docker plugin discovery for a command that runs `docker compose` with
/// the selected client config (Convert's preview and its terminal command),
/// checked by the same owner and ancestry rules Doctor uses, with the result
/// built in `private` (an owner-only directory the caller keeps for as long
/// as the command runs). `Ok(Some(overlay))`: run with `DOCKER_CONFIG` set to
/// that overlay, which holds the verified copies of plugins found under a
/// directory another account could change (Docker Desktop or OrbStack under
/// `/Applications`); the originals must not run. `Ok(None)`: the selected
/// config is safe as it is.
///
/// # Errors
/// Why discovery isn't safe: a plugin refused, a directory another account
/// can change, or a selector Hack doesn't read.
pub(crate) fn checked_overlay(
    discovery: &Discovery,
    private: &Path,
) -> Result<Option<PathBuf>, String> {
    let prepared = prepare(discovery, private)?;
    if let Some(why) = prepared.refused.into_values().next() {
        return Err(why);
    }
    Ok(prepared.config)
}

/// An owner-only scratch directory for [`checked_overlay`], made inside a
/// parent only this user can write: the temp dir when it is owner-only
/// (macOS's per-user `$TMPDIR`), else `~/.cache/hack-desktop` (made 0700).
/// A shared parent such as Linux's `/tmp` would let another account
/// recreate a removed overlay path that a command still points at.
///
/// # Errors
/// The directory couldn't be made, or no owner-only parent exists.
pub(crate) fn private_dir(purpose: &str) -> Result<PathBuf, String> {
    use std::os::unix::fs::DirBuilderExt;
    let parent = owner_only_parent()?;
    let dir = parent.join(format!(
        "hack-{purpose}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos())
    ));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(|e| format!("Could not check Docker's plugins: {e}"))?;
    Ok(dir)
}

/// A directory only this user can change, checked on its canonical path:
/// it is owned by this user with no group or other write bit and no ACL
/// grant (Doctor's ACL check), and every directory above it is owned by
/// this user or root and either not writable by others or sticky, with no
/// ACL grant either (the terminal hand-off's `safe_temp_root` rule). A
/// sticky shared directory such as `/tmp` is never the parent itself:
/// there, another account could recreate a removed overlay path.
fn owner_only(path: &Path) -> bool {
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    let Ok(real) = std::fs::canonicalize(path) else {
        return false;
    };
    let own = std::fs::metadata(&real)
        .is_ok_and(|meta| meta.is_dir() && meta.uid() == uid && meta.mode() & 0o022 == 0);
    own && real.ancestors().all(|dir| {
        std::fs::metadata(dir).is_ok_and(|meta| {
            let writable_by_others = meta.mode() & 0o022 != 0;
            let sticky = meta.mode() & 0o1000 != 0;
            ((meta.uid() == uid && !writable_by_others)
                || (meta.uid() == 0 && (!writable_by_others || sticky)))
                && crate::doctor_acl::controlled(dir)
        })
    })
}

fn owner_only_parent() -> Result<PathBuf, String> {
    use std::os::unix::fs::DirBuilderExt;
    let temp = std::env::temp_dir();
    if owner_only(&temp) {
        return std::fs::canonicalize(&temp)
            .map_err(|e| format!("Could not check Docker's plugins: {e}"));
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .ok_or("Could not check Docker's plugins: no private folder to work in")?;
    let cache = home.join(".cache");
    let parent = cache.join("hack-desktop");
    if !cache.exists() {
        let _ = std::fs::DirBuilder::new().mode(0o700).create(&cache);
    }
    if !parent.exists() {
        let _ = std::fs::DirBuilder::new().mode(0o700).create(&parent);
    }
    if owner_only(&parent) {
        std::fs::canonicalize(&parent).map_err(|e| format!("Could not check Docker's plugins: {e}"))
    } else {
        Err(format!(
            "Could not check Docker's plugins: {} isn't a folder only you can write",
            parent.display()
        ))
    }
}

#[cfg(test)]
pub(crate) fn validate(discovery: &Discovery) -> Result<(), String> {
    let tools = crate::source::scan_probe_path(std::ffi::OsStr::new(""), 1, 1, |_, _, _| None)?;
    let plugins = prepare(discovery, Path::new(tools.path()))?;
    plugins.refused.into_values().next().map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Convert's plugin overlays live under a parent only this user can
    /// write, never a shared one such as Linux's /tmp, so a removed
    /// overlay path can't be recreated by another account.
    #[test]
    fn private_dirs_sit_under_an_owner_only_parent() {
        use std::os::unix::fs::PermissionsExt;
        let dir = private_dir("owner-only-test").unwrap();
        assert!(owner_only(dir.parent().unwrap()));
        assert!(owner_only(&dir));
        let _ = std::fs::remove_dir_all(&dir);
        let shared = std::env::temp_dir().join(format!("hack-shared-{}", std::process::id()));
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(!owner_only(&shared));
        // Owner-only itself, but under a directory others can change: an
        // ancestor could be swapped, so it isn't private either.
        let inner = shared.join("inner");
        std::fs::create_dir(&inner).unwrap();
        std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!owner_only(&inner));
        let _ = std::fs::remove_dir_all(&shared);
    }

    /// Docker Desktop and OrbStack plugin links live in owner-only
    /// directories (`~/.docker/cli-plugins`, `~/.orbstack/bin`) or under
    /// `/Applications`, which is `root:admin` 775. A system plugin directory
    /// under an admin-group 775 parent (`/usr/local/lib` from an Intel
    /// Homebrew install) is now accepted; a world-writable one, or one
    /// another group can write, still is not.
    #[test]
    fn plugin_directories_follow_the_admin_group_rule() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        // SAFETY: getuid has no preconditions and cannot fail.
        let uid = unsafe { libc::getuid() };
        let base = std::env::temp_dir().join(format!("hack-plugin-admin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let lib = base.join("lib");
        let plugins = lib.join("docker/cli-plugins");
        std::fs::create_dir_all(&plugins).unwrap();
        for dir in [&base, &lib.join("docker"), &plugins] {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let group = std::fs::metadata(&lib).unwrap().gid();
        let set =
            |m: u32| std::fs::set_permissions(&lib, std::fs::Permissions::from_mode(m)).unwrap();
        let admin = |gid| crate::source::TEST_ADMIN_GID.with(|cell| cell.set(gid));

        set(0o775);
        admin(Some(group));
        assert!(
            guarded_dir(&plugins, uid).is_some(),
            "user:admin 775 parent"
        );
        admin(Some(group.wrapping_add(1)));
        assert!(
            guarded_dir(&plugins, uid).is_none(),
            "another group can write"
        );
        admin(Some(group));
        set(0o777);
        assert!(guarded_dir(&plugins, uid).is_none(), "everyone can write");
        set(0o755);
        admin(None);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn private_discovery_preserves_file_precedence_and_masks_refused_system_plugins() {
        use std::os::unix::fs::PermissionsExt;
        let tools =
            crate::source::scan_probe_path(std::ffi::OsStr::new(""), 1, 1, |_, _, _| None).unwrap();
        let root = Path::new(tools.path());
        let config = root.join("client");
        let first = root.join("system-first");
        let last = root.join("system-last");
        for dir in [&config, &first, &last] {
            std::fs::create_dir(dir).unwrap();
        }
        std::fs::write(
            config.join("config.json"),
            r#"{"auths":{"fixture.invalid":{}},"credsStore":"fixture","proxies":{}}"#,
        )
        .unwrap();
        std::fs::create_dir(first.join("docker-compose")).unwrap();
        crate::test_support::script(&last.join("docker-compose"), "#!/bin/sh\nexit 0\n");
        for dir in [&first, &last] {
            crate::test_support::script(&dir.join("docker-buildx"), "#!/bin/sh\nexit 42\n");
        }
        std::fs::set_permissions(
            first.join("docker-buildx"),
            std::fs::Permissions::from_mode(0o777),
        )
        .unwrap();
        let plan = prepare(
            &Discovery {
                config_dir: Some(config),
                unsupported_extra_selector: false,
                system_dirs: vec![first, last.clone()],
                docker_host: None,
                context: None,
            },
            root,
        )
        .unwrap();
        assert_eq!(plan.refused.len(), 1);
        assert!(plan.refused.contains_key("docker-buildx"));
        let overlay = plan.config.unwrap();
        let plugins = overlay.join("cli-plugins");
        assert_eq!(
            std::fs::read_link(plugins.join("docker-compose"))
                .unwrap()
                .canonicalize()
                .unwrap(),
            last.join("docker-compose").canonicalize().unwrap()
        );
        assert_eq!(
            std::fs::read_to_string(plugins.join("docker-buildx")).unwrap(),
            "#!/bin/sh\nexit 1\n"
        );
        let projected: serde_json::Value =
            serde_json::from_slice(&std::fs::read(overlay.join("config.json")).unwrap()).unwrap();
        assert_eq!(projected, serde_json::json!({"currentContext":""}));
    }

    #[test]
    fn selectors_follow_effective_runner_context_without_reading_actual_config() {
        let runner = CliRunner::new("unused-fixture-cli")
            .with_env("HOME", "/fixture/user-root")
            .with_env("DOCKER_CONFIG", "/fixture/selected-client")
            .with_env("DOCKER_CONTEXT", "fixture-selected-context")
            .with_env("DOCKER_CLI_PLUGIN_EXTRA_DIRS", "");
        assert_eq!(
            Discovery::from_runner(&runner).config_dir,
            Some("/fixture/selected-client".into())
        );
        let empty = runner.clone().with_env("DOCKER_CONFIG", "");
        assert_eq!(
            Discovery::from_runner(&empty).config_dir,
            Some("/fixture/user-root/.docker".into())
        );
        let opaque = runner
            .clone()
            .with_env("DOCKER_CLI_PLUGIN_EXTRA_DIRS", "/fixture/opaque");
        assert!(Discovery::from_runner(&opaque).unsupported_extra_selector);
        assert_eq!(
            runner.env_value("DOCKER_CONTEXT").unwrap(),
            "fixture-selected-context"
        );
    }
}
