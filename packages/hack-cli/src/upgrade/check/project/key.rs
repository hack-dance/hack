//! Inspect key shape, ownership and exposure. Never include input bytes
//! in the report or execute the recovery commands it suggests.
mod doctor;
use super::{Finding, Status};
use crate::{settings, worktree};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
pub(crate) use doctor::report as doctor_report;
use std::{
    collections::{BTreeSet, VecDeque},
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
    time::Instant,
};
use zeroize::Zeroizing;

pub(in crate::upgrade) const NAME: &str = ".hack.secret.key";
const REPLACE: &str = "keep a recoverable copy of the old key outside every git checkout, then remove it: 'install -d -m 700 ~/.hack/retired-keys && d=\"$(cd ~/.hack/retired-keys && pwd -P)\" && while [ ! -e \"$d/.git\" ] && [ ! -L \"$d/.git\" ] && [ \"$d\" != / ]; do d=\"$(dirname \"$d\")\"; done && [ ! -e \"$d/.git\" ] && [ ! -L \"$d/.git\" ] && k=\"$(mktemp ~/.hack/retired-keys/hack-secret-key.XXXXXXXX)\" && cat .hack.secret.key > \"$k\" && rm .hack.secret.key' (it stops without copying if ~/.hack/retired-keys or any directory above it holds a .git entry; then copy the key to a private directory outside any checkout yourself). Then re-add each secret with '<value-source> | hack env add KEY --secret --value-stdin' (or omit the value in a terminal for a hidden prompt); Hack generates a new 256-bit key. Delete the retired copy only once every secret decrypts under the new key.";
const LINK: &str = "after confirming the link target is your key: t=\"$(readlink -f .hack.secret.key)\" && [ -f \"$t\" ] && rm .hack.secret.key && (umask 077 && cp \"$t\" .hack.secret.key) && chmod 600 .hack.secret.key";
const IGNORE: &str = "printf '\\n%s\\n' .hack.secret.key >> .gitignore, then confirm 'git status' no longer lists .hack.secret.key.";
const READD: &str = "re-add each secret with '<value-source> | hack env add KEY --secret --value-stdin' (or omit the value in a terminal for a hidden prompt)";
const PRIMARY: &str = "Run 'hack doctor' in the primary checkout and follow its env key guidance.";
const PUBLIC: &[&str] = &[
    "public", "static", "dist", "build", "out", "www", "_site", ".next", ".output",
];

pub(in crate::upgrade) fn candidates(
    root: &Path,
    signal: &AtomicUsize,
) -> Vec<(&'static str, PathBuf)> {
    let mut keys = vec![("local", root.join(NAME))];
    if let Some(Some(repo)) = worktree::repository(root, signal) {
        keys.push(("shared", repo.common().join(NAME)));
        if let Some(Some(linked)) = worktree::linked(root, signal) {
            keys.push(("primary", linked.primary.join(NAME)));
        }
    }
    keys
}

fn canonical_key(s: &str) -> bool {
    s.len() == 43
        && URL_SAFE_NO_PAD
            .decode(s)
            .is_ok_and(|v| Zeroizing::new(v).len() == 32)
}
fn strength(text: &str) -> Option<&'static str> {
    if let Some(s) = text.strip_prefix("hack-env-key-v2:") {
        let valid = canonical_key(s);
        return (!valid).then_some("env-key-malformed-v2");
    }
    if text.len() == 43
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    {
        return None;
    }
    let n = text.chars().count();
    if n < 43 {
        return Some("env-key-wrong-length");
    }
    let mut symbols = Zeroizing::new(text.chars().map(u32::from).collect::<Vec<_>>());
    symbols.sort_unstable();
    let mut distinct = 0;
    let mut bits = 0.0;
    for group in symbols.chunk_by(|a, b| a == b) {
        distinct += 1;
        let count = group.len() as f64;
        bits -= count * (count / n as f64).log2();
    }
    (distinct < 8 || bits < 128.0).then_some("env-key-low-entropy")
}

struct Issue {
    subject: String,
    code: &'static str,
    status: Status,
    remedy: String,
}

fn remedy(role: &str, code: &str) -> String {
    if role == "primary" {
        return PRIMARY.into();
    }
    let path = if role == "shared" {
        r#""$(git rev-parse --git-common-dir)/.hack.secret.key""#
    } else {
        NAME
    };
    match code{
        "env-key-symlink"=>LINK.replace(NAME,path),
        "env-key-not-regular"=>format!("ls -ld {path}"),
        "env-key-unreadable"=>format!("ls -l {path}"),
        "env-key-weak-permissions"=>format!("chmod 600 {path}"),
        "env-key-wrong-owner"=>format!("sudo chown \"$(id -u)\" {path}"),
        "env-key-malformed-v2" if role=="env"=>"set HACK_ENV_SECRET_KEY to the project's complete key; the value starts with the v2 prefix but is not a complete v2 key.".into(),
        "env-key-malformed-v2"=>format!("restore {path} from where you keep the project key; the file starts with the v2 prefix but is not a complete v2 key"),
        _ if role=="env"=>format!("keep the current value somewhere private until every secret is re-added, set HACK_ENV_SECRET_KEY to a 256-bit key such as the output of 'openssl rand -base64 32', then {READD}."),
        _=>REPLACE.replace(NAME,path),
    }
}

#[derive(Default)]
struct Inspection {
    issues: Vec<Issue>,
    present: bool,
    selected: bool,
    format: Option<&'static str>,
}

impl Inspection {
    fn classify(&mut self, role: &str, text: &str) {
        let issue = strength(text);
        if !self.selected && !text.is_empty() {
            self.selected = true;
            self.format = if issue == Some("env-key-malformed-v2") {
                None
            } else if text.starts_with("hack-env-key-v2:") {
                Some("v2")
            } else if canonical_key(text) {
                Some("legacy")
            } else {
                Some("legacy-typed")
            };
        }
        if let Some(code) = issue {
            self.check(role, code);
        }
    }

    fn check(&mut self, role: &str, code: &'static str) {
        let status = match code {
            "env-key-weak-permissions"
            | "env-key-wrong-owner"
            | "env-key-wrong-length"
            | "env-key-low-entropy" => Status::Warn,
            _ => Status::Blocker,
        };
        self.issues.push(Issue {
            code,
            status,
            subject: match role {
                "shared" => format!("<git-common-dir>/{NAME}"),
                "primary" => format!("<primary-checkout>/{NAME}"),
                "env" => "$HACK_ENV_SECRET_KEY".into(),
                _ => NAME.into(),
            },
            remedy: remedy(role, code),
        });
    }

    fn file(&mut self, role: &str, path: &Path) -> bool {
        let meta = match path.symlink_metadata() {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return false;
            }
            Err(_) => {
                self.check(role, "env-key-unreadable");
                self.selected = true;
                return true;
            }
            Ok(m) => m,
        };
        if !meta.is_file() {
            self.check(
                role,
                if meta.is_symlink() {
                    "env-key-symlink"
                } else {
                    "env-key-not-regular"
                },
            );
            self.selected = true;
            return true;
        }
        // SAFETY: getuid has no preconditions.
        if meta.uid() != unsafe { libc::getuid() } {
            self.check(role, "env-key-wrong-owner")
        }
        if meta.mode() & 0o077 != 0 {
            self.check(role, "env-key-weak-permissions")
        }
        match settings::read_regular(path, 1024 * 1024) {
            Ok(bytes) => {
                let data = Zeroizing::new(bytes);
                if let Ok(text) = std::str::from_utf8(&data) {
                    self.classify(role, settings::trim(text));
                } else {
                    self.check(role, "env-key-unreadable");
                    self.selected = true;
                }
            }
            Err(_) => {
                self.check(role, "env-key-unreadable");
                self.selected = true;
            }
        }
        true
    }

    fn exposure(&mut self, relative: &str, public: bool) {
        let portable = !relative.starts_with(['-', '/'])
            && !relative.split('/').any(|p| p == "..")
            && relative
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b));
        let (code, remedy) = if public {
            (
                "env-key-public-path",
                if portable {
                    format!(
                        "rm -- {relative}, then rotate the key: a published copy is not secret."
                    )
                } else {
                    "Remove the key copy from the public artifact directory, then rotate the key: a published copy is not secret.".into()
                },
            )
        } else {
            (
                "env-key-tracked",
                if portable {
                    format!(
                        "git rm --cached -- {relative}, then rotate the key: a committed key is not secret."
                    )
                } else {
                    "Untrack the committed key copy with 'git rm --cached', then rotate the key: a committed key is not secret.".into()
                },
            )
        };
        self.issues.push(Issue {
            code,
            status: Status::Blocker,
            subject: if portable {
                relative.into()
            } else {
                format!("<unprintable-path>/{NAME}")
            },
            remedy,
        })
    }

    fn public(&mut self, root: &Path, deadline: Instant) {
        let inspect = |state: &mut Self, dir: &Path| {
            let key = dir.join(NAME);
            if !key.symlink_metadata().is_err_and(|e| {
                matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                )
            }) && let Ok(path) = key.strip_prefix(root)
            {
                state.exposure(&path.to_string_lossy(), true)
            }
        };
        for name in PUBLIC {
            inspect(self, &root.join(name))
        }
        let mut queue = VecDeque::from([(root.to_owned(), 0)]);
        let mut budget = 100_000usize;
        for _ in 0..4096 {
            if budget == 0 || Instant::now() >= deadline {
                break;
            }
            let Some((path, depth)) = queue.pop_front() else {
                break;
            };
            let Ok(entries) = fs::read_dir(&path) else {
                continue;
            };
            let mut dirs = Vec::new();
            for item in entries.take(budget).flatten() {
                budget -= 1;
                if item.file_type().is_ok_and(|t| t.is_dir())
                    && !matches!(item.file_name().to_str(), Some(".git" | "node_modules"))
                {
                    dirs.push(item.path());
                }
            }
            dirs.sort();
            for dir in dirs {
                if depth > 0
                    && dir
                        .file_name()
                        .and_then(|d| d.to_str())
                        .is_some_and(|s| PUBLIC.contains(&s))
                {
                    inspect(self, &dir)
                }
                if depth + 1 < 6 {
                    queue.push_back((dir, depth + 1))
                }
            }
        }
    }

    fn finding(mut self, root: &str) -> Finding {
        self.issues.sort_by_key(|i| i.status);
        let Some(first) = self.issues.first() else {
            return Finding::new(
                "env-key",
                Status::Ok,
                if self.present {
                    "Env key present, private and untracked."
                } else {
                    "No env key file (whether one is needed is the env-secrets check)."
                },
            );
        };
        let codes = self.issues.iter().map(|i| i.code).collect::<Vec<_>>();
        let mut f = Finding::new(
            "env-key",
            first.status,
            format!("Env key: {}.", codes.join(", ")),
        )
        .args(&["doctor", "--path", root])
        .action(format!("In the project root: {}", first.remedy));
        if codes.iter().all(|c| *c == "env-key-weak-permissions") {
            f.apply_fix = Some("env-key-permissions")
        }
        f
    }
}

pub(in crate::upgrade) fn inspect(root: &Path, signal: &AtomicUsize, deadline: Instant) -> Finding {
    collect(root, signal, deadline).finding(&root.to_string_lossy())
}

fn collect(root: &Path, signal: &AtomicUsize, deadline: Instant) -> Inspection {
    let mut state = Inspection::default();
    let mut seen = BTreeSet::new();
    let mut local = false;
    for (role, path) in candidates(root, signal) {
        if !seen.insert(path.clone()) {
            continue;
        }
        let found = state.file(role, &path);
        state.present |= found;
        local |= found && role == "local";
    }
    if local && worktree::ignored(root, &root.join(NAME), signal) == Some(false) {
        state.issues.push(Issue {
            code: "env-key-unignored",
            status: Status::Warn,
            subject: NAME.into(),
            remedy: IGNORE.into(),
        });
    }
    if let Some(paths) = worktree::git(
        root,
        &["ls-files", "-z", "--", ":(glob)**/.hack.secret.key"],
        signal,
    ) {
        for path in paths.split_terminator('\0').collect::<BTreeSet<_>>() {
            if path == NAME || path.ends_with("/.hack.secret.key") {
                state.exposure(path, false)
            }
        }
    }
    state.public(root, deadline);
    if !state.selected
        && let Ok(text) = std::env::var("HACK_ENV_SECRET_KEY").map(Zeroizing::new)
        && !settings::trim(&text).is_empty()
    {
        state.present = true;
        state.classify("env", settings::trim(&text));
    }
    state
}
