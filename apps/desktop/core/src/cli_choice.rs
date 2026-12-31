//! Which Hack CLI the app runs (HACK-2283).
//!
//! Stable Hack is `hack` on PATH. A prerelease channel installs beside it as
//! `hack-next` (on PATH, or `~/.hack-next/bin/hack-next`), and each of its
//! versions keeps its own home, hackd and registry. The app runs one CLI at
//! a time and reads the hackd that CLI reports, so it must know which CLI
//! that is: it discovers both kinds and prefers a supported version. A
//! compatible saved choice wins, then stable, then the prerelease.
//!
//! A graphical login can omit the user's `~/.local/bin` from PATH. Both
//! launcher names are also checked there, under the same ownership and
//! interpreter checks. Only installs no other user can change are offered.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Stable or a prerelease channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    Stable,
    Prerelease,
}

impl Channel {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Prerelease => "prerelease",
        }
    }
}

/// One Hack CLI on this machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Install {
    /// The command name: `hack` or `hack-next`.
    pub name: String,
    pub channel: Channel,
    /// Absolute path, as found (a launcher, not what it resolves to).
    pub path: PathBuf,
}

impl Install {
    /// Directory links can give one manager two visible paths. A link to
    /// the executable alone may instead select another root via its argv[0].
    pub(crate) fn same_launcher_as(&self, other: &Path) -> bool {
        let directory = |path: &Path| path.parent().and_then(|p| p.canonicalize().ok());
        self.path == other
            || (self.path.file_name() == other.file_name()
                && matches!((directory(&self.path), directory(other)), (Some(a), Some(b)) if a == b))
    }

    /// A launcher named `hack` may forward to a preview. Keep its real
    /// command name and path even when the version identifies a prerelease.
    fn observe_version(&mut self, version: &str) {
        if self.name == "hack"
            && let Ok(v) = semver::Version::parse(version)
        {
            self.channel = if v.pre.is_empty() {
                Channel::Stable
            } else {
                Channel::Prerelease
            };
        }
    }
}

/// The installs found and the one the app runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Choice {
    pub installs: Vec<Install>,
    pub selected: Option<Install>,
    /// CLIs found but refused: another user can change them.
    pub rejected: Vec<PathBuf>,
    compatible: Vec<PathBuf>,
    saved: Option<PathBuf>,
}

impl Choice {
    /// Discover installs from this process's PATH and home, and apply the
    /// saved choice.
    #[must_use]
    pub fn load() -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let saved = settings_path().and_then(|p| read_saved(&p));
        let (installs, rejected) = discover_with_saved(
            std::env::var_os("PATH").as_deref(),
            home.as_deref(),
            saved.as_deref(),
            trusted,
        );
        Self {
            rejected,
            ..Self::pick(installs, saved.as_deref()).prefer_supported(|install| {
                let runner = crate::runner::CliRunner::new(&install.path)
                    .with_env("HACK_DAEMON_AUTOSTART_DISABLE", "1");
                let timeout = std::time::Duration::from_secs(5);
                let version = runner.version(timeout).ok()?;
                if crate::setup::supported_cli(&version)
                    && !crate::source::doctor_options(&runner, timeout)
                        .is_ok_and(|options| options.missing_setup_option().is_none())
                {
                    return None;
                }
                Some(version)
            })
        }
    }

    /// Keep the normal preference order among compatible installs. If none
    /// qualify, show the first known mismatch before an unreadable install.
    fn prefer_supported(mut self, version: impl Fn(&Install) -> Option<String>) -> Self {
        if self.installs.len() < 2 {
            return self;
        }
        self.compatible.clear();
        let mut mismatch = None;
        for install in &mut self.installs {
            let Some(found) = version(install) else {
                continue;
            };
            if crate::setup::supported_cli(&found) {
                install.observe_version(&found);
                self.compatible.push(install.path.clone());
            } else if mismatch.is_none() || self.selected.as_ref() == Some(install) {
                mismatch = Some(install.clone());
            }
        }
        let compatible = self
            .installs
            .iter()
            .filter(|i| self.compatible.contains(&i.path));
        if let Some(install) = preferred(compatible, self.saved.as_deref())
            .cloned()
            .or(mismatch)
        {
            self.selected = Some(install);
        }
        self
    }

    /// Choose among `installs`: the saved path when it is still one of them,
    /// else stable, else the first prerelease.
    #[must_use]
    pub fn pick(installs: Vec<Install>, saved: Option<&Path>) -> Self {
        let selected = preferred(installs.iter(), saved).cloned();
        Self {
            installs,
            selected,
            rejected: Vec::new(),
            compatible: Vec::new(),
            saved: saved.map(Path::to_owned),
        }
    }

    /// Refresh the channel when the normal version read completes. This
    /// also covers one launcher (no comparison at startup) and upgrades
    /// in place. Never change the user's selected path on a status read.
    pub(crate) fn observe_version(&mut self, path: &Path, version: &str) {
        for install in self.selected.iter_mut().chain(&mut self.installs) {
            if install.path == path {
                install.observe_version(version);
            }
        }
    }

    pub(crate) fn saved_selection(&self) -> Option<&Path> {
        self.selected
            .as_ref()
            .map(|i| i.path.as_path())
            .filter(|path| Some(*path) == self.saved.as_deref())
    }

    /// The other installs found on this machine.
    pub fn others(&self) -> impl Iterator<Item = &Install> {
        self.installs
            .iter()
            .filter(move |i| Some(*i) != self.selected.as_ref())
    }

    /// Start after the current install so a single switch button can
    /// reach every confirmed compatible choice, even with three or more.
    pub fn compatible_alternatives(&self) -> impl Iterator<Item = &Install> {
        let at = self
            .installs
            .iter()
            .position(|i| Some(i) == self.selected.as_ref());
        let (before, after) = self.installs.split_at(at.unwrap_or(0));
        after.iter().chain(before).filter(move |i| {
            Some(*i) != self.selected.as_ref() && self.compatible.contains(&i.path)
        })
    }

    /// Select `path` (one of the installs) and save it as the choice.
    ///
    /// # Errors
    /// `path` is not a discovered install, or the settings file could not
    /// be written (the selection still applies for this session).
    pub fn select(&mut self, path: &Path) -> Result<(), String> {
        let install = self
            .installs
            .iter()
            .find(|i| i.path == path)
            .cloned()
            .ok_or_else(|| format!("{} is not a Hack CLI the app found", path.display()))?;
        self.selected = Some(install);
        let file = settings_path().ok_or("no settings folder (HOME is unset)")?;
        write_saved(&file, path).map_err(|e| format!("could not save the choice: {e}"))?;
        self.saved = Some(path.to_owned());
        Ok(())
    }
}

/// For equal ranks keep discovery order, including PATH precedence.
fn preferred<'a>(
    installs: impl Iterator<Item = &'a Install>,
    saved: Option<&Path>,
) -> Option<&'a Install> {
    installs.min_by_key(|i| {
        (
            Some(i.path.as_path()) != saved,
            i.channel != Channel::Stable,
        )
    })
}

/// Every install found in search order, each launcher path once, and
/// the files `is_trusted` refused.
pub fn discover(
    path_env: Option<&std::ffi::OsStr>,
    home: Option<&Path>,
    is_trusted: impl Fn(&Path) -> bool,
) -> (Vec<Install>, Vec<PathBuf>) {
    discover_with_saved(path_env, home, None, is_trusted)
}

fn discover_with_saved(
    path_env: Option<&std::ffi::OsStr>,
    home: Option<&Path>,
    saved: Option<&Path>,
    is_trusted: impl Fn(&Path) -> bool,
) -> (Vec<Install>, Vec<PathBuf>) {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    let mut rejected = Vec::new();
    let mut consider = |dir: &Path, name: &str, channel| {
        // Never split HOME into multiple search directories. Keep distinct
        // aliases: the channel launcher locates its manager relative to $0.
        let Some(path) = std::env::join_paths([dir])
            .ok()
            .and_then(|one| crate::runner::resolve_on_path(name, Some(&one)))
        else {
            return;
        };
        if !seen.insert(path.clone()) {
            return;
        }
        if is_trusted(&path) {
            out.push(Install {
                name: name.into(),
                channel,
                path,
            });
        } else {
            rejected.push(path);
        }
    };
    let names = [
        ("hack", Channel::Stable),
        ("hack-next", Channel::Prerelease),
    ];
    for dir in path_env
        .into_iter()
        .flat_map(std::env::split_paths)
        .filter(|p| p.is_absolute())
    {
        for (name, channel) in names {
            consider(&dir, name, channel);
        }
    }
    if let Some(home) = home.filter(|h| h.is_absolute()) {
        consider(&home.join(".hack/bin"), "hack", Channel::Stable);
        consider(
            &home.join(".hack-next/bin"),
            "hack-next",
            Channel::Prerelease,
        );
        for (name, channel) in names {
            consider(&home.join(".local/bin"), name, channel);
        }
    }
    // A graphical launch may not inherit the PATH where the user chose
    // a custom installation. Recheck only that launcher, never its siblings.
    if let Some(path) = saved.filter(|p| p.is_absolute())
        && let Some(dir) = path.parent()
        && !dir
            .components()
            .any(|c| c == std::path::Component::ParentDir)
        && let Some((name, channel)) = names
            .into_iter()
            .find(|(name, _)| dir.join(name).as_os_str() == path.as_os_str())
    {
        consider(dir, name, channel);
    }
    (out, rejected)
}

/// No other user can change the file or the directories above it.
fn trusted(path: &Path) -> bool {
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    crate::source::trusted_tool_path(path, uid, false)
        .is_some_and(|real| crate::source::trusted_interpreter(&real, uid, 4, false))
}

/// The app's settings file: `~/Library/Application Support/dance.hack.desktop`
/// on macOS, `$XDG_CONFIG_HOME/hack-desktop` (else `~/.config/hack-desktop`)
/// elsewhere.
#[must_use]
pub fn settings_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute())?;
    let dir = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/dance.hack.desktop")
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|d| d.is_absolute())
            .unwrap_or_else(|| home.join(".config"))
            .join("hack-desktop")
    };
    Some(dir.join("settings.json"))
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    cli: Option<PathBuf>,
}

/// Only owner-controlled settings can nominate a launcher outside PATH.
#[must_use]
pub fn read_saved(file: &Path) -> Option<PathBuf> {
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    if !crate::doctor_plugins::guarded_names(file, uid, &mut 64, false) || !file.is_file() {
        return None;
    }
    let text = std::fs::read_to_string(file).ok()?;
    serde_json::from_str::<Saved>(&text).ok()?.cli
}

/// Save `cli` as the choice: a private folder, written atomically.
///
/// # Errors
/// The folder or file could not be written.
pub fn write_saved(file: &Path, cli: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
    let dir = file
        .parent()
        .ok_or_else(|| std::io::Error::other("settings file has no folder"))?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let body = serde_json::to_vec_pretty(&Saved {
        cli: Some(cli.to_path_buf()),
    })
    .map_err(std::io::Error::other)?;
    let tmp = dir.join(format!(".settings.{}.tmp", std::process::id()));
    {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(&body)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn tree(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hack-cli-choice-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        use std::os::unix::fs::DirBuilderExt as _;
        std::fs::DirBuilder::new().mode(0o700).create(&d).unwrap();
        d
    }

    fn exe(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn both_installs_are_found_stable_first_and_the_saved_one_wins() {
        let t = tree("both");
        let bin = t.join("bin");
        exe(&bin.join("hack"));
        let home = t.join("home");
        exe(&home.join(".hack-next/bin/hack-next"));
        let (found, _) = discover(Some(bin.as_os_str()), Some(&home), |_| true);
        assert_eq!(
            found
                .iter()
                .map(|i| (i.name.as_str(), i.channel))
                .collect::<Vec<_>>(),
            [
                ("hack", Channel::Stable),
                ("hack-next", Channel::Prerelease)
            ]
        );
        let default = Choice::pick(found.clone(), None);
        assert_eq!(default.selected.as_ref().unwrap().channel, Channel::Stable);
        assert_eq!(default.others().count(), 1);
        let next = home.join(".hack-next/bin/hack-next");
        let saved = Choice::pick(found.clone(), Some(&next));
        assert_eq!(saved.selected.as_ref().unwrap().path, next);
        // A saved path that is no longer installed falls back to stable.
        let gone = Choice::pick(found, Some(Path::new("/nowhere/hack-next")));
        assert_eq!(gone.selected.unwrap().channel, Channel::Stable);
        std::fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn a_saved_custom_install_survives_a_graphical_login_without_its_path() {
        let home = tree("custom");
        let old = home.join(".hack/bin/hack");
        let preview = home.join("custom preview/bin/hack-next");
        let sibling = preview.with_file_name("hack");
        for file in [&old, &preview, &sibling] {
            exe(file);
        }
        let file = home.join("config/settings.json");
        write_saved(&file, &preview).unwrap();
        let saved = read_saved(&file);
        let (found, refused) = discover_with_saved(None, Some(&home), saved.as_deref(), |_| true);
        assert!(refused.is_empty());
        assert_eq!(found.len(), 2);
        assert!(found.iter().all(|i| i.path != sibling));
        let choice = Choice::pick(found, saved.as_deref()).prefer_supported(|i| {
            Some(
                if i.path == old {
                    "4.2.1"
                } else {
                    "5.0.0-next.1"
                }
                .into(),
            )
        });
        assert_eq!(choice.saved_selection(), Some(preview.as_path()));
        assert_eq!(choice.selected.unwrap().channel, Channel::Prerelease);
        let (found, rejected) =
            discover_with_saved(None, Some(&home), Some(&preview), |p| p != preview);
        assert_eq!(rejected, [preview]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, old);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o666)).unwrap();
        assert!(read_saved(&file).is_none());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_saved_choice_does_not_expand_the_search_path() {
        let home = tree("off-path");
        let launcher = home.join("channel/bin/hack");
        exe(&launcher);
        let other = launcher.with_file_name("other");
        exe(&other);
        let joined = home.join("channel/bin:extra/hack");
        exe(&joined);
        for invalid in [
            &other,
            &joined,
            Path::new("channel/bin/hack"),
            &home.join("channel/../channel/bin/hack"),
            &home.join("missing/hack-next"),
        ] {
            assert!(
                discover_with_saved(None, None, Some(invalid), |_| true)
                    .0
                    .is_empty()
            );
        }
        let path = launcher.parent().unwrap().as_os_str();
        let (found, _) = discover_with_saved(Some(path), None, Some(&launcher), |_| true);
        assert_eq!(found.len(), 1);
        std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(
            discover_with_saved(None, None, Some(&launcher), |_| true)
                .0
                .is_empty()
        );
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn finder_finds_the_local_launcher_when_the_standard_installs_do_not_work() {
        let home = tree("finder home");
        let old = home.join(".hack/bin/hack");
        let local = home.join(".local/bin/hack");
        let broken = home.join(".hack-next/bin/hack-next");
        for file in [&old, &local, &broken] {
            exe(file);
        }
        let path = home.join("system/bin");
        let (found, rejected) = discover(Some(path.as_os_str()), Some(&home), |_| true);
        assert!(rejected.is_empty());
        let choice = Choice::pick(found, Some(&old)).prefer_supported(|i| {
            if i.path == old {
                Some("4.2.1".into())
            } else if i.path == local {
                Some("5.0.0-next.40".into())
            } else {
                None
            }
        });
        let selected = choice.selected.as_ref().unwrap();
        assert_eq!(selected.path, local);
        assert_eq!(selected.name, "hack");
        assert_eq!(selected.channel, Channel::Prerelease);
        assert!(choice.saved_selection().is_none());
        assert_eq!(choice.compatible_alternatives().count(), 0);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn local_install_uses_the_same_trust_and_deduplication_as_path() {
        let home = tree("local");
        let local = home.join(".local/bin");
        let alias = local.join("hack");
        let preview = local.join("hack-next");
        exe(&alias);
        exe(&preview);
        let (found, refused) = discover(None, Some(&home), |p| p != alias);
        assert_eq!(refused.as_slice(), std::slice::from_ref(&alias));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, preview);
        assert_eq!(found[0].channel, Channel::Prerelease);

        let (found, _) = discover(Some(local.as_os_str()), Some(&home), |_| true);
        assert_eq!(found.len(), 2);
        std::fs::set_permissions(&alias, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(discover(None, Some(&home), |_| true).0.len(), 1);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn an_explicit_preview_precedes_a_local_alias_of_the_same_channel() {
        let home = tree("two-previews");
        let custom = home.join("custom root/bin/hack-next");
        let local = home.join(".local/bin/hack");
        exe(&custom);
        exe(&local);
        let (installs, _) = discover(custom.parent().map(Path::as_os_str), Some(&home), |_| true);
        let choose = |saved| {
            Choice::pick(installs.clone(), saved).prefer_supported(|_| Some("5.0.0-next.40".into()))
        };
        assert_eq!(choose(None).selected.unwrap().path, custom);
        assert_eq!(choose(Some(&local)).selected.unwrap().path, local);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_preview_named_hack_yields_to_stable_unless_selected() {
        let home = tree("preview-alias");
        let preview = home.join(".local/bin/hack");
        let stable = home.join(".hack/bin/hack");
        exe(&preview);
        exe(&stable);
        let choose = |saved: Option<&Path>| {
            let (found, _) = discover(preview.parent().map(Path::as_os_str), Some(&home), |_| true);
            Choice::pick(found, saved).prefer_supported(|i| {
                Some(
                    if i.path == preview {
                        "5.0.0-next.40"
                    } else {
                        "5.0.0"
                    }
                    .into(),
                )
            })
        };
        let default = choose(None);
        assert_eq!(default.selected.as_ref().unwrap().path, stable);
        assert_eq!(
            default.compatible_alternatives().next().unwrap().channel,
            Channel::Prerelease
        );
        let explicit = choose(Some(&preview));
        assert_eq!(explicit.saved_selection(), Some(preview.as_path()));
        assert_eq!(explicit.selected.unwrap().channel, Channel::Prerelease);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_broken_alias_cannot_hide_a_working_saved_launcher() {
        let home = tree("aliases");
        let real = home.join(".hack-next/bin/hack-next");
        let alias = home.join("bin/hack-next");
        exe(&real);
        std::fs::create_dir_all(alias.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let (found, _) = discover(alias.parent().map(Path::as_os_str), Some(&home), |_| true);
        let choose = |saved| {
            Choice::pick(found.clone(), saved)
                .prefer_supported(|i| (i.path == real).then(|| "5.0.0-next.40".to_owned()))
        };
        let chosen = choose(None).selected.unwrap();
        assert_eq!(chosen.path, real);
        assert!(!chosen.same_launcher_as(&alias));
        assert_eq!(choose(Some(&real)).saved_selection(), Some(real.as_path()));
        assert_eq!(choose(Some(&alias)).selected.unwrap().path, real);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn one_launcher_tracks_version_changes_without_an_extra_startup_probe() {
        let home = tree("single");
        let path = home.join(".local/bin/hack");
        exe(&path);
        let (found, _) = discover(None, Some(&home), |_| true);
        let mut choice = Choice::pick(found, None).prefer_supported(|_| panic!("unexpected probe"));
        for (version, expected) in [
            ("5.0.0-next.40", Channel::Prerelease),
            ("5.0.0", Channel::Stable),
        ] {
            choice.observe_version(&path, version);
            assert_eq!(choice.selected.as_ref().unwrap().channel, expected);
            assert_eq!(choice.others().count(), 0);
        }
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn switching_cycles_through_all_compatible_installs() {
        let home = tree("cycle");
        for rel in [
            ".hack/bin/hack",
            ".hack-next/bin/hack-next",
            ".local/bin/hack",
        ] {
            exe(&home.join(rel));
        }
        let (found, _) = discover(None, Some(&home), |_| true);
        let mut choice = Choice::pick(found, None).prefer_supported(|_| Some("5.0.0".into()));
        for rel in [
            ".hack-next/bin/hack-next",
            ".local/bin/hack",
            ".hack/bin/hack",
        ] {
            let next = choice.compatible_alternatives().next().unwrap().clone();
            assert_eq!(next.path, home.join(rel));
            choice.selected = Some(next);
        }
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn shadowed_stable_binary_can_be_selected_from_setup() {
        let tree = tree("shadowed");
        let brew = tree.join("brew/bin");
        let release = tree.join(".hack/bin");
        exe(&brew.join("hack"));
        exe(&release.join("hack"));
        let path = std::env::join_paths([&brew, &release]).unwrap();
        let (found, _) = discover(Some(&path), Some(&tree), |_| true);
        assert_eq!(found.len(), 2);
        let choice = Choice::pick(found, None).prefer_supported(|install| {
            Some(
                if install.path.starts_with(&brew) {
                    "4.3.1"
                } else {
                    "5.0.0"
                }
                .into(),
            )
        });
        assert_eq!(choice.selected.unwrap().path, release.join("hack"));
        std::fs::remove_dir_all(tree).unwrap();
    }

    #[test]
    fn a_prerelease_alone_is_used_and_untrusted_installs_are_never_offered() {
        let t = tree("alone");
        let home = t.join("home");
        exe(&home.join(".hack-next/bin/hack-next"));
        let only = Choice::pick(discover(None, Some(&home), |_| true).0, None);
        assert_eq!(only.selected.unwrap().channel, Channel::Prerelease);
        let (none, rejected) = discover(None, Some(&home), |_| false);
        assert!(none.is_empty());
        assert_eq!(rejected, [home.join(".hack-next/bin/hack-next")]);
        std::fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn a_switch_is_offered_only_to_a_confirmed_compatible_install() {
        let stable = Install {
            name: "hack".into(),
            channel: Channel::Stable,
            path: "/bin/hack".into(),
        };
        let next = Install {
            name: "hack-next".into(),
            channel: Channel::Prerelease,
            path: "/bin/hack-next".into(),
        };
        let choice = |stable_version: Option<&str>| {
            Choice::pick(vec![stable.clone(), next.clone()], Some(&next.path)).prefer_supported(
                |install| {
                    if install == &stable {
                        stable_version
                    } else {
                        Some("5.0.0-next.24")
                    }
                    .map(str::to_owned)
                },
            )
        };
        assert_eq!(choice(Some("4.3.1")).compatible_alternatives().count(), 0);
        assert_eq!(choice(None).compatible_alternatives().count(), 0);
        assert_eq!(
            choice(Some("5.0.0"))
                .compatible_alternatives()
                .collect::<Vec<_>>(),
            [&stable],
        );
    }

    #[test]
    fn a_supported_install_wins_and_a_known_mismatch_is_the_fallback() {
        let stable = Install {
            name: "hack".into(),
            channel: Channel::Stable,
            path: "/bin/hack".into(),
        };
        let next = Install {
            name: "hack-next".into(),
            channel: Channel::Prerelease,
            path: "/bin/hack-next".into(),
        };
        let choose =
            |stable_version: Option<&str>, next_version: Option<&str>, saved: Option<&Path>| {
                Choice::pick(vec![stable.clone(), next.clone()], saved)
                    .prefer_supported(|i| {
                        if i == &stable {
                            stable_version
                        } else {
                            next_version
                        }
                        .map(str::to_owned)
                    })
                    .selected
                    .unwrap()
            };
        assert_eq!(choose(Some("4.3.1"), Some("5.0.0-next.24"), None), next);
        assert_eq!(
            choose(Some("4.3.1"), Some("5.0.0-next.24"), Some(&stable.path)),
            next
        );
        assert_eq!(choose(Some("5.0.0"), Some("5.0.0-next.24"), None), stable);
        assert_eq!(
            choose(Some("5.0.0"), Some("5.0.0-next.24"), Some(&next.path)),
            next
        );
        assert_eq!(choose(Some("4.3.1"), None, None), stable);
        assert_eq!(choose(None, Some("6.0.0"), None), next);
    }

    #[test]
    fn the_same_file_on_path_and_in_the_channel_is_listed_once() {
        let t = tree("dedupe");
        let home = t.join("home");
        let next = home.join(".hack-next/bin/hack-next");
        exe(&next);
        let (found, _) = discover(
            Some(next.parent().unwrap().as_os_str()),
            Some(&home),
            |_| true,
        );
        assert_eq!(found.len(), 1);
        std::fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn the_choice_is_saved_privately_and_read_back() {
        let t = tree("saved");
        let file = t.join("cfg/hack-desktop/settings.json");
        write_saved(&file, Path::new("/opt/hack-next")).unwrap();
        assert_eq!(
            read_saved(&file).as_deref(),
            Some(Path::new("/opt/hack-next"))
        );
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let dir = std::fs::metadata(file.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir, 0o700);
        std::fs::remove_dir_all(&t).unwrap();
    }
}
