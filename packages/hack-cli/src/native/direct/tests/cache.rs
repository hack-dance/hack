use super::*;
use crate::native::direct::definition::Definition;
use hack_runtime_core::provider::{
    direct_vmm::host::guest_platform, image_platform::ImagePlatform,
};
use std::process::ExitCode;

fn receipt() -> Value {
    let digest = format!("sha256:{}", "7".repeat(64));
    json!({
        "pinned_reference": format!("docker.io/library/nginx@{digest}"),
        "image_id": format!("sha256:{}", "6".repeat(64)),
        "archive_sha256": "8".repeat(64),
        "archive_reused": true,
        "tag_resolution": {
            "reference":"docker.io/library/nginx:1.27-alpine",
            "registry":"docker.io",
            "source_digest": digest,
            "resolved_at_unix_seconds": 1,
            "source":"registry"
        },
        "phase":"archive-verified", "platform":guest_platform().unwrap()
    })
}

#[cfg_attr(
    all(target_os = "macos", target_arch = "x86_64"),
    ignore = "Intel Macs have no Direct VM guest"
)]
#[test]
fn pull_refreshes_only_active_canonical_images_without_enrollment_or_pool() {
    const CHILD: &str = "HACK_TEST_DIRECT_REFRESH";
    if std::env::var_os(CHILD).is_none() {
        let (_base, _, home) = fixture();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .env("HOME", home.parent().unwrap())
            .env("HACK_HOME", &home)
            .env("PATH", "/usr/bin:/bin")
            // The child renames fixture files into HOME, so keep one filesystem.
            .env("TMPDIR", std::env::temp_dir())
            .env(CHILD, "1")
            .args(["--nocapture", "--exact", "native::direct::tests::cache::pull_refreshes_only_active_canonical_images_without_enrollment_or_pool"])
            .output().unwrap();
        let out = String::from_utf8(result.stdout).unwrap();
        let err = String::from_utf8(result.stderr).unwrap();
        assert!(result.status.success() && out.contains("1 passed"), "{err}");
        let message = "The registry rate-limited this pull (HTTP 429). Wait before retrying.";
        assert_eq!(out.matches(message).count(), 1);
        assert_eq!(out.matches("E_UNEXPECTED").count(), 1);
        assert_eq!(err.matches(message).count(), 1);
        assert!(!out.contains("private diagnostic") && !err.contains("private diagnostic"));
        return;
    }
    for mode in [
        "ok",
        "late",
        "wrong",
        "lost",
        "stale",
        "platform",
        "guest",
        "extra",
        "limit",
        "limit-json",
        "late-limit",
        "partial",
        "text-only",
        "other",
        "mixed",
        "wrong-exit",
        "restricted",
        "late-restriction",
    ] {
        let (_base, project, home) = fixture();
        review::tests::example(&project);
        let file = project.dir.join("docker-compose.yml");
        let text = fs::read_to_string(&file).unwrap();
        fs::write(
            &file,
            format!("{text}  alias:\n    image: docker.io/library/nginx:1.27-alpine\n"),
        )
        .unwrap();
        let signal = AtomicUsize::new(0);
        let binary = respond(
            &home,
            r#"
        case "$3/$4" in
          direct-vmm/prepare-home) echo '{"prepared":true}' ;;
          direct-vmm/project)
            test "$5" = check
            cat >/dev/null
            echo check >> "$2/calls"
            echo '{"eligible":true}' ;;
          runtime/cache-image)
            test "$5" = --reference
            case "$(uname -m)" in
              x86_64) test "$7 $8 $9" = '--emulation amd64 --json' ;;
              *) test "$7" = --json ;;
            esac
            test "$(cat | wc -c)" -eq 0
            printf '%s\n' "$6" >> "$2/calls"
            case " $* " in *" --image-tag-mode refresh "*) ;; *) exit 18;; esac
            case "$(cat "$2/mode")" in
              late) echo '# changed' >> .hack/docker-compose.yml ;;
              late-restriction) mv "$2/limits" "$(cat "$2/selection")" ;;
              lost) exit 17 ;;
              limit|limit-json|late-limit|partial|text-only|other|mixed|wrong-exit)
                reply='{"code":"registry_image","cause_code":"registry_http_429","message":"private diagnostic"}'
                case "$(cat "$2/mode")" in
                  late-limit) echo '# changed' >> .hack/docker-compose.yml ;;
                  partial) echo 'partial success' ;;
                  text-only) reply='{"code":"registry_image","message":"registry_http_429 private diagnostic"}' ;;
                  other) reply='{"code":"other","cause_code":"registry_http_429"}' ;;
                  mixed) echo 'another line' >&2 ;;
                  wrong-exit) echo "$reply" >&2; exit 17 ;;
                esac
                echo "$reply" >&2
                exit 2 ;;
            esac
            cat "$2/result" ;;
          *) echo bad >> "$2/calls"; exit 2 ;;
        esac"#,
        );
        for tool in ["hack-vmm", "hack-vm-agent", "hack-image-store"] {
            fs::copy(&binary, home.join(tool)).unwrap();
        }
        let client = Client {
            project: &project,
            branch: None,
            home: &home,
            binary: &binary,
            pin: RuntimeFile::open(&binary).unwrap(),
            signal: &signal,
            validate: &|| Some(()),
            authority: &|| Some(()),
        };
        let mut reply = receipt();
        match mode {
            "wrong" => {
                reply["pinned_reference"] =
                    json!(format!("docker.io/library/other@sha256:{}", "7".repeat(64)))
            }
            "stale" => reply["tag_resolution"]["source"] = json!("recorded"),
            "guest" => reply["phase"] = json!("content-id-verified"),
            // A receipt for another CPU never satisfies this host's guest.
            "platform" => {
                reply["platform"] = json!(match guest_platform().unwrap() {
                    ImagePlatform::LinuxArm64 => "linux/amd64",
                    ImagePlatform::LinuxAmd64 => "linux/arm64",
                })
            }
            "extra" => reply["unexpected"] = json!("never render"),
            _ => {}
        }
        fs::write(home.join("result"), reply.to_string()).unwrap();
        fs::write(home.join("mode"), mode).unwrap();
        let mut args = vec![
            "pull".into(),
            "--path".into(),
            project.root.as_os_str().to_owned(),
        ];
        if mode == "limit-json" {
            args.push("--json".into());
        }
        let cmd = CLI.parse(&args).unwrap();
        assert!(pull::supported(&cmd));
        if matches!(mode, "restricted" | "late-restriction") {
            use std::os::unix::fs::PermissionsExt;
            let definition = Definition::read(&cmd, &project).unwrap();
            let settings = crate::native::machine::directory(definition.name()).unwrap();
            assert!(settings.starts_with(std::env::var_os("HOME").unwrap()));
            fs::create_dir_all(&settings).unwrap();
            fs::set_permissions(&settings, fs::Permissions::from_mode(0o700)).unwrap();
            let path = settings.join("settings.json");
            let limits = home.join("limits");
            fs::write(
                &limits,
                json!({"version":1,"projectRoots":[project.root],
                "allowHosts":["only.example.org"]})
                .to_string(),
            )
            .unwrap();
            fs::set_permissions(&limits, fs::Permissions::from_mode(0o600)).unwrap();
            if mode == "restricted" {
                fs::rename(&limits, &path).unwrap();
                assert!(pull::run(&cmd, &client).is_none());
                assert!(!home.join("calls").exists());
                fs::remove_file(path).unwrap();
                continue;
            }
            fs::write(home.join("selection"), path.as_os_str().as_encoded_bytes()).unwrap();
        }
        let code = pull::run(&cmd, &client).expect("pull selected").unwrap();
        if mode == "late-restriction" {
            assert!(!home.join("limits").exists());
        }
        assert_eq!(
            code,
            if mode == "ok" {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            },
            "{mode}"
        );
        assert_eq!(
            fs::read_to_string(home.join("calls")).unwrap(),
            "check\ndocker.io/library/nginx:1.27-alpine\n"
        );
        assert!(
            Store::open(&project, &home, None, false)
                .unwrap()
                .run()
                .is_none()
        );
    }
}

#[cfg_attr(
    all(target_os = "macos", target_arch = "x86_64"),
    ignore = "Intel Macs have no Direct VM guest"
)]
#[test]
fn retained_pull_reviews_images_without_requiring_a_new_launch() {
    let (_base, project, home) = fixture();
    review::tests::example(&project);
    let file = project.dir.join("docker-compose.yml");
    let settings = project.dir.join("hack.env.default.yaml");
    let env = fs::read_to_string(&settings).unwrap();
    let original = fs::read_to_string(&file).unwrap();
    let mut store = Store::open(&project, &home, None, true).unwrap();
    let kept = running(&mut store);
    let signal = AtomicUsize::new(0);
    let binary = respond(
        &home,
        r#"
        case "$3/$4" in
          direct-vmm/prepare-home) echo '{"prepared":true}' ;;
          runtime/cache-image)
            test "$6" = docker.io/library/nginx:1.27-alpine || exit 20
            echo image >> "$2/calls"
            cat "$2/result" ;;
          *) echo unexpected >> "$2/calls"; exit 19 ;;
        esac"#,
    );
    for tool in ["hack-vmm", "hack-vm-agent", "hack-image-store"] {
        fs::copy(&binary, home.join(tool)).unwrap();
    }
    fs::write(home.join("result"), receipt().to_string()).unwrap();
    let client = Client {
        project: &project,
        branch: None,
        home: &home,
        binary: &binary,
        pin: RuntimeFile::open(&binary).unwrap(),
        signal: &signal,
        validate: &|| Some(()),
        authority: &|| Some(()),
    };
    let cmd = CLI
        .parse(
            &[
                "pull",
                "--path",
                project.root.to_str().unwrap(),
                "--profile",
                "retired",
            ]
            .map(Into::into),
        )
        .unwrap();
    let invoke = || pull::run(&cmd, &client).transpose().unwrap();
    // The requested profile is gone. Only web is active.
    assert_eq!(invoke(), Some(ExitCode::SUCCESS));
    // Removing a service leaves a stale scope. It must neither supply a
    // value nor prevent a pull of the remaining images.
    fs::write(&file, original.split_once("  admin:").unwrap().0).unwrap();
    assert_eq!(invoke(), Some(ExitCode::SUCCESS));
    let candidate = hack_runtime_core::Candidate::discover_installed(&home).unwrap();
    let mut options = review::tests::options(&project, home.parent().unwrap());
    let launch = options.review(&candidate, &signal).unwrap();
    assert_eq!(launch.input.compose().unwrap().environment.len(), 1);
    options.purpose = review::Purpose::Pull {
        retained_namespace: Some("other"),
    };
    assert!(options.review(&candidate, &signal).is_none());
    options.purpose = review::Purpose::Pull {
        retained_namespace: Some(&kept.namespace),
    };
    let selection = options.review(&candidate, &signal).unwrap();
    let selected = &selection.input.compose().unwrap().environment;
    assert_eq!(selected.len(), 1);
    assert_eq!(selected["web"]["MODE"], "public-test");
    for broken in ["services: []\n", "services: [\n", "services:\n  web: bad\n"] {
        fs::write(&file, broken).unwrap();
        assert_eq!(invoke(), Some(ExitCode::FAILURE));
    }
    assert_eq!(
        fs::read_to_string(home.join("calls")).unwrap(),
        "image\nimage\n"
    );
    assert_eq!(fs::read_to_string(&settings).unwrap(), env);
    store.check().unwrap();
    assert!(store.run() == Some(&kept));
}

#[cfg_attr(
    all(target_os = "macos", target_arch = "x86_64"),
    ignore = "Intel Macs have no Direct VM guest"
)]
#[test]
fn disabling_builds_only_changes_selected_build_services() {
    const CHILD: &str = "HACK_TEST_DIRECT_NO_BUILDS";
    if std::env::var_os(CHILD).is_none() {
        let (_base, _, home) = fixture();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .env("HOME", home.parent().unwrap())
            .env("HACK_HOME", &home)
            .env("PATH", "/usr/bin:/bin")
            .env("HACK_NATIVE_BUILDS", "0")
            .env(CHILD, "1")
            .args(["--nocapture", "--exact", "native::direct::tests::cache::disabling_builds_only_changes_selected_build_services"])
            .output().unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "disabled build test failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let (_base, project, home) = fixture();
    review::tests::example(&project);
    let doc = project.dir.join("docker-compose.yml");
    let text = fs::read_to_string(&doc).unwrap();
    fs::write(
        &doc,
        text.replace("image: redis:7-alpine", "build: ../admin"),
    )
    .unwrap();
    fs::create_dir(project.root.join("admin")).unwrap();
    fs::write(project.root.join("admin/Dockerfile"), "FROM busybox:1.37\n").unwrap();
    let signal = AtomicUsize::new(0);
    let binary = respond(
        &home,
        r#"
        printf '%s\n' "$4" >> "$2/calls"
        case "$3/$4" in
          direct-vmm/prepare-home) echo '{"prepared":true}' ;;
          direct-vmm/project) test "$5" = check; cat >/dev/null; echo '{"eligible":true}' ;;
          runtime/cache-image) test "$6" = docker.io/library/nginx:1.27-alpine; cat "$2/result" ;;
          *) exit 19 ;;
        esac"#,
    );
    for tool in ["hack-vmm", "hack-vm-agent", "hack-image-store"] {
        fs::copy(&binary, home.join(tool)).unwrap();
    }
    let client = Client {
        project: &project,
        branch: None,
        home: &home,
        binary: &binary,
        pin: RuntimeFile::open(&binary).unwrap(),
        signal: &signal,
        validate: &|| Some(()),
        authority: &|| Some(()),
    };
    let path = project.root.to_str().unwrap();
    let active = CLI
        .parse(&["pull", "--path", path, "--profile", "tools"].map(Into::into))
        .unwrap();
    let inactive = CLI
        .parse(&["pull", "--path", path].map(Into::into))
        .unwrap();
    let calls = home.join("calls");
    fs::write(home.join("result"), receipt().to_string()).unwrap();
    assert!(pull::run(&active, &client).is_none());
    assert!(!calls.exists());
    assert_eq!(
        pull::run(&inactive, &client).transpose().unwrap(),
        Some(ExitCode::SUCCESS)
    );
    assert_eq!(
        fs::read_to_string(&calls).unwrap(),
        "prepare-home\nproject\ncache-image\n"
    );
    let mut store = Store::open(&project, &home, None, true).unwrap();
    let kept = running(&mut store);
    assert_eq!(
        pull::run(&active, &client).transpose().unwrap(),
        Some(ExitCode::FAILURE)
    );
    assert_eq!(
        fs::read_to_string(&calls).unwrap(),
        "prepare-home\nproject\ncache-image\n"
    );
    assert!(Store::open(&project, &home, None, false).unwrap().run() == Some(&kept));
}

#[cfg_attr(
    all(target_os = "macos", target_arch = "x86_64"),
    ignore = "Intel Macs have no Direct VM guest"
)]
#[test]
fn pull_scans_only_selected_build_targets_and_never_replays_a_changed_base() {
    for mode in [
        "ok",
        "late",
        "scratch",
        "old",
        "lost",
        "malformed",
        "owned",
        "retained",
    ] {
        let (_base, project, home) = fixture();
        review::tests::example(&project);
        let file = project.dir.join("docker-compose.yml");
        let contents = fs::read_to_string(&file)
            .unwrap()
            .replace(
                "image: nginx:1.27-alpine",
                "build: {context: ../site, target: production}",
            )
            .replace("image: redis:7-alpine", "build: ../unused");
        let alias = if mode == "scratch" {
            ""
        } else {
            "  alias:\n    image: nginx:1.27-alpine\n"
        };
        fs::write(file, format!("{contents}{alias}")).unwrap();
        // Static planning requires declared paths to exist even on inactive services.
        fs::create_dir(project.root.join("unused")).unwrap();
        fs::write(project.root.join("unused/Dockerfile"), "FROM alpine:3.21\n").unwrap();
        fs::create_dir(project.root.join("site")).unwrap();
        let dockerfile = if mode == "scratch" {
            "FROM scratch AS production\n"
        } else {
            "FROM redis:7-alpine AS unused\nFROM busybox:1.37 AS production\nCOPY --from=nginx:1.27-alpine /etc/nginx /nginx\n"
        };
        if mode != "owned" {
            fs::write(project.root.join("site/Dockerfile"), dockerfile).unwrap();
        }
        let signal = AtomicUsize::new(0);
        let binary = respond(
            &home,
            r#"
        case "$3/$4" in
          direct-vmm/prepare-home) echo '{"prepared":true}' ;;
          direct-vmm/project)
            test "$5" = check
            if grep -q '"builds":' ; then
              echo check >> "$2/calls"
              test "$(cat "$2/mode")" != lost || exit 16
              echo '{"eligible":true}'
            else
              echo probe >> "$2/calls"
              if test "$(cat "$2/mode")" = malformed; then echo '{"eligible":true,"oci_builds":true}';exit 0;fi
              if test "$(cat "$2/mode")" = old; then echo '{"eligible":false}'; else echo '{"eligible":false,"oci_builds":true}'; fi
            fi ;;
          runtime/cache-image)
            test "$5" = --reference
            case "$(uname -m)" in
              x86_64) test "$7 $8 $9" = '--emulation amd64 --json' ;;
              *) test "$7" = --json ;;
            esac
            case " $* " in *" --image-tag-mode refresh "*) ;; *) exit 18;; esac
            printf '%s\n' "$6" >> "$2/calls"
            if test "$(cat "$2/mode")" = late; then echo 'FROM alpine:3 AS production' > site/Dockerfile;fi
            case "$6" in
              docker.io/library/nginx:1.27-alpine) cat "$2/result";;
              docker.io/library/busybox:1.37) cat "$2/base";;
              *) exit 7 ;;
            esac ;;
          *) echo unexpected >> "$2/calls"; exit 2 ;;
        esac"#,
        );
        for tool in ["hack-vmm", "hack-vm-agent", "hack-image-store"] {
            fs::copy(&binary, home.join(tool)).unwrap();
        }
        let reply = receipt().to_string();
        fs::write(home.join("result"), &reply).unwrap();
        fs::write(
            home.join("base"),
            reply
                .replace("nginx", "busybox")
                .replace("1.27-alpine", "1.37"),
        )
        .unwrap();
        fs::write(home.join("mode"), mode).unwrap();
        let client = Client {
            project: &project,
            branch: None,
            home: &home,
            binary: &binary,
            pin: RuntimeFile::open(&binary).unwrap(),
            signal: &signal,
            validate: &|| Some(()),
            authority: &|| Some(()),
        };
        let cmd = CLI
            .parse(&["pull", "--path", project.root.to_str().unwrap()].map(Into::into))
            .unwrap();
        let retained = matches!(mode, "owned" | "retained").then(|| {
            let mut store = Store::open(&project, &home, None, true).unwrap();
            running(&mut store)
        });
        fs::write(home.join("calls"), "").unwrap();
        let outcome = pull::run(&cmd, &client).transpose().unwrap();
        let (code, expected) = match mode {
            "old" => (None, "probe\n"),
            "malformed" => (Some(ExitCode::FAILURE), "probe\n"),
            "lost" => (Some(ExitCode::FAILURE), "probe\ncheck\n"),
            "owned" => (Some(ExitCode::FAILURE), ""),
            "retained" => (
                Some(ExitCode::SUCCESS),
                "docker.io/library/nginx:1.27-alpine\ndocker.io/library/busybox:1.37\n",
            ),
            "scratch" => (Some(ExitCode::SUCCESS), "probe\ncheck\n"),
            "late" => (
                Some(ExitCode::FAILURE),
                "probe\ncheck\ndocker.io/library/nginx:1.27-alpine\n",
            ),
            _ => (
                Some(ExitCode::SUCCESS),
                "probe\ncheck\ndocker.io/library/nginx:1.27-alpine\ndocker.io/library/busybox:1.37\n",
            ),
        };
        assert_eq!(outcome, code, "{mode}");
        assert_eq!(
            fs::read_to_string(home.join("calls")).unwrap(),
            expected,
            "{mode}"
        );
        let after = Store::open(&project, &home, None, false).unwrap();
        assert!(after.run() == retained.as_ref(), "{mode}");
    }
}
