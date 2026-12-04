//! Context adapters never inspect or forward an unbounded environment.
use hack_desktop_core::{execution::ExecutionContext, terminal::CommandSpec};
#[test]
fn unsupported_keys_paths_backends_and_controls_are_refused() {
    let home = ("HOME".to_owned(), "/work/user".to_owned());
    for extra in [
        ("UNLISTED_VALUE", "fixture"),
        ("HACK_HOME", "relative"),
        ("HACK_RUNTIME_BACKEND", "other"),
        ("XDG_RUNTIME_DIR", "relative"),
        ("PATH", "/bin\n/unwanted"),
    ] {
        assert!(
            ExecutionContext::from_values(&[home.clone(), (extra.0.into(), extra.1.into())])
                .is_err()
        );
    }
}
#[test]
fn absent_home_override_stays_absent_and_context_does_not_rediscover_program() {
    let context = ExecutionContext::from_values(&[
        ("HOME".into(), "/work/user".into()),
        ("PATH".into(), "/one:/two".into()),
    ])
    .unwrap();
    assert_eq!(context.value("HACK_HOME"), None);
    assert!(context.install_refusal().is_none());
    let runner = context.runner("/checked/hack").unwrap();
    // Checked-context runners verify the pinned executable on every use; a
    // missing one is a missing CLI, never a rediscovered one.
    assert!(matches!(
        runner.resolve_program(),
        Err(hack_desktop_core::runner::RunError::NotFound)
    ));
    assert!(runner.effective_env("HACK_HOME").is_none());
    let rebound = ExecutionContext::capture(&runner).unwrap();
    assert_eq!(context, rebound);
    let command = context
        .bind(&CommandSpec {
            program: "/checked/hack".into(),
            args: vec!["global".into(), "trust".into()],
        })
        .unwrap();
    assert_eq!(command.program, "/usr/bin/env");
    assert_eq!(command.args[0], "-i");
    assert!(command.args.contains(&"/checked/hack".into()));
    assert!(!command.args.iter().any(|a| a.starts_with("HACK_HOME=")));
    assert!(
        context
            .bind(&CommandSpec {
                program: "hack".into(),
                args: vec![]
            })
            .is_err()
    );
}
#[test]
fn absolute_xdg_config_home_is_kept_and_relative_is_ignored_like_the_cli() {
    let base = [
        ("HOME".to_owned(), "/work/user".to_owned()),
        ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
    ];
    let with = |value: &str| {
        let mut values = base.to_vec();
        values.push(("XDG_CONFIG_HOME".into(), value.into()));
        ExecutionContext::from_values(&values).unwrap()
    };
    assert_eq!(
        with("/work/user/cfg").value("XDG_CONFIG_HOME"),
        Some("/work/user/cfg")
    );
    assert_eq!(with("relative/cfg").value("XDG_CONFIG_HOME"), None);
    let runner = with("/work/user/cfg").runner("/checked/hack").unwrap();
    assert_eq!(
        runner.effective_env("XDG_CONFIG_HOME").as_deref(),
        Some(std::ffi::OsStr::new("/work/user/cfg"))
    );
}
#[test]
fn docker_selectors_are_kept_when_supported_and_refused_otherwise() {
    let with = |extra: &[(&str, &str)]| {
        let mut values = vec![
            ("HOME".to_owned(), "/work/user".to_owned()),
            ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
        ];
        values.extend(
            extra
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
        );
        ExecutionContext::from_values(&values)
    };
    let context = with(&[
        ("DOCKER_CONTEXT", "fixture-context"),
        ("DOCKER_CONFIG", "/work/user/docker"),
        ("DOCKER_HOST", "unix:///work/user/docker.sock"),
    ])
    .unwrap();
    assert_eq!(context.value("DOCKER_CONTEXT"), Some("fixture-context"));
    assert_eq!(context.value("DOCKER_CONFIG"), Some("/work/user/docker"));
    assert_eq!(
        context.value("DOCKER_HOST"),
        Some("unix:///work/user/docker.sock")
    );
    let runner = context.runner("/checked/hack").unwrap();
    assert_eq!(
        runner.effective_env("DOCKER_CONTEXT").as_deref(),
        Some(std::ffi::OsStr::new("fixture-context"))
    );
    // A TLS engine keeps its transport, in the context and the runner.
    let tls = with(&[
        ("DOCKER_HOST", "tcp://engine.example.invalid:2376"),
        ("DOCKER_TLS_VERIFY", "1"),
        ("DOCKER_CERT_PATH", "/work/user/docker-certs"),
    ])
    .unwrap();
    assert_eq!(tls.value("DOCKER_TLS_VERIFY"), Some("1"));
    assert_eq!(
        tls.value("DOCKER_CERT_PATH"),
        Some("/work/user/docker-certs")
    );
    let runner = tls.runner("/checked/hack").unwrap();
    assert_eq!(
        runner.effective_env("DOCKER_CERT_PATH").as_deref(),
        Some(std::ffi::OsStr::new("/work/user/docker-certs"))
    );
    for bad in [
        ("DOCKER_TLS_VERIFY", "1; x"),
        ("DOCKER_CERT_PATH", "relative/certs"),
        ("DOCKER_CONTEXT", "bad context"),
        ("DOCKER_CONFIG", "relative/docker"),
        ("DOCKER_HOST", "unix://relative.sock"),
        ("DOCKER_HOST", "fd://"),
    ] {
        assert!(with(&[bad]).is_err(), "{bad:?}");
    }
}
#[test]
fn native_runtime_selectors_are_kept_when_absolute() {
    let with = |key: &str, value: &str| {
        ExecutionContext::from_values(&[
            ("HOME".to_owned(), "/work/user".to_owned()),
            ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
            (key.to_owned(), value.to_owned()),
        ])
    };
    for key in [
        "HACK_NATIVE_HOME",
        "HACK_NATIVE_BINARY",
        "HACK_GLOBAL_CONFIG_PATH",
    ] {
        let context = with(key, "/work/user/native").unwrap();
        assert_eq!(context.value(key), Some("/work/user/native"));
        assert!(with(key, "relative/native").is_err(), "{key}");
    }
}
#[test]
fn checked_runner_refuses_a_cli_whose_location_became_writable_after_the_check() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!(
        "execution-verified-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let program = dir.join("hack");
    std::fs::write(&program, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let context = ExecutionContext::from_values(&[
        ("HOME".into(), "/work/user".into()),
        ("PATH".into(), "/usr/bin:/bin".into()),
    ])
    .unwrap();
    let runner = context.runner(program.to_str().unwrap()).unwrap();
    assert_eq!(runner.resolve_program().unwrap(), program, "checked");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(matches!(
        runner.resolve_program(),
        Err(hack_desktop_core::runner::RunError::Spawn(_))
    ));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_global_config_path_follows_the_cli_rule() {
    let path = |values: &[(&str, &str)]| {
        let values: Vec<(String, String)> = values
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect();
        ExecutionContext::from_values(&values)
            .unwrap()
            .global_config_path()
    };
    let home = ("HOME", "/work/user");
    assert_eq!(
        path(&[home]),
        std::path::Path::new("/work/user/.hack/hack.config.json")
    );
    assert_eq!(
        path(&[home, ("HACK_HOME", "/work/alt")]),
        std::path::Path::new("/work/alt/hack.config.json")
    );
    assert_eq!(
        path(&[
            home,
            ("HACK_HOME", "/work/alt"),
            ("HACK_GLOBAL_CONFIG_PATH", "/work/g/global.json")
        ]),
        std::path::Path::new("/work/g/global.json")
    );
}

#[test]
fn the_global_config_path_follows_the_selected_clis_home() {
    use hack_desktop_core::execution::global_config_path_for;
    use std::path::Path;
    let context = ExecutionContext::from_values(&[
        ("HOME".into(), "/work/user".into()),
        (
            "HACK_GLOBAL_CONFIG_PATH".into(),
            "/work/g/global.json".into(),
        ),
    ])
    .unwrap();
    // The CLI reports the home the app gave it: the app's rule, override
    // included.
    assert_eq!(
        global_config_path_for(
            &context,
            Some(Path::new("/work/user/.hack/daemon/hackd.sock"))
        ),
        Some("/work/g/global.json".into())
    );
    // An older CLI that names no socket: the same.
    assert_eq!(
        global_config_path_for(&context, None),
        Some("/work/g/global.json".into())
    );
    // A launcher chose a private home (and dropped the override).
    assert_eq!(
        global_config_path_for(
            &context,
            Some(Path::new(
                "/work/user/.hack-next/versions/v5/cli-home/daemon/hackd.sock"
            ))
        ),
        Some("/work/user/.hack-next/versions/v5/cli-home/hack.config.json".into())
    );
    // A socket somewhere else names no home.
    assert_eq!(
        global_config_path_for(&context, Some(Path::new("/tmp/hackd.sock"))),
        None
    );
}
