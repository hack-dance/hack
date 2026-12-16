//! Read the installer's ownership chain for an already recorded process.
//! The launcher's current selection can change between boots. Only the channel
//! containing this native home can vouch for another version of its provider.
//! See Channel.validate and verifyVersion in scripts/installer/channel.ts.
use super::{Candidate, MetadataExt, OpenOptionsExt, Path, PathBuf, fs, state};
use crate::provider::go_json::GoJson;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::OpenOptions;

// Installer receipts have dynamic version and payload keys. Preserve duplicates
// until checked so two conflicting entries can never supply one identity.
fn unambiguous(value: &GoJson) -> bool {
    match value {
        GoJson::Object(entries) => {
            let mut seen = HashSet::new();
            entries
                .iter()
                .all(|(key, value)| seen.insert(key) && unambiguous(value))
        }
        GoJson::Array(items) => items.iter().all(unambiguous),
        _ => true,
    }
}

fn receipt(path: &Path, pin: Option<&str>) -> Option<Value> {
    let bytes = state::private_receipt_bytes(path).ok()?;
    if let Some(pin) = pin
        && format!("{:x}", crate::Hex(Sha256::digest(&bytes))) != pin
    {
        return None;
    }
    parse(&bytes)
}

pub(in crate::provider) fn parse(bytes: &[u8]) -> Option<Value> {
    let document = GoJson::parse(bytes).ok()?;
    unambiguous(&document).then(|| document.to_value())
}

fn directory(path: &Path) -> Option<fs::Metadata> {
    let info = path.symlink_metadata().ok()?;
    // SAFETY: geteuid has no preconditions.
    (info.is_dir() && info.uid() == unsafe { libc::geteuid() } && info.mode() & 0o7777 == 0o700)
        .then_some(info)
}

// Same wire format as scripts/installer/volume.ts. Never accept a v3
// channel on the strength of a transient device number alone.
#[cfg(target_os = "macos")]
fn volume_uuid(path: &Path, info: &fs::Metadata) -> Option<String> {
    use std::os::fd::AsRawFd;
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    let opened = dir.metadata().ok()?;
    if opened.dev() != info.dev() || opened.ino() != info.ino() {
        return None;
    }
    let mut attrs = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: 0,
        volattr: libc::ATTR_VOL_INFO | libc::ATTR_VOL_UUID,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut result = [0u8; 20];
    // SAFETY: the descriptor and attrlist live through this synchronous call.
    // The kernel writes at most the supplied length (u32 length + uuid_t).
    let status = unsafe {
        libc::fgetattrlist(
            dir.as_raw_fd(),
            std::ptr::addr_of_mut!(attrs).cast(),
            result.as_mut_ptr().cast(),
            result.len(),
            0,
        )
    };
    (status == 0 && result[..4] == 20u32.to_ne_bytes() && result[4..] != [0; 16])
        .then(|| format!("{:x}", crate::Hex(&result[4..])))
}

#[cfg(not(target_os = "macos"))]
fn volume_uuid(_: &Path, _: &fs::Metadata) -> Option<String> {
    None
}

fn matches_directory(record: &Value, info: &fs::Metadata, uuid: Option<&str>) -> bool {
    record["inode"] == info.ino()
        && match uuid {
            Some(id) => record.get("device").is_none() && record["volume_uuid"] == id,
            None => record.get("volume_uuid").is_none() && record["device"] == info.dev(),
        }
}

fn version(directory: &Path) -> Option<(&str, [(usize, &str); 3])> {
    let name = directory.file_name()?.to_str()?;
    let (line, number) = name.strip_prefix("5.")?.split_once("-next.")?;
    let (minor, patch) = line.split_once('.')?;
    // The manager compares arbitrary precision decimal components. Without
    // leading zeroes, length then lexical order gives the same precedence.
    let parts = [minor, patch, number];
    (name.len() <= 80
        && number != "0"
        && parts.iter().all(|s| {
            !s.is_empty()
                && (s.len() == 1 || !s.starts_with('0'))
                && s.bytes().all(|b| b.is_ascii_digit())
        }))
    .then_some((name, parts.map(|part| (part.len(), part))))
}

fn binary_digest(path: &Path) -> Option<String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let info = file.metadata().ok()?;
    // SAFETY: geteuid has no preconditions.
    if !info.is_file()
        || info.nlink() != 1
        || info.uid() != unsafe { libc::geteuid() }
        || info.mode() & 0o7777 != 0o755
        || info.len() == 0
    {
        return None;
    }
    let digest = super::digest_file(file).ok()?;
    let current = path.symlink_metadata().ok()?;
    (info.dev() == current.dev() && info.ino() == current.ino()).then_some(digest)
}

/// Return only a reconstructed, pinned path. No lookup follows a path supplied
/// by a receipt. Never use this path to launch a new provider.
pub(in crate::provider) fn resolve(candidate: &Candidate, recorded: &Path) -> Option<PathBuf> {
    pinned(candidate, recorded, "hack-vmm").map(|(path, _)| path)
}

pub(in crate::provider) fn agent_digest(candidate: &Candidate, recorded: &Path) -> Option<String> {
    pinned(candidate, recorded, "hack-vm-agent").map(|(_, digest)| digest)
}

/// Published next.38 always stages machine.json.agent. Even a machine first
/// created *after* upgrade must keep that reader's agent if it shares the home.
/// Never use the mutable selected/previous pointers to choose a payload.
pub(in crate::provider) fn creation_agent(
    candidate: &Candidate,
    current: &Path,
) -> Option<PathBuf> {
    const LEGACY: &str = "5.0.0-next.38";
    let home = &candidate.checkout;
    let Some(owner) = home.parent().filter(|p| {
        candidate.channel == "installed-candidate"
            && home.ends_with("native-home")
            && p.parent().is_some_and(|v| v.ends_with("versions"))
    }) else {
        return Some(current.to_owned());
    };
    let (first, first_version) = version(owner)?;
    let versions = owner.parent()?;
    if first != LEGACY {
        if first_version > version(Path::new(LEGACY))?.1 {
            return Some(current.to_owned());
        }
        // An older owner can also have a v2 shared-home installation.
        let selection = receipt(&versions.parent()?.join(".selection.json"), None)?;
        let installed = selection["installed"].as_object()?;
        if !installed
            .get(LEGACY)
            .is_some_and(|entry| entry["home_owner"] == first)
        {
            return Some(current.to_owned());
        }
    }
    let agent = versions.join(LEGACY).join("bundle/hack-vm-agent");
    agent_digest(candidate, &agent)?;
    Some(agent)
}

fn pinned(candidate: &Candidate, recorded: &Path, name: &str) -> Option<(PathBuf, String)> {
    let home = &candidate.checkout;
    let owner = home.parent()?;
    let versions = owner.parent()?;
    let root = versions.parent()?;
    let (first, owner_version) = version(owner)?;
    let (launched, launch_version) = version(recorded.parent()?.parent()?)?;
    let installation = versions.join(launched);
    let bundle = installation.join("bundle");
    let binary = bundle.join(name);
    if candidate.channel != "installed-candidate"
        || launch_version < owner_version
        || !home.ends_with("native-home")
        || !versions.ends_with("versions")
        || recorded.as_os_str() != binary.as_os_str()
    {
        return None;
    }
    // An online upgrade can leave an older launcher pinned to its executor.
    // It must not take over a newer pool. Use the running executable, never
    // the mutable selection. A manual build outside versions has no such pin.
    if candidate.executable.starts_with(versions) {
        let (executor, executor_version) = version(candidate.executable.parent()?.parent()?)?;
        // A saved agent may come from a newer creator after a quiescent
        // rollback. It is only evidence. Never take over a newer process.
        if candidate.executable != versions.join(executor).join("bundle/hack-native")
            || (name == "hack-vmm" && launch_version > executor_version)
        {
            return None;
        }
    }
    crate::reject_aliased_state(home).ok()?;
    let channel = directory(root)?;
    directory(versions)?;
    directory(owner)?;
    let native = directory(home)?;
    directory(&installation)?;
    directory(&bundle)?;
    let marker = receipt(&root.join(".channel.json"), None)?;
    let uuid = match marker["schema"].as_str()? {
        "hack.prerelease-install/v2" => None,
        "hack.prerelease-install/v3" if channel.dev() == native.dev() => {
            Some(volume_uuid(root, &channel)?)
        }
        _ => return None,
    };
    if marker["root"].as_str()? != root.to_str()?
        || marker["uid"] != channel.uid()
        || !matches_directory(&marker, &channel, uuid.as_deref())
    {
        return None;
    }
    let selection = receipt(&root.join(".selection.json"), None)?;
    let installed = selection["installed"].as_object()?;
    if !matches!(
        selection["schema"].as_str()?,
        "hack.prerelease-selection/v1" | "hack.prerelease-selection/v2"
    ) || installed.len() > 256
    {
        return None;
    }
    // A v1 entry owns the home. Later v2 entries must point to it in both
    // the selection and the separately hashed installation receipt.
    let owner_pin = installed.get(first)?.as_str()?;
    let original = receipt(&owner.join(".receipt.json"), Some(owner_pin))?;
    if original["schema"] != "hack.prerelease-version/v1"
        || original.get("home_owner").is_some()
        || original["metadata"]["version"] != first
        || !matches_directory(&original["homes"]["native-home"], &native, uuid.as_deref())
    {
        return None;
    }
    let source = if launched == first {
        original
    } else {
        let entry = installed.get(launched)?;
        if selection["schema"] != "hack.prerelease-selection/v2"
            || entry.as_object()?.len() != 2
            || entry["home_owner"] != first
        {
            return None;
        }
        let shared = receipt(
            &installation.join(".receipt.json"),
            Some(entry["sha256"].as_str()?),
        )?;
        if shared["schema"] != "hack.prerelease-version/v2"
            || shared["home_owner"] != first
            || !matches_directory(&shared["homes"]["native-home"], &native, uuid.as_deref())
        {
            return None;
        }
        shared
    };
    let metadata = &source["metadata"];
    if metadata["schema"] != "hack.prerelease/v1"
        || metadata["version"] != launched
        || metadata["tag"] != format!("v{launched}")
        || metadata["platform"] != "darwin-arm64"
    {
        return None;
    }
    let expected = source["checksums"][name].as_str()?;
    if binary_digest(&binary)? != expected {
        return None;
    }
    Some((binary, expected.to_owned()))
}

/// The installer authenticates its own payload. A manual build instead uses
/// the checksum manifest beside the explicitly selected executor. A saved
/// machine path can never choose that manifest or the agent to stage.
pub(in crate::provider) fn current_agent(
    candidate: &Candidate,
    vmm: &Path,
    agent: &Path,
) -> Option<String> {
    let bundle = candidate.executable.parent()?;
    let dir = agent.parent()?;
    let mut sidecar = bundle.as_os_str().to_owned();
    sidecar.push(".vmm");
    let staged = Path::new(&sidecar).join("assets/native");
    if candidate.channel == "installed-candidate" {
        if vmm.as_os_str() != dir.join("hack-vmm").as_os_str()
            || agent.as_os_str() != dir.join("hack-vm-agent").as_os_str()
        {
            return None;
        }
        if let Some(versions) = candidate.checkout.parent().and_then(Path::parent)
            && versions.ends_with("versions")
            && candidate.executable.starts_with(versions)
        {
            if dir != bundle {
                return None;
            }
            return agent_digest(candidate, agent);
        }
        // build-native-candidate.sh --runtime-only produces <bundle>.vmm.
        // Only the executor path can select that sibling, never machine.json.
        if dir != bundle && dir != staged {
            return None;
        }
    }
    crate::reject_aliased_state(dir).ok()?;
    let (manifest, entry) = if dir == staged
        || (candidate.channel == "local-candidate" && dir.ends_with("assets/native"))
    {
        (
            dir.parent()?.parent()?.join("SHA256SUMS"),
            "assets/native/hack-vm-agent",
        )
    } else {
        (dir.join("SHA256SUMS"), "hack-vm-agent")
    };
    // A source checkout can also supply a standalone development agent.
    if candidate.channel == "local-candidate" && !manifest.try_exists().ok()? {
        return binary_digest(agent);
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(manifest)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o022 != 0
    {
        return None;
    }
    use std::io::Read;
    let mut sums = String::new();
    if file.take(65537).read_to_string(&mut sums).ok()? > 65536 {
        return None;
    }
    let mut pin = None;
    for line in sums.lines() {
        let (hash, name) = line.split_once("  ")?;
        if name == entry && pin.replace(hash).is_some() {
            return None;
        }
    }
    let digest = binary_digest(agent)?;
    (digest == pin?).then_some(digest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn volume_and_device_receipts_cannot_substitute_for_each_other() {
        let path = std::env::current_dir().unwrap();
        let info = path.metadata().unwrap();
        #[cfg(target_os = "macos")]
        let id = volume_uuid(&path, &info).unwrap();
        #[cfg(not(target_os = "macos"))]
        let id = "ab".repeat(16);
        let mut record = json!({"volume_uuid":id, "inode":info.ino()});
        assert!(matches_directory(&record, &info, Some(&id)));
        assert!(!matches_directory(&record, &info, Some("different")));
        assert!(!matches_directory(&record, &info, None));
        record["device"] = json!(info.dev());
        assert!(!matches_directory(&record, &info, Some(&id)));
        assert!(!matches_directory(&record, &info, None));
        record.as_object_mut().unwrap().remove("volume_uuid");
        assert!(matches_directory(&record, &info, None));
        assert!(!matches_directory(&record, &info, Some(&id)));
    }
}
