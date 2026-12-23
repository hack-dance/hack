//! Select an existing reader key before stdin is consumed. The writer also
//! checks its authority to encrypt with that key at the publication boundary.
use super::{
    keys::{Key, Origin, Request, Source},
    yaml::Document,
    *,
};

pub(super) struct Authority {
    request: Request,
    key: Key,
    encrypt: bool,
    label: String,
    pub(super) created: bool,
}

pub(super) enum Refusal {
    Missing,
    Wrong,
    Variable,
    Unignored,
    Changed,
    Locked(PathBuf, bool),
    AlreadyEncrypted,
    Reincluded(PathBuf),
    Protection,
}
impl Refusal {
    pub(super) fn report(self, batch: bool, json: bool) -> io::Result<ExitCode> {
        let message = match (self, batch) {
            (Self::Reincluded(path), _) => {
                return output::closed(
                    json,
                    &format!(
                        "Refusing to use .hack.secret.key: git does not ignore it, so it could be committed. {} lists '.hack.secret.key', but a later rule in that file re-includes the key (for example '!.hack.secret.key'). Remove that rule, then retry; key contents are never included in this message.",
                        path.display()
                    ),
                );
            }
            (Self::Protection, _) => {
                return output::failure(
                    json,
                    "E_PATH_CONFLICT",
                    "Could not confirm all protected env layers. Inspect the selected layers before retrying.",
                );
            }
            (Self::AlreadyEncrypted, _) => {
                return output::failure(
                    json,
                    "E_ENV_KEY_MISSING",
                    "This project already has encrypted env values, and only the key that encrypted them can decrypt them. Copy .hack.secret.key from a machine or checkout that has it into this checkout, or set HACK_ENV_SECRET_KEY to that same key. Do not create a new key with \"hack env add --secret\": it cannot decrypt the existing values.",
                );
            }
            (Self::Locked(path, recovery), _) => {
                let lock = path.display();
                let stale = if recovery {
                    format!("{lock} and the directory {lock}.recovery")
                } else {
                    lock.to_string()
                };
                return output::failure(
                    json,
                    "E_LOCKED",
                    &format!(
                        "Timed out waiting for the project env key lock {lock}; nothing was written. Another hack command may be creating the key: retry when it finishes. If no other hack command is running, the lock is stale: remove {stale}, then retry."
                    ),
                );
            }
            (Self::Changed, _) => {
                return output::failure(
                    json,
                    "E_PATH_CONFLICT",
                    "Could not confirm the project env key. Inspect the selected checkout and its ignore rules before retrying.",
                );
            }
            (Self::Missing, _) => {
                return output::failure(
                    json,
                    "E_ENV_KEY_MISSING",
                    "No project env key at the location given by --key-file or --key-env: the file is missing or empty, or the variable is unset or empty. Key discovery is skipped while an override is given; key contents are never included in this message.",
                );
            }
            (Self::Wrong, true) => {
                "Refusing to hydrate: a secret already in the machine-local env layer does not decrypt under the project env key, or no key is available. Restore the matching .hack.secret.key and retry. No env layer was changed."
            }
            (Self::Variable, true) => {
                "Refusing to hydrate secrets: HACK_ENV_SECRET_KEY is set but no .hack.secret.key exists, and creating one would replace that key for every layer. Store the same key in .hack.secret.key and retry. No env layer was changed."
            }
            (Self::Wrong, false) => {
                "Refusing to store a secret: a secret already in this env layer does not decrypt under the project env key, or no key is available, and a value encrypted under another key would leave the layer with mixed keys. Restore the matching .hack.secret.key (or set HACK_ENV_SECRET_KEY to it) and retry; nothing was written. `hack doctor` reports the layer."
            }
            (Self::Variable, false) => {
                "Refusing to store a secret: HACK_ENV_SECRET_KEY is set but no .hack.secret.key exists. A new key file would be used instead of that key, so existing secrets would stop decrypting. To use that key for this run, retry with --key-env HACK_ENV_SECRET_KEY; to keep it, store the same key in .hack.secret.key (owner-only, untracked) and retry. Nothing was written."
            }
            (Self::Unignored, _) => {
                "Refusing to encrypt with the key file given by --key-file: it is inside a git checkout that does not ignore it (or git cannot say), so a later commit could publish the key. Move it outside the checkout or add it to .gitignore; key contents are never included in this message."
            }
        };
        output::closed(json, message)
    }
}

// Primary-key adoption, initial creation and changes to Git exclusions
// still belong to the migration owner, before this writer takes input.
pub(super) fn eligible(
    key: &Key,
    root: &Path,
    signal: &AtomicUsize,
) -> Option<Result<(), Refusal>> {
    match &key.source {
        Source::Variable(Origin::Default, _) => return Some(Err(Refusal::Variable)),
        Source::Variable(Origin::Override, _) => (),
        Source::File(Origin::Primary, _) => return None,
        Source::File(Origin::Shared, path) => {
            let repo = worktree::repository(root, signal)??;
            if path.parent() != Some(repo.common()) || !repo.unchanged(signal) {
                return None;
            }
        }
        Source::File(origin, path) => {
            let resolved = fs::canonicalize(path).ok()?;
            if resolved != *path {
                return None;
            }
            let parent = resolved.parent()?;
            if let Some(repo) = worktree::repository(parent, signal)? {
                if !path.starts_with(repo.common()) {
                    worktree::untracked(&repo.root, path, signal)?;
                    if !worktree::ignored(&repo.root, path, signal)? {
                        if *origin == Origin::Override {
                            return Some(Err(Refusal::Unignored));
                        }
                        return None;
                    }
                }
                if !repo.unchanged(signal) {
                    return None;
                }
            }
        }
        _ => return None,
    }
    if matches!(
        key.source,
        Source::Variable(Origin::Override, _) | Source::File(Origin::Override, _)
    ) && Request::default()
        .resolve(root, signal)?
        .is_some_and(|found| found.text() != key.text())
    {
        return Some(Err(Refusal::Wrong));
    }
    Some(Ok(()))
}

pub(super) enum Prepared {
    Ready(Option<Authority>),
    Install(Box<keys::Install>, String),
}

impl Prepared {
    pub(super) fn finish(
        self,
        plan: &write::Write<'_>,
        signal: &AtomicUsize,
    ) -> Result<Option<Authority>, Refusal> {
        match self {
            Self::Ready(owner) => Ok(owner),
            Self::Install(installation, label) => {
                let (key, created) = installation.apply(signal, || plan.check(signal))?;
                let authority = Authority {
                    request: Request::default(),
                    key,
                    encrypt: true,
                    label,
                    created,
                };
                authority
                    .check(&plan.selected.project.root, signal)
                    .ok_or(Refusal::Changed)?;
                Ok(Some(authority))
            }
        }
    }
}

pub(super) fn install_required(
    root: &Path,
    key: Option<&Key>,
    signal: &AtomicUsize,
) -> Option<bool> {
    Some(match key.map(|k| &k.source) {
        None | Some(Source::File(Origin::Primary, _)) => true,
        Some(Source::File(Origin::Checkout, path)) => {
            worktree::repository(root, signal)?.is_some() && !worktree::ignored(root, path, signal)?
        }
        _ => false,
    })
}

impl Authority {
    pub(super) fn protect(
        root: &Path,
        label: String,
        reader: &Key,
        signal: &AtomicUsize,
    ) -> Option<Self> {
        let request = Request::default();
        let key = request.resolve(root, signal)??;
        if &key != reader {
            return None;
        }
        if !matches!(key.source, Source::Variable(Origin::Default, _)) {
            eligible(&key, root, signal)?.ok()?;
        }
        Some(Self {
            request,
            key,
            encrypt: true,
            label,
            created: false,
        })
    }

    pub(super) fn prepare(
        cmd: &Invocation,
        plan: &write::Write<'_>,
        doc: &Document,
        except: Option<(&str, &str)>,
        signal: &AtomicUsize,
    ) -> Option<Result<Prepared, Refusal>> {
        let root = &plan.selected.project.root;
        let encrypt = plan.encrypting();
        let request = Request::parse(cmd)?;
        let existing = doc.has_secrets();
        if !encrypt && (except.is_some() || !existing) {
            return Some(Ok(Prepared::Ready(None)));
        }
        let label = doc.label(cmd.flag("local") || cmd.path == "env hydrate");
        let key = request.resolve(root, signal)?;
        if existing && !doc.opens(key.as_ref().map(Key::text), &label, except) {
            return Some(Err(Refusal::Wrong));
        }
        if encrypt
            && cmd.value("key-file").is_none()
            && cmd.value("key-env").is_none()
            && install_required(root, key.as_ref(), signal)?
        {
            return Some(
                keys::Install::prepare(root, key, signal)?
                    .map(|job| Prepared::Install(Box::new(job), label)),
            );
        }
        let Some(key) = key else {
            return Some(Err(Refusal::Missing));
        };
        if encrypt && let Err(e) = eligible(&key, root, signal)? {
            return Some(Err(e));
        }
        Some(Ok(Prepared::Ready(Some(Self {
            request,
            key,
            encrypt,
            label,
            created: false,
        }))))
    }
    pub(super) fn check(&self, root: &Path, signal: &AtomicUsize) -> Option<()> {
        if self.request.resolve(root, signal)?? != self.key {
            return None;
        }
        if self.encrypt && !matches!(self.key.source, Source::Variable(Origin::Default, _)) {
            eligible(&self.key, root, signal)?.ok()?;
        }
        Some(())
    }
    pub(super) fn store(
        &self,
        doc: &mut Document,
        scope: &str,
        name: &str,
        value: String,
    ) -> Option<yaml::Cell> {
        if !self.encrypt {
            return Some(yaml::Cell::Plain(value));
        }
        let value = zeroize::Zeroizing::new(value);
        doc.encrypted(self.key.text(), &self.label, scope, name, &value)
    }
}
