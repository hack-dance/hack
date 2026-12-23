//! Use the system certutil as the user. Each call is bracketed by the
//! same owner, directory, and existing-file identity checks.
use super::*;
use std::{fs, os::unix::fs::DirBuilderExt};

const LABEL: &str = "Hack Caddy Local CA";
const ISSUER: &str = "C,,";
const DB: &str = "cert9.db";
const FILES: [&str; 3] = [DB, "key4.db", "pkcs11.txt"];
const CHANGED: &str = "NSS database or ancestor changed";
type Check<T> = std::result::Result<T, &'static str>;

struct Homes {
    user: PathBuf,
    data: PathBuf,
    config: PathBuf,
}
fn xdg(name: &str, default: PathBuf) -> PathBuf {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or(default)
}
fn children(parent: &Path) -> Vec<PathBuf> {
    let mut items: Vec<_> = fs::read_dir(parent)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    items.sort();
    items
}
impl Homes {
    fn load() -> Check<Self> {
        let user = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .ok_or("Home directory is unavailable")?;
        Ok(Self {
            data: xdg("XDG_DATA_HOME", user.join(".local/share")),
            config: xdg("XDG_CONFIG_HOME", user.join(".config")),
            user,
        })
    }
    fn legacy(&self) -> PathBuf {
        self.user.join(".pki/nssdb")
    }
    fn databases(&self) -> Vec<PathBuf> {
        let old = self.legacy();
        let new = self.data.join("pki/nssdb");
        let exists = |p: &Path| p.join(DB).symlink_metadata().is_ok();
        let mut result = vec![if !exists(&old) && exists(&new) {
            new
        } else {
            old
        }];
        let mut add = |p: PathBuf| {
            if exists(&p) && !result.contains(&p) {
                result.push(p);
            }
        };
        add(self.user.join("snap/chromium/current/.pki/nssdb"));
        for app in children(&self.user.join(".var/app")) {
            add(app.join(".pki/nssdb"));
        }
        for dir in [
            self.user.join(".mozilla/firefox"),
            self.config.join("mozilla/firefox"),
            self.user.join("snap/firefox/common/.mozilla/firefox"),
            self.user
                .join(".var/app/org.mozilla.firefox/.mozilla/firefox"),
            self.user
                .join(".var/app/org.mozilla.firefox/config/mozilla/firefox"),
        ] {
            for profile in children(&dir) {
                add(profile);
            }
        }
        result
    }
    fn owns(&self, dir: &Path) -> bool {
        [&self.user, &self.data, &self.config]
            .iter()
            .filter_map(|p| p.canonicalize().ok())
            .any(|p| p != dir && dir.starts_with(p))
    }
}
type Identity = (u64, u64);
fn identity(m: &fs::Metadata) -> Identity {
    (m.dev(), m.ino())
}
fn safe_ancestors(path: &Path, uid: u32) -> Check<Vec<Identity>> {
    path.ancestors()
        .map(|p| {
            let m = p.metadata().map_err(|_| CHANGED)?;
            if !m.is_dir() || ![0, uid].contains(&m.uid()) || m.mode() & 0o022 != 0 {
                return Err("database ancestor is missing or writable by another user");
            }
            Ok(identity(&m))
        })
        .collect()
}

#[derive(Debug, PartialEq)]
struct Pin {
    dir: PathBuf,
    parents: Vec<Identity>,
    files: [Option<Identity>; FILES.len()],
}
impl Pin {
    fn read(homes: &Homes, path: &Path) -> Check<Self> {
        // SAFETY: getuid has no preconditions.
        let uid = unsafe { libc::getuid() };
        let dir = path.canonicalize().map_err(|_| CHANGED)?;
        if !homes.owns(&dir) {
            return Err("resolves outside your home directory");
        }
        let mut parents = safe_ancestors(path, uid)?;
        parents.extend(safe_ancestors(&dir, uid)?);
        if dir.metadata().map_err(|_| CHANGED)?.uid() != uid {
            return Err("directory is not owned by you");
        }
        let mut files = [None; FILES.len()];
        for (key, slot) in FILES.iter().zip(&mut files) {
            match dir.join(key).symlink_metadata() {
                Ok(m)
                    if m.is_file() && m.uid() == uid && m.mode() & 0o022 == 0 && m.nlink() == 1 =>
                {
                    *slot = Some(identity(&m))
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                _ => return Err("NSS database file is unsafe or has another owner"),
            }
        }
        Ok(Self {
            dir,
            parents,
            files,
        })
    }
    fn update(&mut self, next: Self, created: bool, required: bool) -> Check<()> {
        if self.dir != next.dir
            || self.parents != next.parents
            || required && next.files[0].is_none()
            || self
                .files
                .iter()
                .zip(&next.files)
                .any(|(a, b)| a != b && (a.is_some() || !created))
        {
            return Err(CHANGED);
        }
        *self = next;
        Ok(())
    }
}
struct Database<'a> {
    homes: &'a Homes,
    path: &'a Path,
    pin: Pin,
    tool: &'a Path,
    signal: &'a AtomicUsize,
}

fn trusted(list: &str) -> bool {
    list.lines()
        .filter_map(|s| s.strip_prefix(LABEL))
        .filter(|rest| rest.starts_with(char::is_whitespace))
        .any(|rest| {
            let flags = rest.trim();
            flags.split(',').count() == 3
                && flags.bytes().all(|b| b == b',' || b.is_ascii_alphabetic())
                && flags.split(',').next().is_some_and(|s| s.contains('C'))
        })
}
impl Database<'_> {
    fn call(&mut self, args: &[&str], input: &[u8]) -> Check<Option<String>> {
        let init = args[0] == "-N";
        self.pin
            .update(Pin::read(self.homes, self.path)?, false, !init)?;
        if interrupted_exit(self.signal).is_some()
            || authority::system("certutil").as_deref() != Some(self.tool)
        {
            return Err("certutil unavailable or interrupted");
        }
        let mut cmd = privilege::vetted(self.tool);
        let dir = self.pin.dir.to_str().ok_or(CHANGED)?;
        cmd.arg("-d").arg(format!("sql:{dir}")).args(args);
        let out = Task::capture_bounded(
            &mut cmd,
            input,
            self.signal,
            Duration::from_secs(15),
            4 * 1024 * 1024,
            65536,
        )
        .map_err(|_| "certutil did not complete")?;
        let ok = out.status.success();
        self.pin
            .update(Pin::read(self.homes, self.path)?, true, !init || ok)?;
        if interrupted_exit(self.signal).is_some() {
            return Err("certutil interrupted");
        }
        Ok(ok.then(|| String::from_utf8_lossy(&out.stdout).into_owned()))
    }
    fn export(&mut self) -> Check<Option<String>> {
        self.call(&["-L", "-n", LABEL, "-a"], &[])
    }
    fn issuer(&mut self) -> Check<bool> {
        Ok(self.call(&["-L"], &[])?.is_some_and(|list| trusted(&list)))
    }
    fn matches(&mut self, root: &Root) -> Check<()> {
        if self.export()?.is_some_and(|pem| root.current(&pem)) {
            Ok(())
        } else {
            Err("stored certificate differs from the validated CA")
        }
    }
    fn install(&mut self, root: &Root, create: bool) -> Check<Option<&'static str>> {
        if self.pin.files[0].is_none() {
            if !create {
                return Err("cert9.db is missing");
            }
            self.call(&["-N", "--empty-password"], &[])?
                .ok_or("certutil -N failed")?;
        }
        let previous = self.export()?;
        if previous.as_deref().is_some_and(|pem| root.in_bundle(pem)) {
            self.matches(root)?;
            if self.issuer()? {
                self.matches(root)?;
                return Ok(None);
            }
            self.call(&["-M", "-n", LABEL, "-t", ISSUER], &[])?
                .ok_or("certutil -M failed")?;
            self.matches(root)?;
            if !self.issuer()? {
                return Err("TLS issuer trust was not set");
            }
            return Ok(Some("Set TLS issuer trust on Caddy's local CA in"));
        }
        if previous.is_some() {
            for _ in 0..8 {
                self.call(&["-D", "-n", LABEL], &[])?
                    .ok_or("certutil -D failed")?;
                if self.export()?.is_none() {
                    break;
                }
            }
            if self.export()?.is_some() {
                return Err("old nickname is still present");
            }
        }
        self.call(&["-A", "-t", ISSUER, "-n", LABEL], root.pem.as_bytes())?
            .ok_or("certutil -A failed")?;
        self.matches(root)?;
        if !self.issuer()? {
            return Err("added, but TLS issuer trust is missing");
        }
        Ok(Some(if previous.is_some() {
            "Replaced the CA in"
        } else {
            "Added Caddy's local CA to"
        }))
    }
}
fn prepare(homes: &Homes, path: &Path) -> Check<Pin> {
    if path == homes.legacy() && inputs::absent(path) {
        // SAFETY: getuid has no preconditions.
        let uid = unsafe { libc::getuid() };
        for dir in [homes.user.join(".pki"), path.to_owned()] {
            if inputs::absent(&dir) {
                let parent = dir.parent().ok_or(CHANGED)?;
                safe_ancestors(parent, uid)?;
                let real = parent.canonicalize().map_err(|_| CHANGED)?;
                if real != homes.user.canonicalize().map_err(|_| CHANGED)? && !homes.owns(&real) {
                    return Err(CHANGED);
                }
                safe_ancestors(&real, uid)?;
                fs::DirBuilder::new()
                    .mode(0o700)
                    .create(&dir)
                    .map_err(|_| "could not create the directory")?;
            }
        }
    }
    Pin::read(homes, path)
}

pub(super) fn install(root: &Root, family: Option<Family>, signal: &AtomicUsize) -> Check<()> {
    let Some(tool) = authority::system("certutil") else {
        let package = match family {
            Some(Family::Debian) => "libnss3-tools",
            Some(Family::Fedora) => "nss-tools",
            Some(Family::Suse) => "mozilla-nss-tools",
            Some(Family::Arch) => "nss",
            None => "your distribution's NSS tools",
        };
        output::diagnostic(&format!(
            "WARN: certutil is not installed, so browsers that use NSS (Chrome, Chromium, Firefox) were not updated. Install {package}, then rerun hack global trust. (code=linux_trust_nss_certutil_missing)"
        ));
        return Ok(());
    };
    let homes = Homes::load()?;
    let mut changed = false;
    for path in homes.databases() {
        if interrupted_exit(signal).is_some() {
            return Err("Trust setup interrupted");
        }
        let pin = match prepare(&homes, &path) {
            Err("could not create the directory") => {
                return Err("could not create the NSS directory");
            }
            Err(reason) => {
                output::diagnostic(&format!(
                    "WARN: Skipped NSS db {}: {reason}",
                    path.display()
                ));
                continue;
            }
            Ok(pin) => pin,
        };
        let mut db = Database {
            homes: &homes,
            path: &path,
            pin,
            tool: &tool,
            signal,
        };
        if let Some(message) = db.install(root, path == homes.legacy())? {
            changed = true;
            output::diagnostic(&format!("{message} NSS db {}", path.display()));
        }
    }
    if changed {
        output::diagnostic("Restart the browser so it reloads its certificate store.");
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_nickname_and_tls_issuer_are_both_required() {
        assert!(trusted("Hack Caddy Local CA      CT,,\n"));
        for other in [
            "Hack Caddy Local CA evil C,,",
            "Hack Caddy Local CA2  C,,",
            "Hack Caddy Local CA  c,C,C",
            "Hack Caddy Local CA  C,",
            "Hack Caddy Local CA  C,,C,",
        ] {
            assert!(!trusted(other));
        }
    }
    fn pin() -> Pin {
        Pin {
            dir: "/home/user".into(),
            parents: vec![(2, 3)],
            files: [Some((1, 2)), None, None],
        }
    }
    #[test]
    fn pin_allows_new_files_only_during_certutil_and_never_replacement() {
        let mut current = pin();
        let mut next = pin();
        next.files[1] = Some((1, 3));
        assert!(current.update(next, false, true).is_err());
        let mut next = pin();
        next.files[1] = Some((1, 3));
        assert_eq!(current.update(next, true, true), Ok(()));
        assert!(current.update(pin(), true, true).is_err());
        let mut next = pin();
        next.parents[0] = (2, 4);
        assert!(pin().update(next, true, true).is_err());
        let mut next = pin();
        next.files[0] = Some((1, 4));
        assert!(pin().update(next, true, true).is_err());
    }
}
