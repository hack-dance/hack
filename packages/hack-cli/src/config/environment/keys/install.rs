//! Plan a missing or inherited reader before consuming any private input.
//! Publish only after input validation and a fresh checkout and layer check.
use super::*;
use crate::{inputs::Prior, registry_lock, saved::Directory, worktree::Repository};
use authority::Refusal;

type Census = Vec<(PathBuf, [u8; 32])>;

fn census(root: &Path) -> Option<Result<Census, authority::Refusal>> {
    let mut entries = Vec::new();
    for name in [".hack", ".dev"] {
        let dir = root.join(name);
        if inputs::absent(&dir) {
            continue;
        }
        Directory::hold(&dir, false)?;
        for entry in fs::read_dir(&dir).ok()? {
            let path = entry.ok()?.path();
            let file = path.file_name()?.to_str()?.to_ascii_lowercase();
            if !file.starts_with("hack.env.") || !file.ends_with(".yaml") {
                continue;
            }
            let text = Zeroizing::new(inputs::document(&path)??);
            if layers::contains_ciphertext(&text)? {
                return Some(Err(authority::Refusal::AlreadyEncrypted));
            }
            entries.push((path, Sha256::digest(text.as_bytes()).into()));
        }
    }
    entries.sort();
    Some(Ok(entries))
}

fn ignore(before: &Prior) -> Option<String> {
    let entry = "# project env key\n.hack.secret.key\n";
    let Some(text) = &before.text else {
        return Some(entry.into());
    };
    if text.lines().any(|line| line.trim_end_matches(' ') == FILE) {
        return Some(text.clone());
    }
    if before.readonly() {
        return None;
    }
    let newline = if text.ends_with('\n') { "" } else { "\n" };
    Some(format!("{text}{newline}\n{entry}"))
}

pub(in crate::config::environment) struct Install {
    checkout: Directory,
    repo: Option<Repository>,
    common: Option<Directory>,
    shared: bool,
    reader: Option<Key>,
    ignore: Option<(Prior, String)>,
    layers: Option<Census>,
}

impl Install {
    pub(in crate::config::environment) fn prepare(
        root: &Path,
        reader: Option<Key>,
        signal: &AtomicUsize,
    ) -> Option<Result<Self, authority::Refusal>> {
        let repo = worktree::repository(root, signal)?;
        let checkout = Directory::hold(root, false)?;
        let common = match &repo {
            Some(repo) if repo.root == root => Some(Directory::hold(repo.common(), false)?),
            Some(_) => return None,
            None => None,
        };
        let local = matches!(
            reader.as_ref().map(|k| &k.source),
            Some(Source::File(Origin::Checkout, _))
        );
        let shared = !local
            && common
                .as_ref()
                .is_some_and(|d| d.path() != root.join(".git"));
        if !local && !inputs::absent(&root.join(FILE)) {
            return None;
        }
        if !local
            && let Some(common) = &common
            && !inputs::absent(&common.path().join(FILE))
        {
            return None;
        }
        if let Some(Key {
            source: Source::File(Origin::Primary, path),
            ..
        }) = &reader
        {
            if !shared {
                return None;
            }
            worktree::untracked(path.parent()?, path, signal)?;
        }
        let ignore = if shared {
            None
        } else {
            worktree::untracked(root, &root.join(FILE), signal)?;
            let before = Prior::read(&root.join(".gitignore"))?;
            let next = ignore(&before)?;
            if repo.is_some()
                && before.text.as_ref() == Some(&next)
                && !worktree::ignored(root, &root.join(FILE), signal)?
            {
                return Some(Err(authority::Refusal::Reincluded(root.join(".gitignore"))));
            }
            Some((before, next))
        };
        let layers = if reader.is_none() {
            match census(root)? {
                Err(err) => return Some(Err(err)),
                Ok(layers) => Some(layers),
            }
        } else {
            None
        };
        Some(Ok(Self {
            checkout,
            repo,
            common,
            shared,
            reader,
            ignore,
            layers,
        }))
    }

    fn stable(&self, common: Option<&Directory>, signal: &AtomicUsize) -> Option<()> {
        self.checkout.check()?;
        let root = self.checkout.path();
        if let Some(repo) = &self.repo {
            common?.check()?;
            repo.unchanged(signal).then_some(())?;
        } else if worktree::repository(root, signal)?.is_some() {
            return None;
        }
        if self.reader != Request::default().resolve(root, signal)? {
            return None;
        }
        if let Some(selected) = &self.layers
            && census(root)?.ok()?.as_slice() != selected.as_slice()
        {
            return None;
        }
        if let Some(Key {
            source: Source::File(Origin::Primary, path),
            ..
        }) = &self.reader
        {
            worktree::untracked(path.parent()?, path, signal)?;
        }
        bundle::interrupted(signal).is_none().then_some(())
    }

    fn adopt(
        reader: &mut Option<Key>,
        root: &Path,
        shared: bool,
        signal: &AtomicUsize,
    ) -> Option<bool> {
        // A different checkout may have published the first reader while
        // we waited for the family lock. A reader already selected before
        // input must never change. An absent one may converge only on a
        // private, untracked first key while the original layers still match.
        let mut adopted = false;
        if reader.is_none()
            && let Some(winner) = Request::default().resolve(root, signal)?
        {
            use std::os::unix::fs::MetadataExt;
            let Source::File(origin, path) = &winner.source else {
                return None;
            };
            let meta = path.symlink_metadata().ok()?;
            if !meta.is_file()
                || meta.nlink() != 1
                || meta.mode() & 0o777 != 0o600
                || meta.uid() != unsafe { libc::getuid() }
                || !envelope::modern(winner.text())
            {
                return None;
            }
            adopted = match origin {
                Origin::Checkout if !shared => {
                    worktree::untracked(root, path, signal)?;
                    worktree::ignored(root, path, signal)?.then_some(())?;
                    true
                }
                Origin::Shared => true,
                Origin::Primary if shared => false,
                _ => return None,
            };
            *reader = Some(winner);
        }
        Some(adopted)
    }

    pub(in crate::config::environment) fn apply(
        mut self,
        signal: &AtomicUsize,
        valid: impl Fn() -> Option<()>,
    ) -> Result<(Key, bool), Refusal> {
        self.checkout.check().ok_or(Refusal::Changed)?;
        let common = self.common.take();
        let guard = match &common {
            Some(dir) => Some(
                registry_lock::wait::acquire(
                    dir,
                    c".hack.secret.key.lock",
                    signal,
                    Duration::from_secs(10),
                )
                .map_err(|err| match err {
                    registry_lock::wait::Error::Timeout { recovery_busy } => {
                        Refusal::Locked(dir.path().join(".hack.secret.key.lock"), recovery_busy)
                    }
                    registry_lock::wait::Error::Changed => Refusal::Changed,
                })?,
            ),
            None => None,
        };
        self.publish(common.as_ref(), guard.as_ref(), signal, valid)
            .ok_or(Refusal::Changed)
    }

    fn publish(
        mut self,
        common: Option<&Directory>,
        guard: Option<&registry_lock::Claim<'_>>,
        signal: &AtomicUsize,
        valid: impl Fn() -> Option<()>,
    ) -> Option<(Key, bool)> {
        let root = self.checkout.path();
        self.checkout.check()?;
        let adopted = guard.is_some() && Self::adopt(&mut self.reader, root, self.shared, signal)?;
        let check = || {
            if let Some(guard) = guard {
                guard.owns()?;
            }
            self.stable(common, signal)?;
            valid()
        };
        check()?;
        if adopted {
            return Some((self.reader?, false));
        }
        let io_check =
            |res: Option<()>| res.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData));
        if let Some((prior, next)) = &self.ignore {
            let path = root.join(".gitignore");
            let validate = || {
                check()?;
                worktree::untracked(root, &root.join(FILE), signal)?;
                (Prior::read(&path)?.eq(prior)).then_some(())
            };
            validate()?;
            if prior.text.as_deref() != Some(next) {
                self.checkout
                    .publish_project(c".gitignore", next.as_bytes(), prior.perms(), || {
                        io_check(validate())
                    })
                    .ok()?;
            }
            if self.repo.is_some() && !worktree::ignored(root, &root.join(FILE), signal)? {
                return None;
            }
            if let Some(key) = self.reader.as_ref() {
                check()?;
                return (key.source == Source::File(Origin::Checkout, root.join(FILE)))
                    .then_some((self.reader?, false));
            }
        }
        let mut line = match &self.reader {
            Some(primary) => Zeroizing::new(primary.text().to_owned()),
            None => envelope::generate_key()?,
        };
        let destination = if self.shared { common? } else { &self.checkout };
        line.push('\n');
        let validate = || {
            check()?;
            if !self.shared {
                worktree::untracked(root, &root.join(FILE), signal)?;
                if self.repo.is_some() && !worktree::ignored(root, &root.join(FILE), signal)? {
                    return None;
                }
            }
            inputs::absent(&destination.path().join(FILE)).then_some(())
        };
        validate()?;
        destination
            .publish_ignored(c".hack.secret.key", line.as_bytes(), None, || {
                io_check(validate())
            })
            .ok()?;
        destination.sync().ok()?;
        if let Some(guard) = guard {
            guard.owns()?;
        }
        valid()?;
        let key = Request::default().resolve(root, signal)??;
        if key.text() != line.strip_suffix('\n')?
            || !matches!(&key.source,Source::File(_,p) if *p==destination.path().join(FILE))
        {
            return None;
        }
        Some((key, self.reader.is_none()))
    }
}
