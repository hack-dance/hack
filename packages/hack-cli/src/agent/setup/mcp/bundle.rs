//! Verify an explicitly supplied shared MCP bundle without starting any of
//! its executables. Keep its files pinned until the client edit is published.
use super::super::create_parents;
use crate::{cli::Invocation, inputs, native::RuntimeFile, saved::Directory, settings};
use hack_runtime_core::Hex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
};

const MANIFEST: &str = "Invalid MCP bundle manifest";
const DIR: &str = "MCP bundle directory must be private and owned by this user";
const ASSET: &str = "Invalid MCP bundle file type, ownership, mode or size";
const RUNTIME: &str = "MCP runtime directory must be private and owned by this user";
const CANDIDATE: &str = "Candidate CLI must be an executable file";
const CHANGED: &str = "MCP bundle directory changed during verification";

type Result<T> = std::result::Result<T, &'static str>;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Fingerprint {
    sha256: String,
    bytes: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Files {
    adapter: Fingerprint,
    owner: Fingerprint,
    backend: Fingerprint,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    startup_protocol: u32,
    wire_protocol: u32,
    platform: String,
    architecture: String,
    files: Files,
    #[serde(skip_serializing)]
    bundle_id: String,
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Manifest {
    fn read(bytes: &[u8]) -> Result<Self> {
        let data: Self = serde_json::from_slice(bytes).map_err(|_| MANIFEST)?;
        if (
            data.schema_version,
            data.startup_protocol,
            data.wire_protocol,
        ) != (1, 2, 1)
            || !matches!(data.platform.as_str(), "darwin" | "linux")
            || !matches!(data.architecture.as_str(), "arm64" | "x64")
            || !digest(&data.bundle_id)
            || [&data.files.adapter, &data.files.owner, &data.files.backend]
                .iter()
                .any(|f| !digest(&f.sha256) || !(1..=268_435_456).contains(&f.bytes))
        {
            return Err(MANIFEST);
        }
        let host = match std::env::consts::OS {
            "macos" => "darwin",
            v => v,
        };
        let arch = match std::env::consts::ARCH {
            "aarch64" => "arm64",
            "x86_64" => "x64",
            v => v,
        };
        if data.platform != host || data.architecture != arch {
            return Err("MCP bundle does not match this host platform and architecture");
        }
        let identity = serde_json::to_vec(&data).map_err(|_| MANIFEST)?;
        if data.bundle_id != format!("{:x}", Hex(Sha256::digest(identity))) {
            return Err("MCP bundle identity mismatch");
        }
        Ok(data)
    }
}

#[derive(Serialize)]
pub(super) struct Launch {
    pub command: String,
    pub args: Vec<String>,
    pub env: std::collections::BTreeMap<String, String>,
}

pub(super) struct Bundle {
    pub launch: Launch,
    dir: Directory,
    files: Vec<(PathBuf, RuntimeFile)>,
    runtime: Option<Directory>,
}

fn asset(path: &Path, mode: u32) -> Result<u64> {
    let info = path.symlink_metadata().map_err(|_| ASSET)?;
    if !info.is_file()
        || info.nlink() != 1
        || info.uid() != unsafe { libc::getuid() }
        || info.mode() & 0o7777 != mode
        || info.len() == 0
    {
        return Err(ASSET);
    }
    Ok(info.len())
}

fn text(path: &Path) -> Result<String> {
    path.to_str()
        .filter(|p| !p.contains(char::is_control))
        .map(str::to_owned)
        .ok_or("Invalid MCP path")
}

fn layout(path: &Path) -> Result<()> {
    let mut actual = fs::read_dir(path)
        .map_err(|_| DIR)?
        .map(|e| e.map(|v| v.file_name()))
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(|_| DIR)?;
    actual.sort();
    if actual
        != [
            "hack-mcp-adapter",
            "hack-mcp-backend",
            "hack-mcp-owner",
            "manifest.json",
        ]
    {
        return Err("MCP bundle contains missing or unexpected files");
    }
    Ok(())
}

impl Bundle {
    pub(super) fn prepare(cmd: &Invocation, create: bool, signal: &AtomicUsize) -> Result<Self> {
        let base = settings::absolute(Path::new(cmd.value("bundle").ok_or(DIR)?)).ok_or(DIR)?;
        if !base
            .symlink_metadata()
            .is_ok_and(|m| m.is_dir() && m.mode() & 0o077 == 0)
        {
            return Err(DIR);
        }
        let directory = base.canonicalize().map_err(|_| DIR)?;
        let dir = Directory::hold(&directory, false).ok_or(DIR)?;
        if !dir.same_location(&base.symlink_metadata().map_err(|_| DIR)?) {
            return Err(CHANGED);
        }
        let manifest = directory.join("manifest.json");
        let file = RuntimeFile::open(&manifest).ok_or(ASSET)?;
        asset(&manifest, 0o400)?;
        let data = Manifest::read(&file.read(&manifest, 8192).ok_or(ASSET)?)?;
        let mut files = vec![(manifest, file)];
        layout(&directory)?;
        for (role, expected, error) in [
            (
                "adapter",
                &data.files.adapter,
                "MCP bundle adapter integrity check failed",
            ),
            (
                "owner",
                &data.files.owner,
                "MCP bundle owner integrity check failed",
            ),
            (
                "backend",
                &data.files.backend,
                "MCP bundle backend integrity check failed",
            ),
        ] {
            let path = directory.join(format!("hack-mcp-{role}"));
            let (pin, sha) = RuntimeFile::executable(&path, true).ok_or(ASSET)?;
            if asset(&path, 0o500)? != expected.bytes || sha != expected.sha256 {
                return Err(error);
            }
            files.push((path, pin));
        }
        let cli = Path::new(cmd.value("cli").ok_or(CANDIDATE)?)
            .canonicalize()
            .map_err(|_| CANDIDATE)?;
        let pin = RuntimeFile::open(&cli).ok_or(CANDIDATE)?;
        if cli.metadata().map_err(|_| CANDIDATE)?.mode() & 0o111 == 0 {
            return Err(CANDIDATE);
        }
        let command = text(&cli)?;
        files.push((cli, pin));
        let requested = if let Some(value) = cmd.value("runtime-directory") {
            settings::absolute(Path::new(value)).ok_or(RUNTIME)?
        } else {
            settings::home()
                .ok_or(RUNTIME)?
                .join("mcp")
                .join(&data.bundle_id[..16])
        };
        if !inputs::absent(&requested)
            && !requested.symlink_metadata().is_ok_and(|m| {
                m.is_dir() && m.mode() & 0o077 == 0 && m.uid() == unsafe { libc::getuid() }
            })
        {
            return Err(RUNTIME);
        }
        let parent = requested
            .ancestors()
            .find(|p| !inputs::absent(p))
            .ok_or(RUNTIME)?;
        let runtime = parent
            .canonicalize()
            .map_err(|_| RUNTIME)?
            .join(requested.strip_prefix(parent).map_err(|_| RUNTIME)?);
        let socket = text(&runtime.join("mcp.sock"))?;
        if socket.len() > 103 {
            return Err("MCP socket path is too long; select a shorter --runtime-directory");
        }
        let launch = Launch {
            command: text(&directory.join("hack-mcp-adapter"))?,
            args: vec![
                "--socket".into(),
                socket,
                "--backend-id".into(),
                data.bundle_id,
                "--owner".into(),
                text(&directory.join("hack-mcp-owner"))?,
                "--backend".into(),
                text(&directory.join("hack-mcp-backend"))?,
            ],
            env: [("HACK_MCP_COMMAND".into(), command)].into(),
        };
        let mut bundle = Self {
            launch,
            dir,
            files,
            runtime: None,
        };
        bundle.check().ok_or(CHANGED)?;
        if create {
            create_parents(&runtime, signal).map_err(|_| RUNTIME)?;
            bundle.runtime = Some(Directory::hold(&runtime, true).ok_or(RUNTIME)?);
            bundle.check().ok_or(CHANGED)?;
        }
        Ok(bundle)
    }

    pub(super) fn check(&self) -> Option<()> {
        self.dir.check()?;
        if self.dir.path().symlink_metadata().ok()?.mode() & 0o077 != 0 {
            return None;
        }
        layout(self.dir.path()).ok()?;
        for (path, pin) in &self.files {
            pin.check(path)?;
        }
        if let Some(dir) = &self.runtime {
            dir.check()?;
        }
        Some(())
    }
}
