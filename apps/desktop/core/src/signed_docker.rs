//! Signature checks for the vendor Docker CLI and Docker CLI plugins.
//! Execute a private copy named docker: OrbStack dispatches its multicall binary by argv[0].
#[cfg(any(target_os = "macos", test))]
use crate::docker_engine::Engine;
use std::path::Path;
#[cfg(target_os = "macos")]
use std::time::{Duration, Instant};

#[cfg(any(target_os = "macos", test))]
const SIGNATURE: &str = "the code signature is missing or invalid";
#[cfg(any(target_os = "macos", test))]
const TEAM: &str = "the code signature does not match the expected Developer ID";
#[cfg(any(test, target_os = "macos"))]
const LAYOUT: &str = "the Docker executable is outside the supported vendor layout";
#[cfg(any(test, target_os = "macos"))]
const CHANGED: &str = "the application changed during verification";

/// One cold signature budget covers both identities and any failure diagnosis.
#[cfg(target_os = "macos")]
fn verifier() -> impl Fn(&Path, &str) -> Result<(), &'static str> {
    let deadline = Instant::now() + Duration::from_secs(30);
    move |path, requirement| {
        let path = path
            .to_str()
            .ok_or("the signature path is not valid UTF-8")?;
        let runner = crate::runner::CliRunner::new("/usr/bin/codesign").with_clean_env();
        let check = |args: &[&str]| {
            let left = deadline
                .checked_duration_since(Instant::now())
                .ok_or("the code signature verifier could not finish")?;
            runner
                .run_raw(args, None, left)
                .map(|(_, _, code)| code == Some(0))
                .map_err(|_| "the code signature verifier could not finish")
        };
        if check(&["--verify", "--strict", "-R", requirement, path])? {
            Ok(())
        } else if check(&["--verify", "--strict", path])? {
            Err(TEAM)
        } else {
            Err(SIGNATURE)
        }
    }
}

#[cfg(any(target_os = "macos", test))]
fn requirement(engine: Engine, bundle: bool) -> String {
    let (team, identifier) = engine.signing().expect("app bundle identity");
    let mut req = format!(
        "=anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = \"{team}\""
    );
    if bundle {
        req.push_str(&format!(" and identifier \"{identifier}\""));
    }
    req
}

/// Launch Services consumes file-reference URLs, which keep pointing to the
/// selected bundle across a rename. A volfs POSIX spelling loses the .app
/// bundle semantics when passed to the codesign executable.
#[cfg(target_os = "macos")]
mod launch {
    use super::*;
    use core_foundation::{
        base::TCFType,
        url::{CFURL, CFURLCreateFileReferenceURL, CFURLRef},
    };
    use security_framework::os::macos::code_signing::{Flags, SecRequirement, SecStaticCode};
    use std::ptr;

    pub(super) fn reference(path: &Path) -> Result<CFURL, &'static str> {
        let url = CFURL::from_path(path, true).ok_or("the application path is invalid")?;
        // SAFETY: url stays live; a null allocator selects the default. On success
        // the returned reference is owned, and CFURL releases it on drop.
        let reference = unsafe {
            CFURLCreateFileReferenceURL(ptr::null(), url.as_concrete_TypeRef(), ptr::null_mut())
        };
        if reference.is_null() {
            return Err("the application could not be located");
        }
        Ok(unsafe { CFURL::wrap_under_create_rule(reference) })
    }

    pub(super) fn validate(reference: &CFURL, requirement: &str) -> Result<(), &'static str> {
        let code = SecStaticCode::from_path(reference, Flags::NONE).map_err(|_| SIGNATURE)?;
        let req: SecRequirement = requirement
            .trim_start_matches('=')
            .parse()
            .map_err(|_| "the Developer ID requirement is invalid")?;
        code.check_validity(
            Flags::STRICT_VALIDATE | Flags::CHECK_ALL_ARCHITECTURES,
            &req,
        )
        .map_err(|error| {
            if error.code() == -67050 {
                TEAM
            } else {
                SIGNATURE
            }
        }) // errSecCSReqFailed
    }

    pub(super) fn open(engine: Engine, path: &Path) -> Result<(), &'static str> {
        #[link(name = "CoreServices", kind = "framework")]
        unsafe extern "C" {
            fn LSOpenCFURLRef(url: CFURLRef, launched: *mut CFURLRef) -> i32;
        }
        let reference = reference(path)?;
        validate(&reference, &requirement(engine, true))?;
        // SAFETY: Launch Services receives the same live reference as Security.
        // No returned URL is requested.
        let status = unsafe { LSOpenCFURLRef(reference.as_concrete_TypeRef(), ptr::null_mut()) };
        if status == 0 {
            Ok(())
        } else {
            Err("Launch Services could not open the application")
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn open_installed_app(engine: Engine, path: &Path) -> Result<(), String> {
    launch::open(engine, path).map_err(|why| {
        format!(
            "Could not open {} because {why}. Check the installation and try again.",
            engine.name()
        )
    })
}

#[cfg(any(target_os = "macos", test))]
mod bundle {
    use super::*;
    use std::{
        collections::HashMap,
        fs::{self, File, Metadata, OpenOptions},
        os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        path::PathBuf,
        sync::Mutex,
    };

    #[derive(Clone, PartialEq, Eq)]
    struct Identity {
        device: u64,
        inode: u64,
        len: u64,
        modified: (i64, i64),
        changed: (i64, i64),
    }
    impl From<Metadata> for Identity {
        fn from(m: Metadata) -> Self {
            Self {
                device: m.dev(),
                inode: m.ino(),
                len: m.len(),
                modified: (m.mtime(), m.mtime_nsec()),
                changed: (m.ctime(), m.ctime_nsec()),
            }
        }
    }
    #[derive(PartialEq, Eq)]
    struct Key {
        bundle: Identity,
        cli: Identity,
        plist: Option<Identity>,
        seal: Option<Identity>,
        main: Option<Identity>,
    }
    type Verdict = Result<(), &'static str>;
    #[derive(Default)]
    pub(super) struct Cache(Mutex<HashMap<(PathBuf, PathBuf), (Key, Verdict)>>);

    fn key(engine: Engine, bundle: &Path, cli: &File) -> Option<Key> {
        let main = match engine {
            Engine::OrbStack => "OrbStack",
            Engine::DockerDesktop => "com.docker.backend",
            Engine::Colima => return None,
        };
        let stamp = |path: PathBuf| path.metadata().ok().map(Identity::from);
        Some(Key {
            bundle: bundle.metadata().ok()?.into(),
            cli: cli.metadata().ok()?.into(),
            plist: stamp(bundle.join("Contents/Info.plist")),
            seal: stamp(bundle.join("Contents/_CodeSignature/CodeResources")),
            main: stamp(bundle.join("Contents/MacOS").join(main)),
        })
    }

    pub(super) fn engine_at(
        applications: &Path,
        real: &Path,
    ) -> Option<Result<(Engine, PathBuf), &'static str>> {
        let first = real.strip_prefix(applications).ok()?.components().next()?;
        let bundle = applications.join(first);
        if bundle.extension()? != "app" {
            return None;
        }
        Some(
            Engine::ALL
                .into_iter()
                .find(|e| e.app().is_some_and(|app| bundle == applications.join(app)))
                .map(|engine| (engine, bundle))
                .ok_or("the application is not Docker Desktop or OrbStack"),
        )
    }

    // Copy from the opened file, never reopen the replaceable application path.
    // APFS clones share data blocks; other filesystems use the same checked descriptor.
    fn pin(mut file: &File, dest: &Path) -> std::io::Result<()> {
        #[cfg(target_os = "macos")]
        {
            use std::os::fd::AsRawFd;
            use std::os::unix::ffi::OsStrExt;
            let directory = File::open(dest.parent().unwrap())?;
            let name = std::ffi::CString::new(dest.file_name().unwrap().as_bytes())?;
            // SAFETY: both descriptors live through the call; name is a live C string.
            if unsafe {
                libc::fclonefileat(file.as_raw_fd(), directory.as_raw_fd(), name.as_ptr(), 0)
            } == 0
            {
                return Ok(());
            }
        }
        let mut dest = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o700)
            .open(dest)?;
        std::io::copy(&mut file, &mut dest)?;
        dest.set_permissions(fs::Permissions::from_mode(0o700))
    }

    pub(super) fn install(
        engine: Engine,
        bundle: &Path,
        real: &Path,
        dir: &Path,
        cache: &Cache,
        verify_code: impl Fn(&Path, &str) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        let entry = bundle.join(engine.cli().ok_or(LAYOUT)?);
        if !real.starts_with(bundle) || entry.canonicalize().ok().as_deref() != Some(real) {
            return Err(LAYOUT);
        }
        install_copy(
            engine,
            bundle,
            real,
            &dir.join("docker"),
            cache,
            verify_code,
        )
    }

    pub(super) fn install_copy(
        engine: Engine,
        bundle: &Path,
        real: &Path,
        copy: &Path,
        cache: &Cache,
        verify_code: impl Fn(&Path, &str) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(real)
            .map_err(|_| LAYOUT)?;
        let meta = file.metadata().map_err(|_| LAYOUT)?;
        // Only an executable controlled by this user or root may supply a cached image.
        if !meta.is_file()
            || meta.mode() & 0o111 == 0
            || meta.mode() & 0o022 != 0
            || !(meta.uid() == 0 || meta.uid() == unsafe { libc::getuid() })
        {
            return Err(LAYOUT);
        }
        let before = key(engine, bundle, &file).ok_or(SIGNATURE)?;
        let mut entries = cache
            .0
            .lock()
            .map_err(|_| "the signature cache is unavailable")?;
        let slot = (bundle.to_owned(), real.to_owned());
        let cached = entries
            .get(&slot)
            .filter(|(id, _)| id == &before)
            .map(|(_, r)| *r);
        if let Some(Err(why)) = cached {
            return Err(why);
        }
        if pin(&file, copy).is_err() {
            let _ = fs::remove_file(copy);
            return Err("Doctor could not pin the Docker executable");
        }
        let mut result = cached.unwrap_or_else(|| {
            verify_code(bundle, &requirement(engine, true))
                .and_then(|()| verify_code(copy, &requirement(engine, false)))
        });
        if key(engine, bundle, &file).as_ref() != Some(&before)
            || real.metadata().ok().map(Identity::from) != Some(before.cli.clone())
        {
            result = Err(CHANGED);
        } else if matches!(result, Ok(()) | Err(SIGNATURE | TEAM)) {
            if entries.len() >= 128 && !entries.contains_key(&slot) {
                entries.clear();
            }
            entries.insert(slot, (before, result));
        }
        if result.is_err() {
            let _ = fs::remove_file(copy);
        }
        result
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn pin_if_bundled(
    path: &Path,
    uid: u32,
    dir: &Path,
) -> Option<Result<(), &'static str>> {
    pin_under(
        path,
        uid,
        dir,
        Path::new("/Applications"),
        &VENDOR_CACHE,
        applications_owner,
        verifier(),
    )
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn pin_if_bundled(_: &Path, _: u32, _: &Path) -> Option<Result<(), &'static str>> {
    None
}

#[cfg(any(target_os = "macos", test))]
fn pin_under(
    path: &Path,
    uid: u32,
    dir: &Path,
    applications: &Path,
    cache: &bundle::Cache,
    admin: impl Fn(&Path, &std::fs::Metadata) -> bool + Copy,
    verify_code: impl Fn(&Path, &str) -> Result<(), &'static str>,
) -> Option<Result<(), &'static str>> {
    let real = path.canonicalize().ok()?;
    let selection = bundle::engine_at(applications, &real)?;
    Some(selection.and_then(|(engine, app)| {
        if vendor_location(path, uid, false, applications, admin).as_ref() != Some(&real) {
            return Err("its location or executable has unsafe ownership, permissions or ACLs");
        }
        bundle::install(engine, &app, &real, dir, cache, verify_code)
    }))
}

/// Only config-selected directories can be replaced by private discovery.
#[cfg(target_os = "macos")]
pub(crate) fn plugin_dir(path: &Path, uid: u32) -> Option<std::path::PathBuf> {
    plugin_dir_under(path, uid, Path::new("/Applications"), applications_owner)
}
#[cfg(not(target_os = "macos"))]
pub(crate) fn plugin_dir(_: &Path, _: u32) -> Option<std::path::PathBuf> {
    None
}

#[cfg(target_os = "macos")]
fn applications_owner(_: &Path, m: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    m.uid() == 0 && m.gid() == 80
}

#[cfg(any(target_os = "macos", test))]
fn vendor_location(
    path: &Path,
    uid: u32,
    directory: bool,
    applications: &Path,
    admin: impl Fn(&Path, &std::fs::Metadata) -> bool + Copy,
) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::MetadataExt;
    crate::source::trusted_tool_path_with(path, uid, directory, |p, m| {
        p == applications && m.is_dir() && m.mode() & 0o002 == 0 && admin(p, m)
    })
}

#[cfg(any(target_os = "macos", test))]
fn plugin_dir_under(
    path: &Path,
    uid: u32,
    applications: &Path,
    admin: impl Fn(&Path, &std::fs::Metadata) -> bool + Copy,
) -> Option<std::path::PathBuf> {
    let real = vendor_location(path, uid, true, applications, admin)?;
    let (_, app) = bundle::engine_at(applications, &real)?.ok()?;
    real.starts_with(app.join("Contents")).then_some(real)
}

#[cfg(target_os = "macos")]
static VENDOR_CACHE: std::sync::LazyLock<bundle::Cache> =
    std::sync::LazyLock::new(bundle::Cache::default);

type PluginVerdict = Option<Result<(), &'static str>>;

/// All plugin signature checks in a refresh share one cold verification budget.
pub(crate) fn plugin_pinner() -> impl Fn(&Path, u32, &Path) -> PluginVerdict {
    #[cfg(target_os = "macos")]
    {
        let verify = verifier();
        move |path: &Path, uid, dest: &Path| {
            plugin_under(
                path,
                uid,
                dest,
                Path::new("/Applications"),
                &VENDOR_CACHE,
                applications_owner,
                &verify,
            )
        }
    }
    #[cfg(not(target_os = "macos"))]
    |_: &Path, _, _: &Path| None
}

#[cfg(any(target_os = "macos", test))]
fn plugin_under(
    path: &Path,
    uid: u32,
    dest: &Path,
    applications: &Path,
    cache: &bundle::Cache,
    admin: impl Fn(&Path, &std::fs::Metadata) -> bool + Copy,
    verify: impl Fn(&Path, &str) -> Result<(), &'static str>,
) -> Option<Result<(), &'static str>> {
    use std::os::unix::ffi::OsStrExt;
    let real = path.canonicalize().ok()?;
    let selection = bundle::engine_at(applications, &real)?;
    Some(selection.and_then(|(engine, app)| {
        let name = path.file_name().ok_or(LAYOUT)?;
        if !name.as_bytes().starts_with(b"docker-")
            || dest.file_name() != Some(name)
            || !real.starts_with(app.join("Contents"))
            || (real.file_name() != Some(name)
                && app
                    .join(engine.cli().ok_or(LAYOUT)?)
                    .with_file_name(name)
                    .canonicalize()
                    .ok()
                    .as_ref()
                    != Some(&real))
        {
            return Err(LAYOUT);
        }
        if vendor_location(path, uid, false, applications, admin).as_ref() != Some(&real)
            || !crate::source::trusted_interpreter(&real, uid, 4, true)
        {
            return Err("its executable, link target or interpreter is not owner-controlled");
        }
        bundle::install_copy(engine, &app, &real, dest, cache, verify)
    }))
}

#[cfg(test)]
mod tests {
    use super::{bundle::*, *};
    use std::{cell::Cell, fs, os::unix::fs::symlink};

    #[test]
    fn signed_cli_through_an_applications_symlink_reaches_the_private_probe_path() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("hack-signed-path-{}", std::process::id()));
        let apps = root.join("Applications");
        let app = apps.join("OrbStack.app");
        let cli = app.join(Engine::OrbStack.cli().unwrap());
        fs::create_dir_all(cli.parent().unwrap()).unwrap();
        fs::set_permissions(&apps, fs::Permissions::from_mode(0o775)).unwrap();
        crate::test_support::script(&cli.with_file_name("docker-tools"), "pinned fixture");
        symlink("docker-tools", &cli).unwrap();
        let bin = root.join("bin");
        fs::create_dir(&bin).unwrap();
        symlink(&cli, bin.join("docker")).unwrap();
        let cache = Cache::default();
        let scan = || {
            crate::source::scan_probe_path(bin.as_os_str(), 64, 8192, |path, uid, dir| {
                pin_under(path, uid, dir, &apps, &cache, |_, _| true, |_, _| Ok(()))
            })
            .unwrap()
        };
        let tools = scan();
        assert_eq!(
            fs::read(Path::new(tools.path()).join("docker")).unwrap(),
            b"pinned fixture"
        );
        // A user plugin link and an extra directory inside the app both
        // select the vendor image. Docker must execute the checked copy.
        let selected = root.join("client");
        let user_plugins = selected.join("cli-plugins");
        let vendor_plugins = cli.parent().unwrap();
        fs::create_dir_all(&user_plugins).unwrap();
        let compose = vendor_plugins.join("docker-compose");
        symlink("docker-tools", &compose).unwrap();
        symlink(&compose, user_plugins.join("docker-compose")).unwrap();
        let multicall = cli.with_file_name("docker-tools");
        let discovery = crate::doctor_plugins::Discovery {
            config_dir: Some(selected.clone()),
            system_dirs: vec![],
            context: None,
            docker_host: None,
            unsupported_extra_selector: false,
        };
        for extra in [false, true] {
            crate::test_support::script(
                &multicall,
                r#"#!/bin/sh
case "${0##*/}" in
docker) exec "$DOCKER_CONFIG/cli-plugins/docker-compose" "$@" ;;
docker-compose) printf 'verified compose' ;;
*) exit 99 ;;
esac
"#,
            );
            if extra {
                fs::remove_file(user_plugins.join("docker-compose")).unwrap();
                fs::write(
                    selected.join("config.json"),
                    serde_json::json!({"cliPluginsExtraDirs":[vendor_plugins]}).to_string(),
                )
                .unwrap();
            }
            let tools = scan();
            let private = Path::new(tools.path());
            let plan = crate::doctor_plugins::prepare_with(
                &discovery,
                private,
                |path, uid| plugin_dir_under(path, uid, &apps, |_, _| true),
                |path, uid, dest| {
                    plugin_under(
                        path,
                        uid,
                        dest,
                        &apps,
                        &cache,
                        |_, _| true,
                        |path, req| {
                            assert!(req.contains("HUAQ24HBR6"));
                            assert!(path == app || path == dest);
                            Ok(())
                        },
                    )
                },
            )
            .unwrap();
            assert!(plan.refused.is_empty());
            let config = plan.config.unwrap();
            assert!(!config.join("cli-plugins/docker-compose").is_symlink());
            crate::source::install_docker_config(&private.join("docker"), &config, &selected)
                .unwrap();
            crate::test_support::script(&multicall, "#!/bin/sh\nexit 99\n");
            let output = std::process::Command::new(private.join("docker"))
                .env_clear()
                .env("HOME", &root)
                .args(["compose", "version"])
                .output()
                .unwrap();
            assert!(output.status.success());
            assert_eq!(output.stdout, b"verified compose");
        }
        fs::set_permissions(&apps, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(!Path::new(scan().path()).join("docker").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn system_codesign_refuses_unsigned_and_ad_hoc_app_fixtures() {
        use std::process::Command;
        let root = std::env::temp_dir().join(format!("hack-adhoc-{}", std::process::id()));
        let app = root.join("OrbStack.app");
        let macos = app.join("Contents/MacOS");
        fs::create_dir_all(&macos).unwrap();
        let binary = macos.join("Fixture");
        fs::copy("/bin/echo", &binary).unwrap();
        fs::write(app.join("Contents/Info.plist"),r#"<?xml version="1.0"?><plist version="1.0"><dict><key>CFBundleExecutable</key><string>Fixture</string><key>CFBundleIdentifier</key><string>dev.kdrag0n.MacVirt</string><key>CFBundlePackageType</key><string>APPL</string><key>CFBundleVersion</key><string>1</string></dict></plist>"#).unwrap();
        assert!(
            Command::new("/usr/bin/codesign")
                .arg("--remove-signature")
                .arg(&binary)
                .status()
                .unwrap()
                .success()
        );
        let req = requirement(Engine::OrbStack, true);
        assert_eq!(verifier()(&app, &req), Err(SIGNATURE));
        assert!(
            Command::new("/usr/bin/codesign")
                .args(["--force", "--sign", "-", "--timestamp=none"])
                .arg(&app)
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(verifier()(&app, &req), Err(TEAM));
        let reference = launch::reference(&app).unwrap();
        fs::rename(&app, root.join("Moved.app")).unwrap();
        fs::create_dir(&app).unwrap();
        assert_eq!(
            launch::validate(&reference, r#"identifier "dev.kdrag0n.MacVirt""#),
            Ok(())
        );
        assert_eq!(launch::validate(&reference, &req), Err(TEAM));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn vendor_bundles_pin_only_the_verified_docker_and_cache_each_identity() {
        // Substitute only the platform signature verifier. Fixtures never execute their Docker.
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("hack-bundle-fixtures-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let cache = Cache::default();
        for engine in [Engine::OrbStack, Engine::DockerDesktop] {
            let app = root.join(engine.app().unwrap());
            let cli = app.join(engine.cli().unwrap());
            fs::create_dir_all(cli.parent().unwrap()).unwrap();
            let target = cli.with_file_name("docker-tools");
            crate::test_support::script(&target, "verified fixture image");
            symlink(&target, &cli).unwrap();
            assert_eq!(engine_at(&root, &target), Some(Ok((engine, app.clone()))));
            let output = root.join("private");
            fs::create_dir(&output).unwrap();
            let calls = Cell::new(0);
            for (fixture, expected) in [
                ("unsigned", Err(SIGNATURE)),
                ("other team", Err(TEAM)),
                ("vendor", Ok(())),
            ] {
                crate::test_support::script(&app.join("Contents/Info.plist"), fixture);
                let count = calls.get();
                for _ in 0..2 {
                    let result = install(engine, &app, &target, &output, &cache, |path, req| {
                        calls.set(calls.get() + 1);
                        let (team, id) = engine.signing().unwrap();
                        assert!(
                            req.contains(team)
                                && req.contains("anchor apple generic")
                                && req.contains("100.6.1.13")
                        );
                        assert_eq!(req.contains(id), path == app);
                        match fs::read_to_string(app.join("Contents/Info.plist"))
                            .unwrap()
                            .as_str()
                        {
                            "unsigned" => Err(SIGNATURE),
                            "other team" => Err(TEAM),
                            "vendor" => Ok(()),
                            _ => unreachable!(),
                        }
                    });
                    assert_eq!(result, expected);
                    assert_eq!(output.join("docker").exists(), expected.is_ok());
                    if expected.is_ok() {
                        assert_eq!(
                            fs::read(output.join("docker")).unwrap(),
                            b"verified fixture image"
                        );
                        fs::remove_file(output.join("docker")).unwrap();
                    }
                }
                assert_eq!(calls.get() - count, if expected.is_ok() { 2 } else { 1 });
            }
            // A new file at the same app/CLI paths must pass verification again.
            crate::test_support::script(&target, "replacement");
            assert_eq!(
                install(engine, &app, &target, &output, &cache, |path, _| {
                    if path == app { Ok(()) } else { Err(SIGNATURE) }
                }),
                Err(SIGNATURE)
            );
            assert!(!output.join("docker").exists());
            fs::remove_dir(output).unwrap();
        }
        let foreign = root.join("Other.app/Contents/MacOS/docker");
        assert!(engine_at(&root, &foreign).unwrap().is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
